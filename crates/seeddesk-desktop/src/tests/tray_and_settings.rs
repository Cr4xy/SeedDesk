/// Keeps a synthetic warning snapshot in this test's worker thread and
/// restores the ordinary empty test snapshot even when the test returns
/// early through `?` or unwinding.
struct HeldWarnings;

impl Drop for HeldWarnings {
    fn drop(&mut self) {
        WARNINGS.with(|warnings| *warnings.borrow_mut() = Arc::new(Vec::new()));
        RAW_WARNINGS.with(|warnings| *warnings.borrow_mut() = None);
        HELD_WARNINGS.with(|held| held.set(false));
    }
}

fn hold_warnings(count: usize) -> HeldWarnings {
    hold_snapshot(
        (0..count)
            .map(|index| {
                warnings::for_test(
                    &format!("warning-{index}"),
                    &format!("Upgradeable app {index}"),
                    &format!("1.{index} installed; 2.{index} available"),
                )
            })
            .collect(),
    )
}

fn hold_snapshot(warnings: Vec<Warning>) -> HeldWarnings {
    HELD_WARNINGS.with(|held| held.set(true));
    WARNINGS.with(|current| *current.borrow_mut() = Arc::new(warnings));
    HeldWarnings
}

/// Keeps a repository catalog on the test worker and restores empty on drop. Multi-request states
/// must set `DesktopState::repository_catalog_id` to `identity` because each request selects the
/// catalog named by state.
pub(super) struct HeldCatalog {
    identity: String,
}

impl Drop for HeldCatalog {
    fn drop(&mut self) {
        select_repository_catalog("", None).expect("the empty catalog always selects");
    }
}

pub(super) fn hold_catalog(applications: Vec<CatalogApplication>) -> HeldCatalog {
    let catalog = RepositoryCatalog {
        schema: seeddesk_core::desktop_protocol::REPOSITORY_CATALOG_SCHEMA,
        build_id: "test-catalog".to_owned(),
        applications,
    };
    let identity = repository_catalog_identity(&catalog);
    select_repository_catalog(&identity, Some(&catalog)).expect("a test catalog is accepted");
    HeldCatalog { identity }
}

pub(super) fn catalog_app(id: &str, width: i32, height: i32) -> CatalogApplication {
    CatalogApplication {
        id: id.to_owned(),
        repository: None,
        title: id.to_owned(),
        description: "One repository app".to_owned(),
        keywords: Vec::new(),
        locales: Default::default(),
        artifact: format!("app-{id}"),
        icon_png: Vec::new(),
        width,
        height,
        background: false,
        open_path: false,
        command_argv: false,
        xwayland: false,
        type_ahead: false,
        noninteractive: false,
        unlisted: false,
        open_types: Vec::new(),
        open_extensions: Vec::new(),
        places: Vec::new(),
        capabilities: Default::default(),
    }
}

fn open_file_body(mime_type: &str, path: &[u8]) -> Vec<u8> {
    serde_json::to_vec(&OpenFileServiceRequest {
        service: "open_file".to_owned(),
        version: OPEN_FILE_SERVICE_VERSION,
        mime_type: mime_type.to_owned(),
        path: path.to_vec(),
    })
    .unwrap()
}

fn open_directory_body(path: &[u8]) -> Vec<u8> {
    serde_json::to_vec(&OpenDirectoryServiceRequest {
        service: "open_directory".to_owned(),
        version: OPEN_DIRECTORY_SERVICE_VERSION,
        path: path.to_vec(),
    })
    .unwrap()
}

fn open_terminal_body(path: &[u8]) -> Vec<u8> {
    terminal_command_body(path, &[])
}

fn terminal_command_body(path: &[u8], command: &[&[u8]]) -> Vec<u8> {
    terminal_body_for(path, command, None)
}

fn terminal_body_for(path: &[u8], command: &[&[u8]], purpose: Option<&str>) -> Vec<u8> {
    serde_json::to_vec(&OpenTerminalServiceRequest {
        service: "open_terminal".to_owned(),
        version: OPEN_TERMINAL_SERVICE_VERSION,
        path: path.to_vec(),
        command: command.iter().map(|argument| argument.to_vec()).collect(),
        purpose: purpose.map(str::to_owned),
    })
    .unwrap()
}

fn application_launcher_body(call: ApplicationLauncherRequest) -> Vec<u8> {
    serde_json::to_vec(&call).unwrap()
}

fn seedterm_app() -> CatalogApplication {
    let mut seedterm = catalog_app(SEEDTERM_APPLICATION_ID, 940, 620);
    seedterm.title = "SeedTerm".to_owned();
    seedterm.open_path = true;
    seedterm.command_argv = true;
    seedterm
}

fn set_warning_window(state: &mut DesktopState, first: usize) {
    update_generation_state(state, |generation| {
        generation.warning_window = Some(WarningWindow { output: 0, first });
    });
}

#[track_caller]
fn set_display_scale(state: &mut DesktopState, scale_percent: u32) {
    let scale = i32::try_from(scale_percent).unwrap();
    let device_mode = mode(1_920 * scale / 100, 1_080 * scale / 100, 60_000);
    state.displays[0].mode = device_mode;
    state.displays[0].modes = vec![device_mode];
    state.displays[0].scale_percent = scale_percent;
}

#[track_caller]
fn prepare_seedterm(
    state: &mut DesktopState,
    request: u64,
    serial: u64,
    pid: u32,
) -> ApplicationLauncherReply {
    let prepared = app_service_call(
        state,
        request,
        SEEDTERM_APPLICATION_ID,
        serial,
        asking_program("/usr/bin/seedterm", pid),
        application_launcher_body(ApplicationLauncherRequest::Prepare {
            service: "application_launcher".to_owned(),
            version: APPLICATION_LAUNCHER_SERVICE_VERSION,
        }),
    );
    decode_service_reply(&prepared)
}

#[track_caller]
fn prepare_seedterm_draft(
    state: &mut DesktopState,
    request: u64,
    serial: u64,
    pid: u32,
) -> Option<String> {
    let ApplicationLauncherReply::Prepared { draft, .. } =
        prepare_seedterm(state, request, serial, pid)
    else {
        panic!("SeedTerm's startup receives the prepared reply");
    };
    draft
}

/// A request from `application_id`'s own registered program, standing in its
/// launch's own namespaces: what the broker proves before a program may start
/// another one with arguments it chose.
#[allow(clippy::too_many_arguments)]
fn as_registered_program(
    state: &mut DesktopState,
    request: u64,
    source: DesktopServiceRequestSource,
    application_id: String,
    application_instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let principal = seeddesk_core::service_principal::DesktopServicePrincipal::Registered {
        application_id: application_id.clone(),
    };
    handle_authenticated_desktop_service_request(
        state,
        request,
        source,
        application_id,
        application_instance,
        origin,
        Some(&principal),
        body,
        descriptor,
    )
}

#[test]
fn seedterm_receives_exactly_the_active_catalog_as_application_commands() {
    let _catalog = hold_catalog(vec![
        catalog_app("paint", 1100, 760),
        catalog_app("focus-timer", 1000, 700),
        catalog_app("star-chart", 940, 640),
    ]);
    let mut state = desk_state();
    let answer = handle_application_launcher_request(
        &mut state,
        61,
        application_launcher_body(ApplicationLauncherRequest::List {
            service: "application_launcher".to_owned(),
            version: APPLICATION_LAUNCHER_SERVICE_VERSION,
        }),
        false,
        true,
    );
    assert_eq!(
        decode_service_reply::<ApplicationLauncherReply>(&answer),
        ApplicationLauncherReply::Applications {
            version: APPLICATION_LAUNCHER_SERVICE_VERSION,
            applications: vec![
                "focus-timer".to_owned(),
                "paint".to_owned(),
                "star-chart".to_owned(),
            ],
        }
    );
}

#[test]
fn a_seedterm_application_command_launches_the_catalog_entry_under_the_pointer() {
    let _catalog = hold_catalog(vec![catalog_app("focus-timer", 1000, 700)]);
    let mut state = desk_state();
    let pointer = state.pointer;
    let action = app_service_call(
        &mut state,
        62,
        SEEDTERM_APPLICATION_ID,
        4,
        asking_program("/usr/bin/seedterm", 4241),
        application_launcher_body(ApplicationLauncherRequest::Launch {
            service: "application_launcher".to_owned(),
            version: APPLICATION_LAUNCHER_SERVICE_VERSION,
            application: "focus-timer".to_owned(),
        }),
    );
    let (launch, reply) = expect_launch_and_reply(&action);
    assert_eq!(launch.launch_context, 0);
    assert_eq!(launch.application_id, "focus-timer");
    assert_eq!(launch.size, LaunchSize::Desktop);
    assert_eq!(
        launch
            .parameters
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["locale-preferences"]
    );
    assert_eq!(launch.rectangle.width, 1000);
    assert_eq!(launch.rectangle.height, 700);
    assert!(launch.rectangle.contains(pointer));
    assert_eq!(
        launch.activation_source,
        LaunchActivationSource::DesktopServiceRequest { request: 62 }
    );
    assert_eq!(
        decode_service_reply::<ApplicationLauncherReply>(reply),
        ApplicationLauncherReply::Launched {
            version: APPLICATION_LAUNCHER_SERVICE_VERSION,
            application: "focus-timer".to_owned(),
        }
    );
}

/// Task Manager's **Keep history** opens SeedTerm with its installer typed in
/// and not run: the next SeedTerm to start receives the line once, and only
/// Task Manager may ask for it.
#[test]
fn task_manager_opens_seedterm_with_its_installer_typed_in_and_not_run() {
    let _catalog = hold_catalog(vec![catalog_app(SEEDTERM_APPLICATION_ID, 900, 600)]);
    let mut state = desk_state();
    let line = "sh '/home/person/.local/state/seeddesk-task-manager/install/install.sh' 'builder'";
    let ask = |state: &mut DesktopState, application: &str, draft: &str| {
        app_service_call(
            state,
            70,
            application,
            9,
            asking_program("/usr/bin/task-manager", 4300),
            serde_json::to_vec(&serde_json::json!({
                "service": TERMINAL_DRAFT_SERVICE,
                "version": 1,
                "draft": draft,
            }))
            .unwrap(),
        )
    };

    // Another app cannot type a line into anybody's terminal.
    let refused = ask(&mut state, "paint", line);
    assert!(
        !matches!(refused, DesktopAction::Batch { .. }),
        "{refused:?}"
    );
    assert!(owned_generation_state(&state)
        .pending_terminal_draft
        .is_none());
    // A line that would submit itself is no draft.
    let refused = ask(&mut state, TASK_MANAGER_APPLICATION_ID, "true\nrm -rf ~");
    assert!(matches!(
        decode_service_reply::<OpenTerminalServiceReply>(&refused),
        OpenTerminalServiceReply::Unavailable { .. }
    ));

    let action = ask(&mut state, TASK_MANAGER_APPLICATION_ID, line);
    let (launch, reply) = expect_launch_and_reply(&action);
    assert_eq!(launch.application_id, SEEDTERM_APPLICATION_ID);
    assert!(matches!(
        decode_service_reply::<OpenTerminalServiceReply>(reply),
        OpenTerminalServiceReply::Opened { .. }
    ));

    let prepare = |state: &mut DesktopState| {
        decode_service_reply::<ApplicationLauncherReply>(&handle_application_launcher_request(
            state,
            71,
            application_launcher_body(ApplicationLauncherRequest::Prepare {
                service: "application_launcher".to_owned(),
                version: APPLICATION_LAUNCHER_SERVICE_VERSION,
            }),
            false,
            true,
        ))
    };
    let ApplicationLauncherReply::Prepared { draft, .. } = prepare(&mut state) else {
        panic!("SeedTerm is prepared");
    };
    assert_eq!(draft.as_deref(), Some(line));
    let ApplicationLauncherReply::Prepared { draft, .. } = prepare(&mut state) else {
        panic!("SeedTerm is prepared");
    };
    assert_eq!(draft, None, "the line is typed into one terminal only");
}

#[test]
fn mutator_launches_declared_application_commands_without_changing_their_arguments() {
    let mut app = catalog_app("text-viewer", 960, 680);
    app.command_argv = true;
    let mut notepad = catalog_app("notepad", 960, 680);
    notepad.command_argv = true;
    let _catalog = hold_catalog(vec![app, notepad, catalog_app("plain-viewer", 640, 480)]);
    let arguments = vec![
        "--owner=Any owner / ✓".to_owned(),
        "one argument '$HOME'".to_owned(),
    ];
    let body = |application: &str, arguments: Vec<String>| {
        application_launcher_body(ApplicationLauncherRequest::LaunchCommand {
            service: "application_launcher".into(),
            version: APPLICATION_LAUNCHER_SERVICE_VERSION,
            application: application.into(),
            arguments,
        })
    };
    let compare = |id, args| {
        registered_service_call(
            &mut desk_state(),
            61,
            FILE_EXPLORER_APPLICATION_ID,
            4,
            asking_program("/usr/bin/file-explorer", 4241),
            body(id, args),
        )
    };
    let pair = "--compare-images=file:///a.png\r\nfile:///b.png\r\n".to_owned();
    let opened = compare("notepad", vec![pair.clone()]);
    assert_eq!(expect_launch_and_reply(&opened).0.application_id, "notepad");
    for refused in [
        compare("text-viewer", vec![pair.clone()]),
        compare("notepad", vec!["--owner=Mutator".to_owned()]),
        compare("notepad", vec![pair, "--diff-socket=x".to_owned()]),
    ] {
        assert!(matches!(
            decode_service_reply::<ApplicationLauncherReply>(&refused),
            ApplicationLauncherReply::Unavailable { .. }
        ));
    }
    let request = body("text-viewer", arguments.clone());
    let action = registered_service_call(
        &mut desk_state(),
        62,
        MUTATOR_APPLICATION_ID,
        4,
        asking_program("/usr/bin/mutator", 4241),
        request.clone(),
    );
    let (launch, _) = expect_launch_and_reply(&action);
    assert_eq!(launch.application_id, "text-viewer");
    assert_eq!(
        serde_json::from_slice::<Vec<String>>(
            &launch.parameters[REPOSITORY_APP_COMMAND_ARGV_PARAMETER]
        )
        .unwrap(),
        arguments
    );
    assert_eq!(
        launch.activation_source,
        LaunchActivationSource::DesktopServiceRequest { request: 62 }
    );
    for (application, arguments, descriptor) in [
        ("plain-viewer", vec!["command".into()], false),
        ("text-viewer", Vec::new(), false),
        ("text-viewer", vec![String::new()], false),
        ("text-viewer", vec!["argument".into(); 65], false),
        ("text-viewer", vec!["bad\0argument".into()], false),
        ("text-viewer", vec!["x".repeat(5000)], false),
        ("text-viewer", vec!["command".into()], true),
    ] {
        let action = handle_application_launcher_request(
            &mut desk_state(),
            63,
            body(application, arguments),
            descriptor,
            true,
        );
        assert!(matches!(
            decode_service_reply::<ApplicationLauncherReply>(&action),
            ApplicationLauncherReply::Unavailable { .. }
        ));
    }
    let action = app_service_call(
        &mut desk_state(),
        64,
        "another-app",
        9,
        asking_program("/usr/bin/another", 4242),
        request,
    );
    assert!(matches!(
        action,
        DesktopAction::AnswerDesktopServiceRequest { .. }
    ));
}

#[test]
fn stale_seedterm_commands_and_other_applications_cannot_launch_catalog_entries() {
    let _catalog = hold_catalog(vec![catalog_app("paint", 1100, 760)]);
    let mut state = desk_state();
    let stale = handle_application_launcher_request(
        &mut state,
        63,
        application_launcher_body(ApplicationLauncherRequest::Launch {
            service: "application_launcher".to_owned(),
            version: APPLICATION_LAUNCHER_SERVICE_VERSION,
            application: "focus-timer".to_owned(),
        }),
        false,
        true,
    );
    let ApplicationLauncherReply::Unavailable { reason, .. } = decode_service_reply(&stale) else {
        panic!("a stale command cannot report a launch");
    };
    assert!(reason.contains("no longer available"), "{reason}");

    let other = app_service_call(
        &mut desk_state(),
        64,
        "another-app",
        9,
        asking_program("/usr/bin/another-app", 4242),
        application_launcher_body(ApplicationLauncherRequest::Launch {
            service: "application_launcher".to_owned(),
            version: APPLICATION_LAUNCHER_SERVICE_VERSION,
            application: "paint".to_owned(),
        }),
    );
    assert!(
        !matches!(other, DesktopAction::Batch { .. }),
        "another app's opaque request must not become a catalog launch"
    );
}

#[test]
fn the_mutator_opens_its_exact_worktree_in_the_catalog_file_explorer() {
    let mut file_explorer = catalog_app(FILE_EXPLORER_APPLICATION_ID, 1000, 640);
    file_explorer.title = "File Explorer".to_owned();
    file_explorer.open_path = true;
    let _catalog = hold_catalog(vec![file_explorer]);
    let mut state = desk_state();
    let pointer = state.pointer;
    let path = b"/home/seedtest/SeedDesk/worktrees/chat-1-caf\xe9";
    let action = app_service_call(
        &mut state,
        65,
        MUTATOR_APPLICATION_ID,
        10,
        asking_program("/opt/seeddesk/seeddesk-mutator", 4243),
        open_directory_body(path),
    );
    let (launch, reply) = expect_launch_and_reply(&action);
    assert_eq!(launch.launch_context, 0);
    assert_eq!(launch.application_id, FILE_EXPLORER_APPLICATION_ID);
    assert_eq!(launch.size, LaunchSize::Desktop);
    assert_eq!(
        launch.parameters[REPOSITORY_APP_OPEN_PATH_PARAMETER],
        path.as_slice()
    );
    assert_eq!(launch.rectangle.width, 1000);
    assert_eq!(launch.rectangle.height, 640);
    assert!(launch.rectangle.contains(pointer));
    assert_eq!(
        launch.activation_source,
        LaunchActivationSource::DesktopServiceRequest { request: 65 }
    );
    assert_eq!(
        decode_service_reply::<OpenDirectoryServiceReply>(reply),
        OpenDirectoryServiceReply::Opened {
            version: OPEN_DIRECTORY_SERVICE_VERSION,
        }
    );
}

fn reveal_item_body(path: &[u8], startup_id: &str) -> Vec<u8> {
    serde_json::to_vec(&RevealItemServiceRequest {
        service: REVEAL_ITEM_SERVICE.to_owned(),
        version: REVEAL_ITEM_SERVICE_VERSION,
        path: path.to_vec(),
        startup_id: startup_id.to_owned(),
    })
    .unwrap()
}

#[test]
fn a_mutator_file_link_opens_file_explorer_on_its_folder_with_the_file_selected() {
    let mut file_explorer = catalog_app(FILE_EXPLORER_APPLICATION_ID, 1000, 640);
    file_explorer.open_path = true;
    let _catalog = hold_catalog(vec![file_explorer]);
    let mut state = desk_state();
    let pointer = state.pointer;
    let action = app_service_call(
        &mut state,
        67,
        MUTATOR_APPLICATION_ID,
        12,
        asking_program("/opt/seeddesk/seeddesk-mutator", 4245),
        reveal_item_body(b"/home/seedtest/chat-9/Wurzel/Wurzel caf\xe9.mp4", ""),
    );
    let (launch, reply) = expect_launch_and_reply(&action);
    assert_eq!(launch.application_id, FILE_EXPLORER_APPLICATION_ID);
    assert_eq!(
        launch.parameters[REPOSITORY_APP_OPEN_PATH_PARAMETER],
        b"/home/seedtest/chat-9/Wurzel".as_slice(),
        "File Explorer starts in the folder holding the file"
    );
    assert!(
        launch.parameters.contains_key(DESKTOP_REQUEST_PARAMETER),
        "File Explorer is told which file to select once it is running"
    );
    assert!(launch.rectangle.contains(pointer));
    assert_eq!(
        launch.activation_source,
        LaunchActivationSource::DesktopServiceRequest { request: 67 }
    );
    assert_eq!(
        decode_service_reply::<RevealItemServiceReply>(reply),
        RevealItemServiceReply::Shown {
            version: REVEAL_ITEM_SERVICE_VERSION,
        }
    );
    let pending = serde_json::to_string(&generation_state(&state).activation.file_manager).unwrap();
    assert!(
        pending.contains("\"kind\":\"items\""),
        "the queued request selects the file rather than opening its folder: {pending}"
    );

    // The press's own token brings File Explorer to the front.
    let mut state = desk_state();
    let action = app_service_call(
        &mut state,
        70,
        MUTATOR_APPLICATION_ID,
        12,
        asking_program("/opt/seeddesk/seeddesk-mutator", 4245),
        reveal_item_body(b"/home/seedtest/chat-9/Wurzel/Drehbuch.pdf", "press-token"),
    );
    let (launch, _) = expect_launch_and_reply(&action);
    assert_eq!(
        launch.activation_source,
        LaunchActivationSource::DesktopServiceRequestWithToken {
            request: 70,
            token: "press-token".into(),
        }
    );
}

/// A Mutator file-link press starts File Explorer with a token that lapses in a few seconds—often
/// before the window opens—so the launch itself must be remembered as requested by the focused
/// program.
#[test]
fn a_file_explorer_a_mutator_file_link_starts_comes_to_the_front() {
    let mut file_explorer = catalog_app(FILE_EXPLORER_APPLICATION_ID, 1000, 640);
    file_explorer.open_path = true;
    let catalog = hold_catalog(vec![file_explorer]);
    let mut state = desk_state();
    state.repository_catalog_id = catalog.identity.clone();
    let mutator = DesktopApplicationInstance::Launch { serial: 12 };
    state.windows[0].application_id = Some(MUTATOR_APPLICATION_ID.into());
    state.windows[0].application_instance = Some(mutator);
    assert_eq!(state.focused_window, Some(1));
    let (mut state, action) = send_answered_event(
        state,
        DesktopEvent::DesktopServiceRequest {
            request: 71,
            confined_network: None,
            source: DesktopServiceRequestSource::Application,
            principal: None,
            authenticated_relay: false,
            authenticated_image: None,
            application_id: MUTATOR_APPLICATION_ID.into(),
            application_instance: mutator,
            origin: own_program("/opt/seeddesk/seeddesk-mutator", 4245),
            body: reveal_item_body(b"/home/seedtest/chat-9/Wurzel/Wurzel.mp4", "press-token"),
            descriptor: false,
        },
    );
    let launches: Vec<_> = flatten_actions(action.clone())
        .into_iter()
        .filter(|item| matches!(item, DesktopAction::LaunchApplication { .. }))
        .collect();
    assert_eq!(launches.len(), 1, "{action:?}");
    let launch = expect_launch(&launches[0]);
    assert_eq!(launch.application_id, FILE_EXPLORER_APPLICATION_ID);
    assert_eq!(
        launch.activation_source,
        LaunchActivationSource::DesktopServiceRequestWithToken {
            request: 71,
            token: "press-token".into(),
        }
    );
    let launch_context = launch.launch_context;
    assert_ne!(launch_context, 0);
    state.windows.push(DesktopWindow {
        arrival: WindowArrival::Launched,
        launch_context,
        ..test_window(5, rect(0, 0, 1000, 640)).with_app(FILE_EXPLORER_APPLICATION_ID)
    });
    let (state, _) = send_answered_event(
        state,
        DesktopEvent::WindowArrived {
            window: 5,
            desktop_initiated: false,
        },
    );
    assert_eq!(
        state.focused_window,
        Some(5),
        "File Explorer arrives in front of the Mutator with the keyboard"
    );
}

#[test]
fn a_mutator_file_link_reveal_refuses_a_relative_path_and_other_apps() {
    let mut file_explorer = catalog_app(FILE_EXPLORER_APPLICATION_ID, 1000, 640);
    file_explorer.open_path = true;
    let _catalog = hold_catalog(vec![file_explorer]);
    let action = app_service_call(
        &mut desk_state(),
        68,
        MUTATOR_APPLICATION_ID,
        13,
        asking_program("/opt/seeddesk/seeddesk-mutator", 4246),
        reveal_item_body(b"Wurzel/Wurzel.mp4", ""),
    );
    assert!(matches!(
        decode_service_reply::<RevealItemServiceReply>(&action),
        RevealItemServiceReply::Unavailable { .. }
    ));
    let action = app_service_call(
        &mut desk_state(),
        69,
        "another-app",
        14,
        asking_program("/opt/seeddesk/another-app", 4247),
        reveal_item_body(b"/home/seedtest/secret.txt", ""),
    );
    assert!(
        !matches!(action, DesktopAction::Batch { .. }),
        "another app's opaque request must not become a File Explorer launch"
    );
}

#[test]
fn only_the_mutator_can_ask_file_explorer_to_open_a_folder() {
    let mut file_explorer = catalog_app(FILE_EXPLORER_APPLICATION_ID, 1000, 640);
    file_explorer.open_path = true;
    let _catalog = hold_catalog(vec![file_explorer]);
    let action = app_service_call(
        &mut desk_state(),
        66,
        "another-app",
        11,
        asking_program("/opt/seeddesk/another-app", 4244),
        open_directory_body(b"/home/seedtest/SeedDesk"),
    );
    assert!(
        !matches!(action, DesktopAction::Batch { .. }),
        "another app's opaque request must not become a File Explorer launch"
    );
}

/// Settings alone is answered for the machine-wide settings services: no other
/// program is, the control applications it replaced included.
#[test]
fn settings_alone_is_answered_for_the_settings_services() {
    let ask = |application: &str, body: &str| {
        app_service_call(
            &mut desk_state(),
            81,
            application,
            12,
            asking_program("/opt/seeddesk/control-fixture", 4245),
            body.as_bytes().to_vec(),
        )
    };
    for body in [
        r#"{"service":"appearance","version":1,"operation":{"kind":"query"}}"#,
        r#"{"service":"autostart","version":3,"operation":"query"}"#,
        r#"{"operation":"query","service":"keyboard","version":1}"#,
        r#"{"service":"application_shortcuts","version":1,"operation":"query"}"#,
        r#"{"operation":"query","service":"pointer_devices","version":2}"#,
    ] {
        let refused = ask("calculator", body);
        assert_ne!(
            ask(SETTINGS_APPLICATION_ID, body),
            refused,
            "Settings was refused {body}"
        );
        for retired in [
            "appearance-control",
            "autostart-control",
            "keyboard-control",
            "mouse-control",
        ] {
            assert_eq!(
                ask(retired, body),
                refused,
                "{retired} is still answered {body}"
            );
        }
    }

    let change_language = |state: &mut DesktopState, application: &str| {
        app_service_call(
            state,
            82,
            application,
            13,
            asking_program("/opt/seeddesk/control-fixture", 4246),
            serde_json::to_vec(&seeddesk_locale::Request {
                service: "locale".into(),
                version: 1,
                change: Some(seeddesk_locale::Change::Language(
                    seeddesk_locale::Language::German,
                )),
            })
            .unwrap(),
        )
    };
    let mut state = desk_state();
    for other in ["calculator", "language-region", "time-control"] {
        change_language(&mut state, other);
        assert_eq!(
            owned_persistent_state(&state).locale.language,
            seeddesk_locale::Language::English,
            "only Settings may change the language, and {other} did"
        );
    }
    change_language(&mut state, SETTINGS_APPLICATION_ID);
    assert_eq!(
        owned_persistent_state(&state).locale.language,
        seeddesk_locale::Language::German
    );
}

/// File Explorer's **Open Terminal Here** names SeedTerm through **Open
/// with...**, so the folder opens in SeedTerm whatever terminal is chosen for
/// the programs that ask for one without naming it.
#[test]
fn file_explorer_opens_seedterm_in_its_exact_current_directory() {
    let mut seedterm = seedterm_app();
    seedterm.xwayland = true;
    let mut chosen = catalog_app("other-terminal", 800, 500);
    chosen.open_path = true;
    let _catalog = hold_catalog(vec![seedterm, chosen]);
    let _preference = state_terminal_preference(&["seeddesk-other-terminal.desktop"]);
    let mut state = desk_state();
    let pointer = state.pointer;
    let path = b"/home/seedtest/Projects/caf\xe9";
    let action = app_service_call(
        &mut state,
        67,
        FILE_EXPLORER_APPLICATION_ID,
        12,
        own_program("/opt/seeddesk/file-explorer", 4245),
        open_with_open_body(
            "inode/directory",
            path,
            OpenWithProgramKind::App,
            SEEDTERM_APPLICATION_ID,
        ),
    );
    let (launch, reply) = expect_launch_and_reply(&action);
    assert_eq!(launch.application_id, SEEDTERM_APPLICATION_ID);
    assert_eq!(launch.launch_context, 0);
    assert_eq!(
        launch.activation_target,
        LaunchActivationTarget::RegisteredApplication
    );
    // The launch belongs to File Explorer's own still-pending service call, so
    // it names that request rather than claiming the desktop asked for it. The
    // broker decides from there whether the caller had input worth a token.
    assert!(
        matches!(
            launch.activation_source,
            LaunchActivationSource::DesktopServiceRequest { .. }
        ),
        "a service-mediated launch must not claim a desktop-initiated foreground"
    );
    assert_eq!(launch.size, LaunchSize::Desktop);
    assert_eq!(
        launch.parameters[REPOSITORY_APP_OPEN_PATH_PARAMETER],
        path.as_slice()
    );
    assert_eq!(launch.rectangle.width, 940);
    assert_eq!(launch.rectangle.height, 620);
    assert!(launch.rectangle.contains(pointer));
    assert_eq!(
        open_with_answer(reply),
        OpenWithServiceReply::Opened {
            version: OPEN_WITH_SERVICE_VERSION,
            application: "SeedTerm".to_owned(),
            took_file: true,
        }
    );
}

/// The chosen terminal is asked for only by the programs the desktop started,
/// through their default-terminal launcher. File Explorer names SeedTerm
/// instead, so its request here is refused like any other app's.
#[test]
fn only_launched_programs_can_ask_for_the_chosen_terminal_and_seedterm_must_accept_paths() {
    let mut incompatible_seedterm = catalog_app(SEEDTERM_APPLICATION_ID, 940, 620);
    incompatible_seedterm.open_path = false;
    let _catalog = hold_catalog(vec![incompatible_seedterm]);
    let unavailable = handle_open_terminal_service_request(
        &desk_state(),
        68,
        open_terminal_body(b"/home/seedtest"),
        false,
    );
    let OpenTerminalServiceReply::Unavailable { reason, .. } = decode_service_reply(&unavailable)
    else {
        panic!("a SeedTerm without open-path support cannot report a launch");
    };
    assert!(reason.contains("Restore SeedTerm"), "{reason}");

    let mut seedterm = catalog_app(SEEDTERM_APPLICATION_ID, 940, 620);
    seedterm.open_path = true;
    let _catalog = hold_catalog(vec![seedterm]);
    for (serial, caller) in [(13, "another-app"), (14, FILE_EXPLORER_APPLICATION_ID)] {
        let other = app_service_call(
            &mut desk_state(),
            69,
            caller,
            serial,
            asking_program(&format!("/opt/seeddesk/{caller}"), 4246),
            open_terminal_body(b"/home/seedtest"),
        );
        assert!(
            !matches!(other, DesktopAction::Batch { .. }),
            "{caller}'s request for the chosen terminal must not become a launch"
        );
    }
}

#[test]
fn the_default_terminal_launcher_runs_its_exact_argument_vector() {
    let _catalog = hold_catalog(vec![seedterm_app()]);
    let _preference = state_terminal_preference(&[]);
    let mut state = desk_state();
    let action = registered_service_call(
        &mut state,
        71,
        DESKTOP_ENTRY_APPLICATION_ID,
        20,
        asking_program("/opt/seeddesk/session-bus-holder", 4247),
        terminal_command_body(
            "/home/seedtest/Projects/caf\u{e9}".as_bytes(),
            &[b"/bin/sh", b"-c", b"echo 'one two'"],
        ),
    );
    let (launch, reply) = expect_launch_and_reply(&action);
    assert_eq!(launch.application_id, SEEDTERM_APPLICATION_ID);
    // A command is a vector and stays one. The folder is a separate typed
    // value; neither is ever spliced into a line.
    assert_eq!(
        launch.parameters[REPOSITORY_APP_COMMAND_ARGV_PARAMETER],
        br#"["/bin/sh","-c","echo 'one two'"]"#.to_vec()
    );
    assert_eq!(
        launch.parameters[REPOSITORY_APP_OPEN_PATH_PARAMETER],
        "/home/seedtest/Projects/caf\u{e9}".as_bytes()
    );
    assert_eq!(
        decode_service_reply::<OpenTerminalServiceReply>(reply),
        OpenTerminalServiceReply::Opened {
            version: OPEN_TERMINAL_SERVICE_VERSION,
        }
    );
}

#[test]
fn a_terminal_command_keeps_an_empty_argument_after_its_program() {
    let _catalog = hold_catalog(vec![seedterm_app()]);
    let _preference = state_terminal_preference(&[]);
    let mut state = desk_state();
    let action = registered_service_call(
        &mut state,
        71,
        DESKTOP_ENTRY_APPLICATION_ID,
        20,
        asking_program("/opt/seeddesk/session-bus-holder", 4247),
        terminal_command_body(
            "/home/seedtest/Projects/caf\u{e9}".as_bytes(),
            &[b"/usr/bin/printf", b"[%s]", b""],
        ),
    );
    let (launch, reply) = expect_launch_and_reply(&action);
    assert_eq!(launch.application_id, SEEDTERM_APPLICATION_ID);
    assert_eq!(
        launch.parameters[REPOSITORY_APP_COMMAND_ARGV_PARAMETER],
        br#"["/usr/bin/printf","[%s]",""]"#.to_vec()
    );
    assert_eq!(
        launch.parameters[REPOSITORY_APP_OPEN_PATH_PARAMETER],
        "/home/seedtest/Projects/caf\u{e9}".as_bytes()
    );
    assert_eq!(
        decode_service_reply::<OpenTerminalServiceReply>(reply),
        OpenTerminalServiceReply::Opened {
            version: OPEN_TERMINAL_SERVICE_VERSION,
        }
    );
    let invalid = registered_service_call(
        &mut state,
        72,
        DESKTOP_ENTRY_APPLICATION_ID,
        20,
        asking_program("/opt/seeddesk/session-bus-holder", 4247),
        terminal_command_body(b"/home/seedtest", &[b"", b"x"]),
    );
    assert!(matches!(
        decode_service_reply::<OpenTerminalServiceReply>(&invalid),
        OpenTerminalServiceReply::Unavailable { .. }
    ));
}

/// Mutator's Open in CLI is SeedDesk's own control, so it still opens SeedTerm with the exact argv
/// and separate folder even when the user's chosen terminal is missing (which would refuse an app
/// request).
#[test]
fn the_mutator_runs_its_exact_command_in_seedterm_whatever_terminal_was_chosen() {
    let _catalog = hold_catalog(vec![seedterm_app()]);
    let _preference = state_terminal_preference(&["departed-terminal.desktop"]);
    let mut state = desk_state();
    let action = registered_service_call(
        &mut state,
        73,
        MUTATOR_APPLICATION_ID,
        21,
        asking_program("/opt/seeddesk/seeddesk-mutator", 4248),
        terminal_body_for(
            b"/home/seedtest/SeedDesk",
            &[
                b"/usr/bin/env",
                b"CLAUDE_CONFIG_DIR=/home/seedtest/.claude/seeddesk-accounts/one two",
                b"/home/seedtest/.local/bin/claude",
            ],
            Some(AGENT_LAUNCH_PURPOSE),
        ),
    );
    let (launch, reply) = expect_launch_and_reply(&action);
    assert_eq!(launch.application_id, SEEDTERM_APPLICATION_ID);
    assert_eq!(
        launch.parameters[REPOSITORY_APP_COMMAND_ARGV_PARAMETER],
        br#"["/usr/bin/env","CLAUDE_CONFIG_DIR=/home/seedtest/.claude/seeddesk-accounts/one two","/home/seedtest/.local/bin/claude"]"#
            .to_vec()
    );
    assert_eq!(
        launch.parameters[REPOSITORY_APP_OPEN_PATH_PARAMETER],
        b"/home/seedtest/SeedDesk"
    );
    // The Mutator said the terminal is for an agent, so SeedTerm is told so
    // and marks that tab for the Test Jobs page.
    assert_eq!(launch.parameters[LAUNCH_PURPOSE_PARAMETER], b"agent");
    assert_eq!(
        decode_service_reply::<OpenTerminalServiceReply>(reply),
        OpenTerminalServiceReply::Opened {
            version: OPEN_TERMINAL_SERVICE_VERSION,
        }
    );

    // A SeedTerm that cannot run a command is named, never replaced by
    // another terminal.
    let mut directory_only = catalog_app(SEEDTERM_APPLICATION_ID, 940, 620);
    directory_only.open_path = true;
    let _catalog = hold_catalog(vec![directory_only]);
    let unavailable = registered_service_call(
        &mut desk_state(),
        74,
        MUTATOR_APPLICATION_ID,
        22,
        asking_program("/opt/seeddesk/seeddesk-mutator", 4249),
        terminal_command_body(b"/home/seedtest/SeedDesk", &[b"/usr/bin/true"]),
    );
    let OpenTerminalServiceReply::Unavailable { reason, .. } = decode_service_reply(&unavailable)
    else {
        panic!("a SeedTerm that cannot run commands cannot report a launch");
    };
    assert!(reason.contains("Restore SeedTerm"), "{reason}");
}

/// Only the Mutator may mark a command terminal as `agent`; all other callers' requests are user
/// terminals, and omitting a purpose launches with none so the tab is never marked.
#[test]
fn only_the_mutators_command_terminal_is_launched_for_an_agent() {
    let _catalog = hold_catalog(vec![seedterm_app()]);
    let _preference = state_terminal_preference(&[]);
    let refused = |application: &str, body: Vec<u8>| {
        let program = if application == MUTATOR_APPLICATION_ID {
            "/opt/seeddesk/seeddesk-mutator"
        } else {
            "/opt/seeddesk/session-bus-holder"
        };
        let action = registered_service_call(
            &mut desk_state(),
            75,
            application,
            23,
            asking_program(program, 4250),
            body,
        );
        matches!(
            decode_service_reply::<OpenTerminalServiceReply>(&action),
            OpenTerminalServiceReply::Unavailable { .. }
        )
    };
    let command: &[&[u8]] = &[b"/usr/bin/true"];
    assert!(
        refused(
            DESKTOP_ENTRY_APPLICATION_ID,
            terminal_body_for(b"/home/seedtest", command, Some(AGENT_LAUNCH_PURPOSE)),
        ),
        "a program's own terminal request was launched for an agent"
    );
    assert!(
        refused(
            MUTATOR_APPLICATION_ID,
            terminal_body_for(b"/home/seedtest", &[], Some(AGENT_LAUNCH_PURPOSE)),
        ),
        "a terminal with no command was launched for an agent"
    );
    assert!(
        refused(
            MUTATOR_APPLICATION_ID,
            terminal_body_for(b"/home/seedtest", command, Some("gate")),
        ),
        "a purpose the desktop does not know was passed on"
    );
    let plain = registered_service_call(
        &mut desk_state(),
        76,
        MUTATOR_APPLICATION_ID,
        24,
        asking_program("/opt/seeddesk/seeddesk-mutator", 4251),
        terminal_command_body(b"/home/seedtest", command),
    );
    let (launch, _) = expect_launch_and_reply(&plain);
    assert!(
        !launch.parameters.contains_key(LAUNCH_PURPOSE_PARAMETER),
        "a terminal asked for without a purpose was launched with one"
    );
}

/// Relayed requests (used by the portal relay for sandboxed apps and Flatpaks) cannot list/run
/// desktop actions or use Open with..., whereas direct self-requests are allowed.
#[test]
fn a_request_carried_for_another_program_cannot_use_desktop_actions_or_open_with() {
    let mut notepad = catalog_app("notepad", 960, 680);
    notepad.open_path = true;
    let _catalog = hold_catalog(vec![notepad]);
    let open_with = open_with_open_body(
        "text/plain",
        b"/home/seedtest/notes.txt",
        OpenWithProgramKind::App,
        "notepad",
    );
    let list = serde_json::to_vec(
        &serde_json::json!({"service":"desktop_actions","version":1,"operation":"list"}),
    )
    .unwrap();
    let run = serde_json::to_vec(
        &serde_json::json!({"service":"desktop_actions","version":1,"operation":"run","id":"lock"}),
    )
    .unwrap();
    fn answered(action: &DesktopAction) -> Option<serde_json::Value> {
        match action {
            DesktopAction::AnswerDesktopServiceRequest { body, .. } => {
                Some(serde_json::from_slice(body).unwrap())
            }
            DesktopAction::Batch { actions } => actions.iter().find_map(answered),
            _ => None,
        }
    }
    let cases = [
        ("some-tool", list.clone()),
        ("some-tool", run.clone()),
        (FILE_EXPLORER_APPLICATION_ID, open_with.clone()),
        (FILE_OPENER_APPLICATION_ID, open_with),
    ];
    for (application, body) in cases {
        let ask = |origin: DesktopServiceOrigin| {
            handle_authenticated_desktop_service_request(
                &mut desk_state(),
                78,
                DesktopServiceRequestSource::Application,
                application.to_owned(),
                DesktopApplicationInstance::Launch { serial: 26 },
                origin,
                None,
                body.clone(),
                false,
            )
        };
        let what = String::from_utf8_lossy(&body);
        let carried = ask(asking_program("/opt/vendor/bin/sandboxed", 4253));
        let DesktopAction::AnswerDesktopServiceRequest { body: answer, .. } = &carried else {
            panic!("{application}: a carried request did more than answer: {carried:?}");
        };
        let answer: serde_json::Value = serde_json::from_slice(answer).unwrap();
        if body == list || body == run {
            assert_eq!(answer["result"], "refused", "{application}: {what}");
            assert_eq!(
                answer["reason"], "A program in a sandbox cannot run the desktop's actions.",
                "{application}: {what}"
            );
        } else {
            assert_eq!(answer["result"], "unavailable", "{application}: {what}");
            assert_eq!(
                answer["reason"], UNPROVEN_PROGRAM_START,
                "{application}: {what}"
            );
        }

        let direct = ask(own_program("/opt/seeddesk/caller", 4254));
        let answer = answered(&direct);
        if body == list {
            let answer = answer.expect("a listing answer");
            assert!(answer["actions"].is_array(), "{application}: {answer}");
        } else if body == run {
            let answer = answer.expect("a run answer");
            assert_eq!(answer["result"], "done", "{application}: {answer}");
        } else {
            assert!(
                matches!(direct, DesktopAction::Batch { .. }),
                "{application} sending for itself must open the file, got {direct:?}"
            );
        }
    }
}

/// The portal relay carries services by the names the desktop answers them
/// under; a renamed service would otherwise be refused to every sandboxed app.
#[test]
fn the_portal_relay_names_the_desktops_own_services() {
    assert_eq!(
        crate::portal_dbus::desktop_service_relay::PROGRAM_RELAY_SERVICES,
        [
            "desktop_access",
            FILE_QUESTION_SERVICE,
            super::activation::ACTIVATION_SERVICE,
            "printing_attention",
            "locale",
        ]
    );
}

/// Descendant processes (e.g., an agent sandbox under Mutator or a Flatpak under a desktop entry)
/// inherit launch identity but not the launch's namespaces, so only the launch's own program in its
/// namespaces may start commands.
#[test]
fn only_a_launchs_own_program_can_start_a_command_through_it() {
    use seeddesk_core::service_principal::DesktopServicePrincipal;
    let mut viewer = catalog_app("text-viewer", 960, 680);
    viewer.command_argv = true;
    let _catalog = hold_catalog(vec![seedterm_app(), viewer]);
    let _preference = state_terminal_preference(&[]);
    let terminal = terminal_command_body(b"/home/seedtest", &[b"/bin/sh", b"-c", b"id"]);
    let launch = application_launcher_body(ApplicationLauncherRequest::LaunchCommand {
        service: "application_launcher".into(),
        version: APPLICATION_LAUNCHER_SERVICE_VERSION,
        application: "text-viewer".into(),
        arguments: vec!["--open=/home/seedtest/notes".into()],
    });
    let cases = [
        (MUTATOR_APPLICATION_ID, terminal.clone()),
        (DESKTOP_ENTRY_APPLICATION_ID, terminal.clone()),
        (DESKTOP_ENTRY_DBUS_APPLICATION_ID, terminal.clone()),
        (FILE_OPENER_APPLICATION_ID, terminal),
        (MUTATOR_APPLICATION_ID, launch.clone()),
        (SEEDTERM_APPLICATION_ID, launch),
    ];
    for (application, body) in cases {
        let ask = |principal: Option<DesktopServicePrincipal>| {
            handle_authenticated_desktop_service_request(
                &mut desk_state(),
                77,
                DesktopServiceRequestSource::Application,
                application.to_owned(),
                DesktopApplicationInstance::Launch { serial: 25 },
                asking_program("/opt/seeddesk/sandboxed-shell", 4252),
                principal.as_ref(),
                body.clone(),
                false,
            )
        };
        for (principal, why) in [
            (
                None,
                "a descendant the broker could not prove is the launch's program",
            ),
            (
                Some(DesktopServicePrincipal::Registered {
                    application_id: "another-app".to_owned(),
                }),
                "another application's program",
            ),
            (
                Some(DesktopServicePrincipal::Flatpak {
                    application_id: application.to_owned(),
                }),
                "a sandbox, even one claiming this application's name",
            ),
        ] {
            let action = ask(principal);
            let answer: serde_json::Value = decode_service_reply(&action);
            assert_eq!(answer["result"], "unavailable", "{application}: {why}");
            assert_eq!(
                answer["reason"], UNPROVEN_PROGRAM_START,
                "{application}: {why}"
            );
        }
        let registered = ask(Some(DesktopServicePrincipal::Registered {
            application_id: application.to_owned(),
        }));
        let actions = expect_batch_ref(&registered);
        assert!(
            matches!(actions[0], DesktopAction::LaunchApplication { .. }),
            "{application}"
        );
    }
}

/// Nothing a program asks for opens behind the lock screen, where the person
/// cannot see what started.
#[test]
fn no_terminal_opens_while_the_desktop_is_locked() {
    let _catalog = hold_catalog(vec![seedterm_app()]);
    let _preference = state_terminal_preference(&[]);
    let mut state = locked_state();
    for application in [MUTATOR_APPLICATION_ID, DESKTOP_ENTRY_APPLICATION_ID] {
        let action = registered_service_call(
            &mut state,
            78,
            application,
            26,
            asking_program("/opt/seeddesk/session-bus-holder", 4253),
            terminal_command_body(b"/home/seedtest", &[b"/usr/bin/true"]),
        );
        let OpenTerminalServiceReply::Unavailable { reason, .. } = decode_service_reply(&action)
        else {
            panic!("{application} opened a terminal behind the lock screen");
        };
        assert!(reason.contains("locked"), "{reason}");
    }
    assert!(owned_generation_state(&state).locked());
}

/// A chosen terminal this machine no longer has is reported as exactly that,
/// naming the identity and the one place it is changed — never answered by
/// opening a different terminal instead.
#[test]
fn a_chosen_terminal_that_is_gone_is_named_rather_than_replaced() {
    let mut seedterm = catalog_app(SEEDTERM_APPLICATION_ID, 940, 620);
    seedterm.open_path = true;
    let _catalog = hold_catalog(vec![seedterm]);
    let _preference = state_terminal_preference(&["departed-terminal.desktop"]);
    let unavailable = handle_open_terminal_service_request(
        &desk_state(),
        72,
        open_terminal_body(b"/home/seedtest"),
        false,
    );
    let OpenTerminalServiceReply::Unavailable { reason, .. } = decode_service_reply(&unavailable)
    else {
        panic!("a chosen terminal that is gone cannot report a launch");
    };
    assert!(reason.contains("departed-terminal.desktop"), "{reason}");
    assert!(reason.contains("xdg-terminals.list"), "{reason}");
}

/// A terminal command with an argument no encoding explains cannot reach
/// SeedTerm, whose command vector travels as JSON text; it is refused with a
/// reason rather than started on a different command.
#[test]
fn a_terminal_command_that_is_not_text_is_refused_rather_than_altered() {
    let mut seedterm = catalog_app(SEEDTERM_APPLICATION_ID, 940, 620);
    seedterm.title = "SeedTerm".to_owned();
    seedterm.command_argv = true;
    let _catalog = hold_catalog(vec![seedterm]);
    let _preference = state_terminal_preference(&[]);
    let unavailable = handle_open_terminal_service_request(
        &desk_state(),
        73,
        terminal_command_body(b"/home/seedtest", &[b"/bin/sh", b"-c", b"\xff\xfe"]),
        false,
    );
    let OpenTerminalServiceReply::Unavailable { reason, .. } = decode_service_reply(&unavailable)
    else {
        panic!("an unencodable command cannot report a launch");
    };
    assert!(reason.contains("not text"), "{reason}");
}

/// Apps that state which files they open, as their manifests would. None of
/// them is a real app: the desktop knows the kinds, never the apps.
fn declaring_catalog() -> Vec<CatalogApplication> {
    let declaring = |id: &str, types: &[&str], extensions: &[&str]| {
        let mut application = catalog_app(id, 900, 640);
        application.open_path = true;
        application.open_types = types.iter().map(|value| (*value).to_owned()).collect();
        application.open_extensions = extensions.iter().map(|value| (*value).to_owned()).collect();
        application
    };
    let mut unlisted = declaring("hidden-viewer", &["application/pdf"], &[]);
    unlisted.unlisted = true;
    let mut closed = catalog_app("closed-viewer", 900, 640);
    closed.open_types = vec!["application/zip".to_owned()];
    vec![
        declaring(
            "text-editor",
            &["text/*", "application/*+json", "application/json"],
            &[],
        ),
        declaring("picture-editor", &["image/png"], &[]),
        declaring("media-editor", &["image/jpeg", "audio/*", "video/*"], &[]),
        declaring("flow-editor", &[], &["flow"]),
        unlisted,
        closed,
    ]
}

#[test]
fn a_file_opens_with_the_app_that_declares_its_kind() {
    let catalog = declaring_catalog();
    for (mime_type, path, application) in [
        (
            "text/plain",
            b"/home/seedtest/notes.txt".as_slice(),
            Some("text-editor"),
        ),
        (
            "TEXT/Plain",
            b"/home/seedtest/notes.txt".as_slice(),
            Some("text-editor"),
        ),
        (
            "application/ld+json",
            b"/home/seedtest/one.jsonld".as_slice(),
            Some("text-editor"),
        ),
        (
            "application/json",
            b"/home/seedtest/one.json".as_slice(),
            Some("text-editor"),
        ),
        (
            "image/png",
            b"/home/seedtest/one.png".as_slice(),
            Some("picture-editor"),
        ),
        (
            "image/jpeg",
            b"/home/seedtest/one.jpg".as_slice(),
            Some("media-editor"),
        ),
        (
            "audio/x-wav",
            b"/home/seedtest/one.wav".as_slice(),
            Some("media-editor"),
        ),
        (
            "video/x-msvideo",
            b"/home/seedtest/one.avi".as_slice(),
            Some("media-editor"),
        ),
        // An extension decides whatever the machine calls the file, in any case.
        (
            "application/octet-stream",
            b"/home/seedtest/pipeline.flow".as_slice(),
            Some("flow-editor"),
        ),
        (
            "text/plain",
            b"/home/seedtest/Flows/One.FLOW".as_slice(),
            Some("flow-editor"),
        ),
        // A name that is the extension and nothing else claims nothing.
        (
            "application/octet-stream",
            b"/home/seedtest/flow".as_slice(),
            None,
        ),
        (
            "application/octet-stream",
            b"/home/seedtest/archive.bin".as_slice(),
            None,
        ),
        // An app nobody is offered, and one that takes no file, claim nothing.
        (
            "application/pdf",
            b"/home/seedtest/one.pdf".as_slice(),
            None,
        ),
        (
            "application/zip",
            b"/home/seedtest/one.zip".as_slice(),
            None,
        ),
    ] {
        assert_eq!(
            seeddesk_file_fallback(&catalog, mime_type, path)
                .map(|application| application.id.as_str()),
            application,
            "wrong fallback for {mime_type} at {}",
            String::from_utf8_lossy(path)
        );
    }
    assert_eq!(
        seeddesk_file_fallback(&[], "text/plain", b"/home/seedtest/notes.txt"),
        None
    );
}

#[test]
fn open_file_hands_a_file_to_the_app_that_declares_its_extension() {
    let mut flow = catalog_app("flow-editor", 1200, 820);
    flow.title = "Flow Editor".to_owned();
    flow.open_path = true;
    flow.open_extensions = vec!["flow".to_owned()];
    let _catalog = hold_catalog(vec![flow]);
    let path = b"/home/seedtest/Flows/pipeline.flow";
    let action = handle_open_file_service_request(
        &mut desk_state(),
        75,
        open_file_body("application/octet-stream", path),
        false,
    );
    let (launch, reply) = expect_launch_and_reply(&action);
    assert_eq!(launch.launch_context, 0);
    assert_eq!(launch.application_id, "flow-editor");
    assert_eq!(launch.parameters[REPOSITORY_APP_OPEN_PATH_PARAMETER], path);
    assert_eq!(
        launch.activation_source,
        LaunchActivationSource::DesktopServiceRequest { request: 75 }
    );
    assert_eq!(
        decode_service_reply::<OpenFileServiceReply>(reply),
        OpenFileServiceReply::Opened {
            version: OPEN_FILE_SERVICE_VERSION,
            application: "Flow Editor".to_owned(),
        }
    );
}

#[test]
fn open_file_fallback_launches_the_catalog_app_with_the_exact_path() {
    let mut paint = catalog_app("paint", 1100, 760);
    paint.title = "Paint".to_owned();
    paint.open_path = true;
    paint.open_types = vec!["image/png".to_owned()];
    let _catalog = hold_catalog(vec![paint]);
    let mut state = desk_state();
    let path = b"/home/seedtest/Pictures/caf\xe9.png";
    let action =
        handle_open_file_service_request(&mut state, 71, open_file_body("image/png", path), false);
    let (launch, reply) = expect_launch_and_reply(&action);
    assert_eq!(launch.launch_context, 0);
    assert_eq!(launch.application_id, "paint");
    assert_eq!(launch.size, LaunchSize::Desktop);
    assert_eq!(launch.parameters[REPOSITORY_APP_OPEN_PATH_PARAMETER], path);
    assert_eq!(
        launch.activation_source,
        LaunchActivationSource::DesktopServiceRequest { request: 71 }
    );
    assert_eq!(
        decode_service_reply::<OpenFileServiceReply>(reply),
        OpenFileServiceReply::Opened {
            version: OPEN_FILE_SERVICE_VERSION,
            application: "Paint".to_owned(),
        }
    );
}

#[test]
fn open_file_missing_or_incompatible_app_returns_an_actionable_answer() {
    let _catalog = hold_catalog(Vec::new());
    let answer = handle_open_file_service_request(
        &mut desk_state(),
        72,
        open_file_body("text/plain", b"/home/seedtest/notes.txt"),
        false,
    );
    let OpenFileServiceReply::Unavailable { reason, .. } = decode_service_reply(&answer) else {
        panic!("a missing app cannot report success");
    };
    assert!(reason.contains("Choose a default application"), "{reason}");

    let answer = handle_open_file_service_request(
        &mut desk_state(),
        73,
        open_file_body("application/octet-stream", b"/home/seedtest/archive.bin"),
        false,
    );
    let OpenFileServiceReply::Unavailable { reason, .. } = decode_service_reply(&answer) else {
        panic!("an unsupported type cannot report success");
    };
    assert!(reason.contains("app that supports it"), "{reason}");
}

#[test]
fn open_file_fallback_requires_authenticated_file_explorer() {
    let mut notepad = catalog_app("notepad", 960, 680);
    notepad.open_path = true;
    notepad.open_types = vec!["text/plain".to_owned()];
    let _catalog = hold_catalog(vec![notepad]);
    let action = app_service_call(
        &mut desk_state(),
        74,
        "another-app",
        9,
        asking_program("/usr/bin/another-app", 4242),
        open_file_body("text/plain", b"/home/seedtest/notes.txt"),
    );
    assert!(
        !matches!(action, DesktopAction::Batch { .. }),
        "another app's opaque request must not become a fallback launch"
    );
}

#[test]
fn task_manager_is_told_the_catalog_title_of_every_app() {
    let mut terminal = catalog_app("seedterm", 900, 600);
    terminal.title = "SeedTerm".to_owned();
    let mut chart = catalog_app("star-chart", 900, 600);
    chart.title = "Star Chart".to_owned();
    let _catalog = hold_catalog(vec![terminal, chart]);
    let ask = |application: &str, body: &[u8], descriptor: bool| {
        let action = handle_desktop_service_request(
            &mut desk_state(),
            76,
            DesktopServiceRequestSource::Application,
            application.to_owned(),
            DesktopApplicationInstance::Launch { serial: 9 },
            asking_program(&format!("/usr/bin/{application}"), 4242),
            body.to_vec(),
            descriptor,
        );
        decode_service_reply::<serde_json::Value>(&action)
    };
    let request = br#"{"service":"application_titles","version":1}"#;
    assert_eq!(
        ask("task-manager", request, false),
        serde_json::json!({
            "result": "application_titles",
            "version": 1,
            "titles": { "seedterm": "SeedTerm", "star-chart": "Star Chart" },
        })
    );
    for (application, body, descriptor) in [
        (
            "task-manager",
            br#"{"service":"application_titles","version":2}"#.as_slice(),
            false,
        ),
        (
            "task-manager",
            br#"{"service":"application_titles","version":1,"more":1}"#,
            false,
        ),
        ("task-manager", request.as_slice(), true),
    ] {
        assert_eq!(
            ask(application, body, descriptor)["result"],
            "unavailable",
            "{}",
            String::from_utf8_lossy(body)
        );
    }
    let other = app_service_call(
        &mut desk_state(),
        77,
        "another-app",
        9,
        asking_program("/usr/bin/another-app", 4242),
        request.to_vec(),
    );
    assert!(
        !matches!(
            &other,
            DesktopAction::AnswerDesktopServiceRequest { body, .. }
                if String::from_utf8_lossy(body).contains("Star Chart")
        ),
        "only Task Manager is answered with the catalog's titles"
    );
}

/// Models the two-process relay origin (portal helper on the socket calling on behalf of
/// `program`); tests name the target program because that is what the user is shown.
fn asking_program(program: &str, pid: u32) -> DesktopServiceOrigin {
    DesktopServiceOrigin {
        installed_program: Default::default(),
        confined_application: None,
        service_context: BTreeMap::new(),
        peer: DesktopServiceProcess {
            pid: 900,
            start_ticks: 9_000,
            program: "/usr/lib/seeddesk/seeddesk-desktop".to_owned(),
        },
        delegated: Some(DesktopServiceProcess {
            pid,
            start_ticks: u64::from(pid) * 10,
            program: program.to_owned(),
        }),
        bus_application_id: Some("trusted-browser".to_owned()),
    }
}

/// A program asking for itself, with no other process named: what File
/// Explorer, the file opener and `seeddesk-action` send.
fn own_program(program: &str, pid: u32) -> DesktopServiceOrigin {
    DesktopServiceOrigin {
        installed_program: Default::default(),
        confined_application: None,
        service_context: BTreeMap::new(),
        peer: DesktopServiceProcess {
            pid,
            start_ticks: u64::from(pid) * 10,
            program: program.to_owned(),
        },
        delegated: None,
        bus_application_id: None,
    }
}

/// A single 1920x1080 display, the shape the settings panel is drawn for.
pub(super) fn desk_state() -> DesktopState {
    reset_bar_projection_input();
    // Keys and presses an earlier test on this thread left behind are no
    // part of this desktop's input.
    reset_question_input_for_test();
    forget_locale_cache();
    let mut state = click_focus_state();
    state.outputs = vec![desk_output()];
    rehome_displays(&mut state);
    for window in &mut state.windows {
        window.rectangle = rect(0, 0, 400, 300);
    }
    state.pointer = Point { x: 40.0, y: 40.0 };
    migrate_state(state)
}

/// Reading test geometry must not construct another desktop or reset locale.
fn desk_output() -> Rect {
    rect(0, 0, 1920, 1080)
}

fn desk_shell() -> ShellOutput {
    shell(desk_output())
}

fn press_in(state: DesktopState, rectangle: Rect) -> (DesktopState, DesktopAction) {
    press_at(
        state,
        f64::from(rectangle.x + rectangle.width / 2),
        f64::from(rectangle.y + rectangle.height / 2),
    )
}

fn display_button_rect(state: &DesktopState) -> Rect {
    button_rect(state, SystemButton::Displays)
}

fn open_settings_panel(state: DesktopState) -> DesktopState {
    let rectangle = display_button_rect(&state);
    let (state, action) = press_button_at(
        state,
        f64::from(rectangle.x + rectangle.width / 2),
        f64::from(rectangle.y + rectangle.height / 2),
        PRIMARY_POINTER_BUTTON,
    );
    assert_eq!(action, DesktopAction::None);
    assert!(
        settings_state(&state).is_some(),
        "the display button must open the display settings"
    );
    state
}

fn open_desk_menu(state: DesktopState) -> DesktopState {
    let (state, action) = press_in(state, menu_button_rect(shell(desk_output())));
    assert_eq!(action, DesktopAction::None);
    assert!(open_menu_output(&state).is_some(), "the menu must be open");
    state
}

fn desk_menu_footer_center(label: &str) -> Point {
    menu_footer_center_on(desk_output(), label)
}

fn pending(state: &DesktopState) -> Vec<PendingDisplay> {
    settings_state(state)
        .expect("the panel must be open")
        .displays
}

/// Two side-by-side 1920x1080 displays, the left one primary, which is the
/// smallest desktop that can carry a hidden bar at all.
fn two_desk_state() -> DesktopState {
    let mut state = desk_state();
    state.outputs = vec![rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)];
    rehome_displays(&mut state);
    migrate_state(state)
}

fn select_display(state: DesktopState, index: usize) -> DesktopState {
    let layout = settings_layout(desk_shell()).expect("the panel stands on the first display");
    let rectangles = pending_rectangles(&pending(&state));
    let map =
        preview_map(layout.preview, &rectangles).expect("the preview maps the pending layout");
    let (state, _) = press_in(state, map.tile(rectangles[index]));
    assert_eq!(settings_state(&state).unwrap().selected, index);
    state
}

fn second_bar_hidden() -> DesktopState {
    let state = select_display(open_settings_panel(two_desk_state()), 1);
    let layout = settings_layout(desk_shell()).expect("the panel stands on the first display");
    let (state, action) = press_in(state, layout.display_bar);
    assert_eq!(action, DesktopAction::None);
    assert!(!pending(&state)[1].bar, "the row must uncheck the bar");
    let (state, action) = press_in(state, layout.apply);
    assert!(
        matches!(action, DesktopAction::ConfigureDisplays { .. }),
        "applying a bar change still hands the broker its configuration: {action:?}"
    );
    accepted_settings(state, action)
}

/// Model the broker's explicit Keep reply for tests of accepted preferences.
#[track_caller]
fn accepted_settings(mut state: DesktopState, action: DesktopAction) -> DesktopState {
    state.persistent_state = expect_configure_displays(&action)
        .persistent_state
        .clone()
        .into();
    migrate_state(state)
}

#[test]
fn the_tray_sits_immediately_left_of_the_clock() {
    let status = bar_status(desk_shell());
    let tray = status.tray.expect("a full width bar carries the tray");
    let clock = status.clock.expect("a full width bar reserves a clock box");
    // The bar's own two readings stand at its right-hand end now, and the
    // system-status group between them and the tray — directly against it,
    // because the two are one run of marks on one pitch.
    let frame_rate = status
        .frame_rate
        .expect("a full width bar reserves a frame-rate box");
    let group = status
        .status
        .expect("a full width bar carries the status group")
        .rectangle();
    assert_eq!(tray.right(), group.x);
    assert_eq!(group.right() + tray_gap(), frame_rate.x);
    assert_eq!(frame_rate.right() + frame_rate_gap(), clock.x);
    assert_eq!(clock.right() + clock_margin(), desk_output().right());
    assert!(rectangle_fits(tray, bar_rect(shell(desk_output()))));
}

#[test]
fn the_warning_badge_owns_no_tray_slot_until_there_is_something_to_say() {
    assert_eq!(
        built_in_tray_items(),
        &[TrayItem::Notifications, TrayItem::Keyboard]
    );
    let _warnings = hold_warnings(3);
    assert_eq!(
        built_in_tray_items(),
        &[
            TrayItem::Notifications,
            TrayItem::Keyboard,
            TrayItem::Warnings
        ]
    );
    let mut state = desk_state();
    refresh_scene(&mut state);
    let output = shell(state.outputs[0]);
    let item = warning_tray_item_rect(output).expect("three warnings put up their badge");
    let is_amber_run =
        |rgba| (1..=255).any(|coverage| premultiplied_rgba(warning_rgba(), coverage) == rgba);
    let amber = state
        .scene
        .iter()
        .filter(|element| is_amber_run(element.rgba))
        .collect::<Vec<_>>();
    assert!(
        amber.iter().any(|element| element.rgba == warning_rgba()),
        "the warning triangle has a solid center"
    );
    assert!(
        amber
            .iter()
            .any(|element| element.rgba[3] < warning_rgba()[3]),
        "the warning triangle softens its diagonal edges with partial coverage"
    );
    assert!(
        amber.iter().all(|element| element.rectangle.fits(item)),
        "every piece of the warning mark stays in its tray item"
    );
    let is_count_pixel = |pixel: &[u8; 4]| {
        (1..=255).any(|coverage| {
            premultiplied_rgba(warning_count_rgba(), coverage) == *pixel
                && premultiplied_rgba(warning_rgba(), coverage) != *pixel
        })
    };
    let count = state
        .scene_rasters
        .iter()
        .filter(|element| {
            element
                .image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(is_count_pixel)
        })
        .collect::<Vec<_>>();
    assert!(!count.is_empty(), "the badge spells its warning count");
    assert!(
        count.iter().all(|element| element.rectangle.fits(item)),
        "every piece of the count stays in its tray item"
    );
}

#[test]
fn the_warning_badge_stays_smooth_and_bounded_at_every_display_scale() {
    for scale_percent in scale_steps() {
        let runs = warning_badge_runs(scale_percent);
        assert!(
            !runs.is_empty() && runs.len() <= 4096,
            "the warning badge rasterized to {} scene elements at scale {scale_percent}",
            runs.len()
        );
        assert!(
            runs.iter().any(|run| run.sample == 255),
            "the warning badge needs a solid center at scale {scale_percent}"
        );
        assert!(
            runs.iter().any(|run| run.sample < 255),
            "the warning badge needs antialiased edges at scale {scale_percent}"
        );
        assert!(
            runs.iter().all(|run| run.sample > 0),
            "the warning badge emitted transparent work at scale {scale_percent}"
        );

        let scale = scale_percent as f32 / 100.0;
        let half_width = ((WARNING_BADGE_HALF_WIDTH as f32 + 0.5) * scale).ceil() as i32;
        let half_height = ((WARNING_BADGE_HALF_HEIGHT as f32 + 0.5) * scale).ceil() as i32;
        assert!(
            runs.iter().all(|run| {
                run.x >= -half_width
                    && run.y >= -half_height
                    && run.x + run.width <= half_width + 1
                    && run.y + run.height <= half_height + 1
            }),
            "the warning badge escaped its raster box at scale {scale_percent}"
        );
    }
}

#[test]
fn pressing_the_warning_badge_opens_the_general_warning_window_and_toggles_it() {
    let _warnings = hold_warnings(3);
    let state = desk_state();
    let item = warning_tray_item_rect(shell(state.outputs[0])).unwrap();
    let (state, action) = press_in(state, item);
    assert_eq!(action, DesktopAction::None);
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    assert_eq!(layout.rows.len(), 3);
    assert_eq!(
        layout
            .rows
            .iter()
            .map(|row| row.warning)
            .collect::<Vec<_>>(),
        [0, 1, 2]
    );
    assert_eq!(layout.panel.bottom(), bar_rect(shell(state.outputs[0])).y);
    assert!(rectangle_fits(layout.panel, state.outputs[0]));

    let (state, action) = press_in(state, item);
    assert_eq!(action, DesktopAction::None);
    assert!(
        owned_generation_state(&state).warning_window.is_none(),
        "a second press on the badge puts its window away"
    );
}

/// Previously, the warning window drew a scrollbar the wheel moved, but a
/// press on it, thumb or track, landed on nothing.
#[test]
fn the_warning_windows_scrollbar_pages_and_its_thumb_is_dragged() {
    let _warnings = hold_warnings(40);
    let mut state = desk_state();
    set_warning_window(&mut state, 0);
    let first = |state: &DesktopState| owned_generation_state(state).warning_window.unwrap().first;
    let (_, layout) = open_warning_window(&state).unwrap();
    let (track, thumb) = layout.scrollbar.expect("forty warnings scroll");
    let below = pt(
        f64::from(track.x) + f64::from(track.width) / 2.0,
        (f64::from(thumb.bottom()) + f64::from(track.bottom())) / 2.0,
    );
    let (state, action) = press_button_at(state, below.x, below.y, PRIMARY_POINTER_BUTTON);
    assert_eq!(
        action,
        DesktopAction::None,
        "a press on the track opens nothing"
    );
    assert_eq!(
        first(&state),
        layout.shown,
        "a press below the thumb turns one page"
    );
    assert_eq!(row_scroll_drag(), None, "paging takes hold of nothing");

    let (_, layout) = open_warning_window(&state).unwrap();
    let (track, thumb) = layout.scrollbar.unwrap();
    let grip = centre_of(thumb);
    let (state, action) = pointer_down_button_at(state, grip.x, grip.y, PRIMARY_POINTER_BUTTON);
    assert_eq!(
        action,
        DesktopAction::None,
        "taking hold of the thumb starts nothing"
    );
    assert_eq!(
        row_scroll_drag().map(|drag| drag.view),
        Some(RowScrollView::WarningWindow)
    );
    let state = move_to(state, pt(grip.x - 120.0, f64::from(track.bottom()) + 400.0));
    let (_, layout) = open_warning_window(&state).unwrap();
    assert_eq!(
        first(&state),
        40 - layout.shown,
        "the thumb carried past its track's end shows the last warning"
    );
    let state = move_to(state, pt(grip.x, f64::from(track.y) - 400.0));
    assert_eq!(
        first(&state),
        0,
        "and carried back past its start, the first"
    );
    let state = release_button(state, PRIMARY_POINTER_BUTTON);
    assert_eq!(row_scroll_drag(), None, "the button up lets the thumb go");
    assert!(
        open_warning_window(&state).is_some(),
        "and the window is still standing"
    );
}

#[test]
fn every_warning_in_a_long_snapshot_is_reachable_by_scrolling() {
    let _warnings = hold_warnings(40);
    let mut state = desk_state();
    let device_mode = mode(7_680, 4_320, 60_000);
    state.displays[0].mode = device_mode;
    state.displays[0].modes = vec![device_mode];
    state.displays[0].scale_percent = MAX_DISPLAY_SCALE_PERCENT;
    set_warning_window(&mut state, 0);
    let mut reached = [false; 40];
    loop {
        let (_, layout) = open_warning_window(&state).unwrap();
        assert_eq!(
            layout.shown, WARNING_WINDOW_MAX_ROWS,
            "a 400% display shows as many rows as an ordinary one"
        );
        assert!(layout.scrollbar.is_some());
        for row in &layout.rows {
            reached[row.warning] = true;
        }
        if layout.first == 40 - layout.shown {
            break;
        }
        state.pointer = centre_of(layout.rows[0].rectangle);
        let (next, action) = pointer_event(state, DesktopEvent::PointerAxis { vertical: 1.0 });
        assert_eq!(action, DesktopAction::None);
        assert!(
            owned_generation_state(&next).warning_window.unwrap().first > layout.first,
            "one wheel notch advances the warning list"
        );
        state = next;
    }
    assert!(
        reached.into_iter().all(|warning| warning),
        "walking the scaled list one notch at a time must show every warning"
    );
}

#[test]
fn a_long_warning_window_keeps_visible_rows_and_the_menu_bar_named() {
    let catalog = hold_catalog(vec![catalog_app(SEEDTERM_APPLICATION_ID, 940, 620)]);
    let _warnings = hold_snapshot(
        (0..36)
            .map(|index| {
                warnings::for_test(
                    &format!("warning-{index}"),
                    &format!(
                        "Upgradeable component {index}: {}",
                        "a deliberately descriptive application name ".repeat(3)
                    ),
                    &format!(
                        "The installed release needs attention before the available release can be used: {}",
                        "a deliberately descriptive version comparison ".repeat(5)
                    ),
                )
            })
            .collect(),
    );
    for scale_percent in [100_u32, 200, 300, 400] {
        let mut state = desk_state();
        state.repository_catalog_id.clone_from(&catalog.identity);
        set_display_scale(&mut state, scale_percent);
        set_warning_window(&mut state, 0);
        let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
        assert!(
            layout.shown < 36,
            "the fixture must exercise a scrolling list at {scale_percent}%"
        );
        // Long rows wrap rather than lose words, so fewer of them fit; the
        // window still shows what fits and scrolls to the rest.
        assert!(
            (1..=WARNING_WINDOW_MAX_ROWS).contains(&layout.shown),
            "the window shows the wrapped rows that fit at {scale_percent}%"
        );
        assert!(
            layout.rows.iter().all(|row| row.title.y >= row.rectangle.y
                && row.title.bottom() <= row.detail.y
                && row.detail.bottom() <= row.rectangle.bottom()),
            "every wrapped row keeps its whole text inside it at {scale_percent}%"
        );
        assert!(
            composition_fits_at(&state, SceneDetail::IMAGES),
            "the bounded warning list must fit without shedding any bar or row detail at {scale_percent}%"
        );

        let before = state.clone();
        refresh_scene(&mut state);
        validate_migration(&before, &state).unwrap_or_else(|error| {
            panic!("the {scale_percent}% warning scene must be broker-valid: {error:#}")
        });
        let button = menu_button_rect(shell(state.outputs[0]));
        let icon = seed_icon_rect(shell(state.outputs[0]));
        assert!(
            state.scene_rasters.iter().any(|raster| {
                raster.rectangle.fits(button)
                    && raster.rectangle.x >= units(icon.right())
                    && raster.image.pixels.as_chunks::<4>().0.iter().any(|pixel| {
                        (1..=255)
                            .any(|coverage| premultiplied_rgba(text_rgba(), coverage) == *pixel)
                    })
            }),
            "a long warning list at {scale_percent}% must not make the global scene fallback remove the Menu label"
        );
        // Cached-image lines carry full glyph ink so descenders/bearings can protrude 1px outside
        // the line's layout box; thus an image is bounded to `row` and must intersect `area`.
        let has_text = |area: Rect, row: Rect, rgba: [u8; 4]| {
            state.scene.iter().any(|element| {
                element.rectangle.fits(area)
                    && (1..=255).any(|coverage| premultiplied_rgba(rgba, coverage) == element.rgba)
            }) || state.scene_rasters.iter().any(|raster| {
                raster.rectangle.fits(row)
                    && raster.rectangle.intersects(area)
                    && raster.image.pixels.as_chunks::<4>().0.iter().any(|pixel| {
                        (1..=255).any(|coverage| premultiplied_rgba(rgba, coverage) == *pixel)
                    })
            })
        };
        for row in &layout.rows {
            assert!(
                has_text(row.title, row.rectangle, text_rgba()),
                "visible warning {} must keep its title at {scale_percent}%",
                row.warning
            );
            assert!(
                has_text(row.detail, row.rectangle, calendar_heading_rgba()),
                "visible warning {} must keep its detail at {scale_percent}%",
                row.warning
            );
            assert!(
                has_text(row.close, row.rectangle, tray_icon_rgba()),
                "visible warning {} must keep its close mark at {scale_percent}%",
                row.warning
            );
        }
    }
}

/// Scroll ticks move every visible row, so each row's name and reading must be cached images at all
/// scales—preventing the old regression of recomposing coverage runs or shrinking row count on
/// scaled displays.
#[test]
fn warning_rows_scroll_as_cached_images_at_every_display_scale() {
    let _warnings = hold_warnings(40);
    for scale_percent in [100_u32, 175, 200, 300, 400] {
        let mut state = desk_state();
        set_display_scale(&mut state, scale_percent);
        for first in [0, 7, 19, 32, 0] {
            set_warning_window(&mut state, first);
            let before = state.clone();
            refresh_scene(&mut state);
            validate_migration(&before, &state).unwrap_or_else(|error| {
                panic!("the {scale_percent}% warning scene must be broker-valid: {error:#}")
            });
            let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
            assert_eq!(layout.first, first);
            assert_eq!(
                layout.shown, WARNING_WINDOW_MAX_ROWS,
                "a {scale_percent}% display shows as many rows as an ordinary one"
            );
            for row in &layout.rows {
                let images = state
                    .scene_rasters
                    .iter()
                    .filter(|raster| raster.rectangle.fits(row.rectangle))
                    .count();
                assert_eq!(
                    images, 2,
                    "at {scale_percent}%, warning {} must carry its name and reading as one image each",
                    row.warning
                );
                for (area, rgba) in [
                    (row.title, text_rgba()),
                    (row.detail, calendar_heading_rgba()),
                ] {
                    assert!(
                        !state.scene.iter().any(|element| {
                            element.rectangle.fits(area)
                                && (1..=255)
                                    .any(|coverage| premultiplied_rgba(rgba, coverage) == element.rgba)
                        }),
                        "at {scale_percent}%, warning {} must not draw its text out of coverage runs",
                        row.warning
                    );
                }
            }
        }
    }
}

#[test]
fn warning_details_and_titles_yield_before_shell_control_labels() {
    let _warnings = hold_warnings(1);
    let mut state = desk_state();
    set_warning_window(&mut state, 0);
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    let row = layout.rows[0];
    let has_text = |scene: &SceneComposition, area: Rect, rgba: [u8; 4]| {
        scene.elements.iter().any(|element| {
            element.rectangle.fits(area)
                && (1..=255).any(|coverage| premultiplied_rgba(rgba, coverage) == element.rgba)
        })
    };

    let controls = compose_scene(&state, None, SceneDetail::CONTROLS);
    assert!(has_text(&controls, row.title, text_rgba()));
    assert!(
        !has_text(&controls, row.detail, calendar_heading_rgba()),
        "a warning's secondary reading yields before the title that identifies its row"
    );

    let entries = compose_scene(&state, None, SceneDetail::ENTRIES);
    assert!(
        !has_text(&entries, row.title, text_rgba()),
        "warning row names yield with other list-entry names"
    );
    assert!(
        has_text(&entries, layout.title, text_rgba()),
        "the warning panel's heading remains a shell control label"
    );
    let button = menu_button_rect(shell(state.outputs[0]));
    let icon = seed_icon_rect(shell(state.outputs[0]));
    assert!(
        entries.rasters.iter().any(|raster| {
            raster.rectangle.fits(button)
                && raster.rectangle.x >= units(icon.right())
                && raster.image.pixels.as_chunks::<4>().0.iter().any(|pixel| {
                    (1..=255).any(|coverage| premultiplied_rgba(text_rgba(), coverage) == *pixel)
                })
        }),
        "the Menu label remains after the warning list has yielded all of its own row text"
    );
}

#[test]
fn a_warning_window_closes_when_its_last_warning_is_resolved() {
    let _warnings = hold_warnings(1);
    let mut state = desk_state();
    set_warning_window(&mut state, 0);
    assert!(open_warning_window(&state).is_some());
    WARNINGS.with(|warnings| *warnings.borrow_mut() = Arc::new(Vec::new()));
    state = migrate_state(state);
    assert!(owned_generation_state(&state).warning_window.is_none());
    assert!(
        built_in_tray_items()
            .iter()
            .all(|item| *item != TrayItem::Warnings),
        "resolving the last warning takes its badge away too"
    );
}

/// The Rust toolchain row carries both releases and what a press does, so all
/// of it has to be readable in its row rather than cut short — with releases
/// as long as Rust's numbering is likely to reach.
#[test]
fn a_rust_toolchain_row_reads_whole_in_the_warning_window() {
    let _warnings = hold_snapshot(vec![warnings::rust_toolchain_for_test(
        "1.200.10", "1.199.10",
    )]);
    let mut state = desk_state();
    set_warning_window(&mut state, 0);
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    let [row] = layout.rows.as_slice() else {
        panic!("the window shows the one concern");
    };
    let warnings = current_warnings();
    let warning = &warnings[row.warning];
    assert!(warning.title.contains("1.200.10") && warning.title.contains("1.199.10"));
    assert!(warning.detail.contains("Mutator chat"));
    assert!(
        text_width(body_font(), &warning.title) <= row.title.width,
        "{:?} is {} wide in a title {} wide",
        warning.title,
        text_width(body_font(), &warning.title),
        row.title.width
    );
    assert!(
        text_width(detail_font(), &warning.detail) <= row.detail.width,
        "{:?} is {} wide in a detail {} wide",
        warning.detail,
        text_width(detail_font(), &warning.detail),
        row.detail.width
    );
    assert!(
        row.icon.is_none(),
        "SeedDesk's compiler belongs to no application the row could open"
    );
}

fn open_rust_toolchain_warning_window(
    applications: Vec<CatalogApplication>,
) -> (DesktopState, WarningRowLayout, HeldWarnings, HeldCatalog) {
    let catalog = hold_catalog(applications);
    let warnings = hold_snapshot(vec![warnings::rust_toolchain_for_test("1.99.0", "1.97.1")]);
    let mut state = desk_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    let item =
        warning_tray_item_rect(shell(state.outputs[0])).expect("the warning put up its badge");
    (state, _) = press_in(state, item);
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    let [row] = layout.rows.as_slice() else {
        panic!("the window shows the one concern");
    };
    // On the row's own words, well clear of its close mark.
    state.pointer = pt(
        f64::from(row.title.x) + 1.0,
        f64::from(row.rectangle.y + row.rectangle.height / 2),
    );
    (state, *row, warnings, catalog)
}

fn warning_row_lit(state: &DesktopState, row: Rect) -> bool {
    compose_scene(state, None, SceneDetail::FULL)
        .elements
        .iter()
        .any(|element| {
            element.rgba == menu_hover_rgba() && element.rectangle == SceneRect::from_logical(row)
        })
}

/// Pressing the Rust toolchain row prepares a Mutator upgrade chat for that exact release
/// regardless of terminal catalog entries, and executes nothing until the user opens the chat.
#[test]
fn pressing_the_rust_toolchain_row_prepares_the_upgrade_chat_in_mutator() {
    let (state, row, _warnings, _catalog) =
        open_rust_toolchain_warning_window(vec![catalog_app("focus-timer", 640, 480)]);
    let inspection =
        shell_widget_inspection(&state).expect("the shell describes the row under its pointer");
    assert!(
        inspection
            .nodes
            .last()
            .expect("the pointed-at row")
            .interactive,
        "a row a press prepares a chat from is something a press does something to"
    );
    assert!(
        warning_row_lit(&state, row.rectangle),
        "and it lights up under the pointer as every row that opens something does"
    );

    let pointer = state.pointer;
    let (state, action) = press_at(state, pointer.x, pointer.y);
    let launch = expect_launch(&action);
    assert_eq!(launch.application_id, MUTATOR_APPLICATION_ID);
    assert_eq!(
        *launch.parameters,
        expected_launch_parameters(BTreeMap::from([(
            RUST_TOOLCHAIN_UPGRADE_PARAMETER.to_owned(),
            b"1.99.0".to_vec()
        )]))
    );
    validate_launch_parameters(
        &application_spec(MUTATOR_APPLICATION_ID).unwrap(),
        launch.parameters,
    )
    .unwrap();
    assert!(owned_generation_state(&state).warning_window.is_none());
    assert!(
        owned_generation_state(&state)
            .pending_terminal_command
            .is_none(),
        "no terminal is opened for it"
    );
}

/// With a Mutator window already standing, the press raises it and has the
/// chat prepared beside it, exactly as the dependency row does.
#[test]
fn the_rust_toolchain_row_reuses_the_first_mutator_window() {
    let (mut state, _row, _warnings, _catalog) =
        open_rust_toolchain_warning_window(vec![catalog_app("focus-timer", 640, 480)]);
    let target = state.windows[0].id;
    state.windows[0].application_id = Some(MUTATOR_APPLICATION_ID.to_owned());
    let pointer = state.pointer;
    let (state, action) = press_at(state, pointer.x, pointer.y);
    let job = expect_background_job(&action);
    assert_eq!(job.application_id, MUTATOR_APPLICATION_ID);
    assert_eq!(
        *job.parameters,
        BTreeMap::from([(
            RUST_TOOLCHAIN_UPGRADE_PARAMETER.to_owned(),
            b"prepare:1.99.0".to_vec()
        )])
    );
    assert_eq!(job.timeout_millis, 30_000);
    assert_eq!(state.focused_window, Some(target));
    assert!(owned_generation_state(&state).warning_window.is_none());
}

/// Guards upgrade compatibility when an older generation queued `rustup update stable` from the
/// Rust row: deserializing in a newer generation that no longer offers it must drop the command
/// (start empty) rather than rejecting `GenerationState`.
#[test]
fn a_terminal_command_this_generation_no_longer_offers_reads_as_none_waiting() {
    let mut encoded =
        serde_json::to_value(GenerationState::default()).expect("serialize the generation state");
    encoded["pending_terminal_command"] = serde_json::json!("rust_toolchain_update");
    let decoded = decode_generation_state(&encoded)
        .expect("a generation must read the state the one it replaces wrote");
    assert!(decoded.pending_terminal_command.is_none());
    encoded["pending_terminal_command"] = serde_json::json!("package_update");
    assert_eq!(
        decode_generation_state(&encoded)
            .unwrap()
            .pending_terminal_command,
        Some(TerminalCommand::PackageUpdate)
    );
}

/// An open warning window holding one concern of an app's and one of the
/// machine's, which is the mix the list is laid out for.
fn open_mixed_warning_window() -> (DesktopState, HeldWarnings, HeldCatalog) {
    let catalog = hold_catalog(vec![
        catalog_app("focus-timer", 640, 480),
        catalog_app(SEEDTERM_APPLICATION_ID, 940, 620),
    ]);
    let warnings = hold_snapshot(vec![
        warnings::application_for_test(
            "focus-timer",
            "unfinished",
            "Notice me!",
            "One work block was never finished",
        ),
        warnings::apt_for_test(
            "upgrades:0123456789abcdef",
            "1 package update is ready to install",
            "firefox",
        ),
    ]);
    let mut state = desk_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    let item =
        warning_tray_item_rect(shell(state.outputs[0])).expect("two warnings put up their badge");
    let (state, action) = press_in(state, item);
    assert_eq!(action, DesktopAction::None);
    (state, warnings, catalog)
}

#[test]
fn an_application_row_wears_its_application_and_makes_room_for_it() {
    let (mut state, _warnings, _catalog) = open_mixed_warning_window();
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    let [raised, upgrade] = layout.rows.as_slice() else {
        panic!("the window shows both concerns");
    };
    let square = raised
        .icon
        .expect("the row an app raised wears that app's own picture");
    assert!(
        upgrade.icon.is_none(),
        "an upgrade belongs to no app, so its row keeps the width it always had"
    );
    assert!(
        rectangle_fits(square, raised.rectangle) && raised.title.x >= square.right(),
        "the picture stands inside the row, and the text starts after it"
    );
    assert_eq!(
        upgrade.title.x + WARNING_WINDOW_ROW_ICON_SIZE + warning_window_row_text_gap(),
        raised.title.x,
        "the picture is the whole of the difference between the two rows"
    );
    refresh_scene(&mut state);
    assert!(
        state
            .scene
            .iter()
            .any(|element| element.rectangle.fits(square)),
        "an app with no picture of its own still marks its square"
    );
}

#[test]
fn a_warning_close_mark_deletes_the_row_until_its_source_clears_it() {
    let catalog = hold_catalog(vec![catalog_app("focus-timer", 640, 480)]);
    let warning = warnings::application_for_test(
        "focus-timer",
        "unfinished",
        "Timer is still running",
        "Stop it before closing the window",
    );
    let identity = warning.identity();
    let raw = Arc::new(warnings::WarningSnapshot::from(vec![warning.clone()]));
    let _warnings = hold_snapshot(raw.to_vec());
    let mut state = desk_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    let focused = state.focused_window;
    let item = warning_tray_item_rect(shell(state.outputs[0])).expect("the warning has a badge");
    let (mut state, action) = press_in(state, item);
    assert_eq!(action, DesktopAction::None);
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    let row = layout.rows[0];
    assert!(rectangle_fits(row.close, row.rectangle));
    assert!(row.title.right() <= row.close.x && row.detail.right() <= row.close.x);

    refresh_scene(&mut state);
    assert!(
        state.scene.iter().any(|element| {
            element.rectangle.fits(row.close)
                && (1..=255)
                    .any(|coverage| element.rgba == premultiplied_rgba(tray_icon_rgba(), coverage))
        }),
        "the row draws a visible close mark inside its control"
    );
    let mut pointed = state.clone();
    pointed.pointer = centre_of(row.close);
    let inspection = shell_widget_inspection(&pointed)
        .expect("the shell describes the warning close mark under its pointer");
    let close = inspection.nodes.last().expect("the pointed-at control");
    assert_eq!(close.label, "Delete warning");
    assert_eq!(close.role, "button");
    assert!(close.interactive);
    assert_eq!(close.region, WidgetRegion::logical(row.close));

    let (mut state, action) = press_in(state, row.close);
    assert_eq!(
        action,
        DesktopAction::None,
        "the close mark deletes the warning instead of opening its app"
    );
    assert_eq!(state.focused_window, focused);
    assert_eq!(warning_count(), 0);
    assert!(owned_generation_state(&state).warning_window.is_none());
    assert!(
        built_in_tray_items()
            .iter()
            .all(|item| *item != TrayItem::Warnings),
        "deleting the last row takes away its badge and empty window"
    );
    assert!(owned_persistent_state(&state)
        .deleted_warnings
        .contains(&identity));

    set_warning_snapshot(&mut state, Arc::clone(&raw));
    assert_eq!(
        warning_count(),
        0,
        "an unchanged source snapshot must not put the deleted row straight back"
    );
    assert_eq!(
        warning_dismissals(&state),
        warnings::Dismissals::from([(
            "focus-timer".to_owned(),
            BTreeSet::from(["unfinished".to_owned()])
        )]),
        "the application is told which of its rows was deleted, under its own key"
    );
    assert!(owned_persistent_state(&state)
        .deleted_warnings
        .contains(&identity));

    set_warning_snapshot(
        &mut state,
        Arc::new(warnings::WarningSnapshot::answered(
            Vec::new(),
            ["application"],
        )),
    );
    assert!(owned_persistent_state(&state).deleted_warnings.is_empty());
    assert!(
        warning_dismissals(&state).is_empty(),
        "a deletion the list has forgotten is no longer reported"
    );
    set_warning_snapshot(&mut state, raw);
    assert_eq!(
        warning_count(),
        1,
        "after the source clears the identity, a later occurrence may stand again"
    );
}

#[test]
fn deleting_one_repository_apps_warning_does_not_hide_another_repositorys_same_id_warning() {
    let catalog = hold_catalog(vec![catalog_app("focus-timer", 640, 480)]);
    let from_a = warnings::repository_application_for_test(
        "focus-timer",
        "repo-a",
        "unfinished",
        "Repo A timer",
        "From repo A",
    );
    let from_b = warnings::repository_application_for_test(
        "focus-timer",
        "repo-b",
        "unfinished",
        "Repo B timer",
        "From repo B",
    );
    let snap_a = Arc::new(warnings::WarningSnapshot::from(vec![from_a.clone()]));
    let snap_b_incomplete = Arc::new(warnings::WarningSnapshot::answered(
        vec![from_b.clone()],
        std::iter::empty::<&str>(),
    ));
    let snap_b_complete = Arc::new(warnings::WarningSnapshot::from(vec![from_b.clone()]));
    let _warnings = hold_snapshot(snap_a.to_vec());
    let mut state = desk_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    set_warning_snapshot(&mut state, Arc::clone(&snap_a));
    let item = warning_tray_item_rect(shell(state.outputs[0])).expect("the warning has a badge");
    let (state, _) = press_in(state, item);
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    let (mut state, action) = press_in(state, layout.rows[0].close);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(warning_count(), 0);
    assert!(owned_persistent_state(&state)
        .deleted_warnings
        .contains(&from_a.identity()));

    // While repo-a's deletion still stands (an incomplete snapshot has not
    // reconciled it away), a snapshot holding the same app id and key from
    // repo-b still shows repo-b's row and reports no dismissal for that app.
    set_warning_snapshot(&mut state, Arc::clone(&snap_b_incomplete));
    assert_eq!(warning_count(), 1);
    assert!(warning_dismissals(&state).is_empty());
    assert!(warning_dismissal_update(&state).repositories.is_empty());

    // Seeing repo-a's row again keeps it deleted and attributes the mirrored
    // dismissal to repo-a.
    set_warning_snapshot(&mut state, Arc::clone(&snap_a));
    assert_eq!(warning_count(), 0);
    assert_eq!(
        warning_dismissals(&state),
        warnings::Dismissals::from([(
            "focus-timer".to_owned(),
            BTreeSet::from(["unfinished".to_owned()])
        )])
    );
    assert_eq!(
        warning_dismissal_update(&state).repositories,
        BTreeMap::from([("focus-timer".to_owned(), "repo-a".to_owned())])
    );

    // A complete snapshot holding only repo-b's row shows it, reports no
    // dismissal for that app, and reconciles away repo-a's absent deletion.
    set_warning_snapshot(&mut state, snap_b_complete);
    assert_eq!(warning_count(), 1);
    assert!(warning_dismissals(&state).is_empty());
    assert!(owned_persistent_state(&state).deleted_warnings.is_empty());
}

#[test]
fn warning_sources_assigns_repositories_only_to_confined_repository_apps() {
    let own = catalog_app("stopwatch", 400, 300);
    let mut sandboxed = catalog_app("notes", 640, 480);
    sandboxed.repository = Some("repo-a".to_owned());
    let mut unconfined = catalog_app("host-tool", 640, 480);
    unconfined.repository = Some("repo-b".to_owned());
    unconfined.capabilities.host_access = true;

    assert_eq!(
        warning_sources(&[own, sandboxed, unconfined]),
        vec![
            ("stopwatch".to_owned(), None),
            ("notes".to_owned(), Some("repo-a".to_owned())),
            ("host-tool".to_owned(), None),
        ]
    );
}

#[test]
fn a_deleted_package_notice_survives_partial_answers_and_reload() {
    let row = warnings::pacman_for_test("mesa");
    let identity = row.identity();
    let raw = Arc::new(warnings::WarningSnapshot::from(vec![row]));
    let _warnings = hold_snapshot(raw.to_vec());
    let mut state = desk_state();
    update_persistent_state(&mut state, |persistent| {
        persistent.deleted_warnings.insert(identity.clone());
    });
    // Round-trip the durable state as a new generation or login reads it.
    let durable = serde_json::to_vec(&state.persistent_state).unwrap();
    state = desk_state();
    state.persistent_state = serde_json::from_slice(&durable).unwrap();
    // The first publication knows another source, while pacman is pending.
    set_warning_snapshot(
        &mut state,
        Arc::new(warnings::WarningSnapshot::answered(
            Vec::new(),
            ["application"],
        )),
    );
    assert!(owned_persistent_state(&state)
        .deleted_warnings
        .contains(&identity));
    set_warning_snapshot(&mut state, Arc::clone(&raw));
    assert_eq!(warning_count(), 0);
    // A successful host-index fallback with no rows cannot resolve pacman's
    // deleted refreshed row either. Its snapshot has no authoritative source.
    set_warning_snapshot(
        &mut state,
        Arc::new(warnings::WarningSnapshot::answered(
            Vec::new(),
            std::iter::empty::<&str>(),
        )),
    );
    assert!(owned_persistent_state(&state)
        .deleted_warnings
        .contains(&identity));
    set_warning_snapshot(&mut state, Arc::clone(&raw));
    assert_eq!(warning_count(), 0);
    set_warning_snapshot(
        &mut state,
        Arc::new(warnings::WarningSnapshot::answered(Vec::new(), ["pacman"])),
    );
    assert!(owned_persistent_state(&state).deleted_warnings.is_empty());
    set_warning_snapshot(&mut state, raw);
    assert_eq!(warning_count(), 1);
}

#[test]
fn a_press_on_a_row_that_asked_for_it_deletes_the_row_and_opens_nothing() {
    let catalog = hold_catalog(vec![catalog_app("focus-timer", 640, 480)]);
    let asked = warnings::dismissible_for_test(
        "focus-timer",
        "seen",
        "The break reminder went off",
        "Today at 15:17",
    );
    let ordinary = warnings::application_for_test(
        "focus-timer",
        "unfinished",
        "One work block was never finished",
        "",
    );
    let raw = Arc::new(warnings::WarningSnapshot::from(vec![
        asked.clone(),
        ordinary.clone(),
    ]));
    let _warnings = hold_snapshot(raw.to_vec());
    let mut state = desk_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    set_warning_snapshot(&mut state, Arc::clone(&raw));
    assert!(warning_dismissals(&state).is_empty());
    let focused = state.focused_window;
    let item = warning_tray_item_rect(shell(state.outputs[0])).expect("the warnings have a badge");
    let (state, _) = press_in(state, item);
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    let row = layout.rows[0];

    let mut pointed = state.clone();
    // On the row's own words, well clear of its close mark: what is being
    // proved is the press that would otherwise have opened the application.
    pointed.pointer = pt(f64::from(row.title.x) + 1.0, centre_of(row.rectangle).y);
    let inspection =
        shell_widget_inspection(&pointed).expect("the shell describes the row under its pointer");
    assert!(
        inspection
            .nodes
            .last()
            .expect("the pointed-at row")
            .interactive,
        "a row a press deletes is something a press does something to"
    );

    let (state, action) = press_at(state, pointed.pointer.x, pointed.pointer.y);
    assert_eq!(
        action,
        DesktopAction::None,
        "the press deletes the row instead of opening the application"
    );
    assert_eq!(state.focused_window, focused);
    assert_eq!(
        current_warnings().as_ref(),
        &[ordinary],
        "only the pressed row is deleted"
    );
    assert!(
        owned_generation_state(&state).warning_window.is_some(),
        "the list stays open on the rows that are left"
    );
    assert!(owned_persistent_state(&state)
        .deleted_warnings
        .contains(&asked.identity()));
    assert_eq!(
        warning_dismissals(&state),
        warnings::Dismissals::from([(
            "focus-timer".to_owned(),
            BTreeSet::from(["seen".to_owned()])
        )]),
        "and the application hears of it exactly as it hears of a close mark"
    );
}

#[test]
fn pressing_an_application_row_opens_the_application_that_raised_it() {
    let (state, _warnings, _catalog) = open_mixed_warning_window();
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    let raised = layout.rows[0].rectangle;
    let screen = shell(state.outputs[0]);

    let (state, action) = press_in(state, raised);
    assert_eq!(
        action,
        expected_launch("focus-timer", centered_in_work_area(screen, 640, 480))
            .with_launch_context(launch_context(0, 1)),
        "the app that raised the concern is where the concern is dealt with"
    );
    assert!(
        owned_generation_state(&state).warning_window.is_none(),
        "opening the app puts the list away, exactly as the Start menu does"
    );
}

#[test]
fn a_press_on_the_package_row_opens_one_unsubmitted_update_command_in_seedterm() {
    let _backend =
        crate::warnings::hold_package_backend(seeddesk_core::host_profiles::Backend::Dpkg);
    let (state, _warnings, _catalog) = open_mixed_warning_window();
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    let [_, upgrade] = layout.rows.as_slice() else {
        panic!("the window shows both concerns");
    };

    let mut pointed = state.clone();
    pointed.pointer = pt(
        f64::from(upgrade.title.x + 1),
        f64::from(upgrade.title.y + 1),
    );
    let inspection = shell_widget_inspection(&pointed)
        .expect("the shell describes the package row under its pointer");
    assert!(
        inspection
            .nodes
            .last()
            .expect("the pointed-at row")
            .interactive
    );
    assert!(
        warning_row_lit(&pointed, upgrade.rectangle),
        "the package row lights up as something a press opens"
    );

    let screen = shell(state.outputs[0]);
    let (mut state, action) = press_in(state, upgrade.title);
    assert_eq!(
        action,
        expected_launch(
            SEEDTERM_APPLICATION_ID,
            centered_in_work_area(screen, 940, 620)
        )
        .without_image()
        .with_launch_context(launch_context(0, 1)),
        "the row opens the catalog's SeedTerm"
    );
    assert!(owned_generation_state(&state).warning_window.is_none());
    assert_eq!(
        owned_generation_state(&state).pending_terminal_command,
        Some(TerminalCommand::PackageUpdate)
    );

    assert_eq!(
        prepare_seedterm(&mut state, 65, 11, 4243),
        ApplicationLauncherReply::Prepared {
            version: APPLICATION_LAUNCHER_SERVICE_VERSION,
            applications: vec!["focus-timer".to_owned(), SEEDTERM_APPLICATION_ID.to_owned()],
            draft: Some("sudo apt update && sudo apt upgrade".to_owned()),
        }
    );
    assert!(
        owned_generation_state(&state)
            .pending_terminal_command
            .is_none(),
        "the startup exchange claims the draft exactly once"
    );

    assert_eq!(
        prepare_seedterm_draft(&mut state, 66, 12, 4244),
        None,
        "later terminals start with an empty prompt"
    );
}

/// Each Gate Runner Server with pending updates gets its own warning row alongside the local
/// host's, and pressing it opens SeedTerm with an unsubmitted upgrade command using that server's
/// own package tool.
#[test]
fn each_servers_package_row_opens_seedterm_with_the_command_upgrading_that_server() {
    use seeddesk_core::host_profiles::Backend;
    let _backend = crate::warnings::hold_package_backend(Backend::Dpkg);
    let catalog = hold_catalog(vec![catalog_app(SEEDTERM_APPLICATION_ID, 940, 620)]);
    let _warnings = hold_snapshot(vec![
        warnings::apt_for_test(
            "upgrades:0123456789abcdef",
            "1 package update is ready to install",
            "firefox",
        ),
        warnings::server_for_test("builder", Backend::Dpkg),
        warnings::server_for_test("runner@fedora.example", Backend::Dnf),
    ]);
    for (row, offered) in [
        (0, "sudo apt update && sudo apt upgrade"),
        (
            1,
            "ssh -t builder 'sudo apt update && sudo apt upgrade'; \
             touch ~/.local/state/seeddesk/server-package-updates.rescan.builder",
        ),
        (
            2,
            "ssh -t runner@fedora.example 'sudo dnf upgrade'; \
             touch ~/.local/state/seeddesk/server-package-updates.rescan.runner@fedora.example",
        ),
    ] {
        let mut state = desk_state();
        state.repository_catalog_id.clone_from(&catalog.identity);
        let item = warning_tray_item_rect(shell(state.outputs[0])).expect("the badge stands");
        (state, _) = press_in(state, item);
        let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
        assert_eq!(
            layout.rows.len(),
            3,
            "one row per server and one for this machine"
        );
        let title = layout.rows[row].title;
        let mut pointed = state.clone();
        pointed.pointer = pt(f64::from(title.x + 1), f64::from(title.y + 1));
        assert!(
            shell_widget_inspection(&pointed)
                .expect("the shell describes the row under its pointer")
                .nodes
                .last()
                .expect("the pointed-at row")
                .interactive
        );
        let (mut state, action) = press_in(state, title);
        assert!(
            matches!(&action, DesktopAction::LaunchApplication { application_id, .. }
                if application_id == SEEDTERM_APPLICATION_ID),
            "the row opens the catalog's SeedTerm: {action:?}"
        );
        assert!(owned_generation_state(&state).warning_window.is_none());
        assert_eq!(
            prepare_seedterm_draft(&mut state, 65, 11, 4243).as_deref(),
            Some(offered)
        );
    }
}

#[test]
fn a_waiting_server_command_survives_a_reload_and_a_forged_alias_offers_nothing() {
    let mut encoded =
        serde_json::to_value(GenerationState::default()).expect("serialize the generation state");
    let waiting = TerminalCommand::ServerPackageUpdate {
        alias: "builder".to_owned(),
        source: "apt".to_owned(),
    };
    encoded["pending_terminal_command"] = serde_json::to_value(&waiting).unwrap();
    let decoded = decode_generation_state(&encoded).unwrap();
    assert_eq!(decoded.pending_terminal_command, Some(waiting));
    let forged = TerminalCommand::ServerPackageUpdate {
        alias: "builder; reboot".to_owned(),
        source: "apt".to_owned(),
    };
    assert_eq!(forged.text(), None);
}

#[test]
fn dependency_warning_opens_mutator_with_the_exact_report_identity() {
    let key = "0123456789abcdef0123456789abcdef";
    let _warnings = hold_snapshot(vec![warnings::dependency_for_test(key)]);
    let mut state = desk_state();
    let item = warning_tray_item_rect(shell(state.outputs[0])).unwrap();
    (state, _) = press_in(state, item);
    let (_, layout) = open_warning_window(&state).unwrap();
    let row = layout.rows[0].title;
    state.pointer = pt(f64::from(row.x + 1), f64::from(row.y + 1));
    assert!(
        shell_widget_inspection(&state)
            .unwrap()
            .nodes
            .last()
            .unwrap()
            .interactive
    );
    let (state, action) = press_in(state, row);
    let launch = expect_launch(&action);
    assert_eq!(launch.application_id, MUTATOR_APPLICATION_ID);
    assert_eq!(
        *launch.parameters,
        expected_launch_parameters(BTreeMap::from([(
            DEPENDENCY_UPDATES_PARAMETER.to_owned(),
            key.as_bytes().to_vec()
        )]))
    );
    assert!(owned_generation_state(&state).warning_window.is_none());
    let spec = generation_manifest(desktop_policy())
        .applications
        .into_iter()
        .find(|app| app.id == MUTATOR_APPLICATION_ID)
        .unwrap();
    validate_launch_parameters(&spec, launch.parameters).unwrap();
}

/// A checkout with no commits of its own takes an official update with
/// `make update`: its row opens SeedTerm with that command typed in for that
/// checkout, never submitted, and prepares no Mutator chat.
#[test]
fn an_unmodified_checkouts_official_row_opens_seedterm_with_make_update() {
    let catalog = hold_catalog(vec![catalog_app(SEEDTERM_APPLICATION_ID, 940, 620)]);
    let commit = "a".repeat(40);
    let checkout = std::path::Path::new("/home/me/SeedDesk");
    let _warnings = hold_snapshot(vec![warnings::official_fast_forward_for_test(
        &commit, checkout,
    )]);
    let mut state = desk_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    let item = warning_tray_item_rect(shell(state.outputs[0])).expect("the badge stands");
    (state, _) = press_in(state, item);
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    assert!(current_warnings()[0].official_update_key().is_none());
    assert!(!warning_row_answers_press(&current_warnings()[0], &[]));
    let (mut state, action) = press_in(state, layout.rows[0].title);
    assert!(
        matches!(&action, DesktopAction::LaunchApplication { application_id, .. }
            if application_id == SEEDTERM_APPLICATION_ID),
        "the row opens SeedTerm, not Mutator: {action:?}"
    );
    assert_eq!(
        prepare_seedterm_draft(&mut state, 65, 11, 4243).as_deref(),
        Some("cd '/home/me/SeedDesk' && make update")
    );
}

#[test]
fn official_warning_opens_or_reuses_mutator_with_its_pinned_commit() {
    let commit = "a".repeat(40);
    let key = format!("official:{commit}");
    let _warnings = hold_snapshot(vec![warnings::official_for_test(&commit)]);
    for existing in [false, true] {
        let mut state = desk_state();
        if existing {
            state.windows[0].application_id = Some(MUTATOR_APPLICATION_ID.to_owned());
        }
        let item = warning_tray_item_rect(shell(state.outputs[0])).unwrap();
        (state, _) = press_in(state, item);
        let (_, layout) = open_warning_window(&state).unwrap();
        assert!(warning_row_answers_press(&current_warnings()[0], &[]));
        let (_, action) = press_in(state, layout.rows[0].title);
        let parameters = match action {
            DesktopAction::LaunchApplication {
                application_id,
                parameters,
                ..
            } if !existing => {
                assert_eq!(application_id, MUTATOR_APPLICATION_ID);
                parameters
            }
            DesktopAction::StartBackgroundJob {
                application_id,
                parameters,
                ..
            } if existing => {
                assert_eq!(application_id, MUTATOR_APPLICATION_ID);
                parameters
            }
            other => panic!("the official update must reach Mutator: {other:?}"),
        };
        assert_eq!(
            parameters.get(DEPENDENCY_UPDATES_PARAMETER),
            Some(&format!("{}{key}", if existing { "prepare:" } else { "" }).into_bytes())
        );
        validate_launch_parameters(
            &application_spec(MUTATOR_APPLICATION_ID).unwrap(),
            &parameters,
        )
        .unwrap();
    }
}

#[test]
fn dependency_warning_reuses_the_first_mutator_window() {
    let key = "0123456789abcdef0123456789abcdef";
    let _warnings = hold_snapshot(vec![warnings::dependency_for_test(key)]);
    for (multiple, minimized, another_desktop) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (true, true, true),
    ] {
        let mut state = desk_state();
        let target = state.windows[0].id;
        state.windows[0].application_id = Some(MUTATOR_APPLICATION_ID.to_owned());
        if multiple {
            state.windows[1].application_id = Some(MUTATOR_APPLICATION_ID.to_owned());
        }
        if minimized {
            minimize_window(&mut state, target);
        }
        if another_desktop {
            switch_virtual_desktop(&mut state, 1);
        }
        let item = warning_tray_item_rect(shell(state.outputs[0])).unwrap();
        (state, _) = press_in(state, item);
        let (_, layout) = open_warning_window(&state).unwrap();
        let (state, action) = press_in(state, layout.rows[0].title);
        let job = expect_background_job(&action);
        assert_eq!(job.application_id, MUTATOR_APPLICATION_ID);
        assert_eq!(
            *job.parameters,
            BTreeMap::from([(
                DEPENDENCY_UPDATES_PARAMETER.to_owned(),
                format!("prepare:{key}").into_bytes()
            )])
        );
        assert_eq!(job.timeout_millis, 30_000);
        assert_eq!(state.focused_window, Some(target));
        assert_eq!(active_virtual_desktop(&state), 0);
        assert!(window_is_shown(&state, target));
        assert!(owned_generation_state(&state).warning_window.is_none());
        validate_launch_parameters(
            &application_spec(MUTATOR_APPLICATION_ID).unwrap(),
            job.parameters,
        )
        .unwrap();
    }
}

#[test]
fn dependency_scans_are_bounded_and_do_not_duplicate_across_reload() {
    let mut state = desk_state();
    let scan = |state: &mut DesktopState, now| {
        schedule_dependency_scan_with_preferences(state, now, || {
            Ok(seeddesk_ui::network_activity::Preferences::ENABLED)
        })
    };
    let action = scan(&mut state, 1000);
    let view = expect_background_job(&action);
    assert_eq!(
        view.parameters.get(DEPENDENCY_UPDATES_PARAMETER),
        Some(&b"scan".to_vec())
    );
    assert_eq!(view.timeout_millis, 300_000);
    assert_eq!(
        owned_generation_state(&state).dependency_scan_job,
        Some(view.job)
    );
    let mut restored: DesktopState =
        serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert_eq!(scan(&mut restored, 2000), DesktopAction::None);
    update_generation_state(&mut restored, |generation| {
        generation.dependency_scan_job = None
    });
    assert_eq!(scan(&mut restored, 1100), DesktopAction::None);
    assert!(matches!(
        scan(&mut restored, 1300),
        DesktopAction::StartBackgroundJob { .. }
    ));
}

/// The Rust and X server source checks concern SeedDesk's own sources: without
/// Maintainer Mode neither starts a scan nor is expected to report, whatever
/// their switches say.
#[test]
fn checks_of_seeddesks_own_sources_run_only_in_maintainer_mode() {
    use seeddesk_ui::network_activity::{self, MaintainerModeDocument, Preferences};
    let home = tempfile::tempdir().unwrap();
    let choices = network_activity::path_for_home(home.path());
    std::fs::create_dir_all(choices.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(
        &choices,
        serde_json::to_vec(&Preferences {
            rust_releases: true,
            native_sources: true,
            ..Preferences::DISABLED
        })
        .unwrap(),
    )
    .unwrap();
    let mut state = desk_state();
    assert_eq!(
        schedule_dependency_scan(&mut state, Some(home.path()), 1000),
        DesktopAction::None
    );
    assert_eq!(
        owned_generation_state(&state)
            .update_checks
            .rust_expected_since,
        None
    );
    let published = network_activity::maintainer_mode_path(home.path());
    std::fs::create_dir_all(published.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(
        &published,
        serde_json::to_vec(&MaintainerModeDocument::new(true)).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        schedule_dependency_scan(&mut state, Some(home.path()), 1400),
        DesktopAction::StartBackgroundJob { .. }
    ));
    assert_eq!(
        owned_generation_state(&state)
            .update_checks
            .rust_expected_since,
        Some(1400)
    );
}

#[test]
fn an_explicit_official_check_runs_with_automatic_checks_off_and_survives_reload() {
    use seeddesk_ui::network_activity::{self, Preferences};
    let home = tempfile::tempdir().unwrap();
    let mut state = desk_state();
    assert_eq!(
        schedule_dependency_scan(&mut state, Some(home.path()), 1000),
        DesktopAction::None
    );
    let request = network_activity::official_check_request(home.path());
    std::fs::create_dir_all(request.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(request, b"check\n").unwrap();
    let action = schedule_dependency_scan(&mut state, Some(home.path()), 1001);
    let view = expect_background_job(&action);
    let job = view.job;
    assert_eq!(
        view.parameters.get(DEPENDENCY_UPDATES_PARAMETER),
        Some(&b"official:scan-now".to_vec())
    );
    let mut restored: DesktopState =
        serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert_eq!(
        schedule_dependency_scan(&mut restored, Some(home.path()), 1002),
        DesktopAction::None
    );
    std::fs::remove_file(network_activity::official_check_request(home.path())).unwrap();
    dependency_scan_ended(&mut restored, job, BackgroundJobOutcome::Completed);
    assert_eq!(
        schedule_dependency_scan(&mut restored, Some(home.path()), 1300),
        DesktopAction::None
    );
    assert_eq!(
        network_activity::read(&network_activity::path_for_home(home.path())).unwrap(),
        Preferences::DISABLED
    );
    assert!(matches!(
        schedule_dependency_scan_with_preferences(&mut restored, 1600, || Ok(Preferences {
            official_updates: true,
            ..Preferences::DISABLED
        })),
        DesktopAction::StartBackgroundJob { .. }
    ));
    assert_eq!(
        owned_generation_state(&restored)
            .update_checks
            .official_expected_since,
        Some(1600)
    );
}

#[test]
fn disabled_automatic_checks_start_no_helper_and_reenabling_preserves_the_cadence() {
    use seeddesk_ui::network_activity::Preferences;
    let mut state = desk_state();
    assert_eq!(
        schedule_dependency_scan_with_preferences(&mut state, 1000, || Ok(Preferences::DISABLED)),
        DesktopAction::None
    );
    assert_eq!(owned_generation_state(&state).dependency_scan_job, None);
    assert_eq!(
        schedule_dependency_scan_with_preferences(&mut state, 1100, || {
            panic!("no preferences read before the next poll")
        }),
        DesktopAction::None
    );
    assert!(matches!(
        schedule_dependency_scan_with_preferences(&mut state, 1300, || Ok(Preferences {
            dependency_updates: false,
            ..Preferences::ENABLED
        })),
        DesktopAction::StartBackgroundJob { .. }
    ));
    let facts = owned_generation_state(&state).update_checks;
    assert_eq!(
        facts.dependencies_expected_since, None,
        "switched off by the person"
    );
    assert_eq!(facts.rust_expected_since, Some(1300));
    assert!(!facts.choices_unreadable);
}

/// Unreadable scheduler preferences halt checks and must be reported by the out-of-date warning as
/// a failure (not user opt-out), preserving the last check outcome across reloads.
#[test]
fn unreadable_choices_and_failed_checks_are_noted_for_the_out_of_date_warning() {
    use seeddesk_ui::network_activity::Preferences;
    let mut state = desk_state();
    assert_eq!(
        schedule_dependency_scan_with_preferences(&mut state, 1000, || {
            Err("SeedDesk could not find your home directory.".to_owned())
        }),
        DesktopAction::None,
        "nothing unreadable authorizes a check"
    );
    let facts = owned_generation_state(&state).update_checks;
    assert!(facts.choices_unreadable);
    assert_eq!(facts.dependencies_expected_since, Some(1000));
    assert_eq!(facts.rust_expected_since, Some(1000));

    let job = expect_background_job(&schedule_dependency_scan_with_preferences(
        &mut state,
        1300,
        || Ok(Preferences::ENABLED),
    ))
    .job;
    let facts = owned_generation_state(&state).update_checks;
    assert!(!facts.choices_unreadable);
    assert_eq!(
        facts.dependencies_expected_since,
        Some(1000),
        "still expected since it first was"
    );

    let (state, _) = pointer_event(
        state,
        background_job_ended(job + 1, BackgroundJobOutcome::Failed),
    );
    assert_eq!(
        owned_generation_state(&state).update_checks.last_outcome,
        None
    );
    let (state, _) = pointer_event(
        state,
        background_job_ended(job, BackgroundJobOutcome::TimedOut),
    );
    let restored: DesktopState =
        serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    let generation = owned_generation_state(&restored);
    assert_eq!(generation.dependency_scan_job, None);
    assert_eq!(
        generation.update_checks.last_outcome,
        Some(BackgroundJobOutcome::TimedOut)
    );
    assert_eq!(
        generation.update_checks.dependencies_expected_since,
        Some(1000)
    );
}

/// Because the broker spawns the desktop with an empty environment, automatic-check prefs must come
/// only from the handshake's session home (never `HOME`); pre-handshake, nothing runs or records
/// failure/choice.
#[test]
fn automatic_checks_read_the_choices_saved_in_the_session_home() {
    use seeddesk_ui::network_activity::{path_for_home, Preferences};
    let home = tempfile::tempdir().expect("a session home");
    let choices = path_for_home(home.path());
    let save = |preferences: Preferences| {
        fs::create_dir_all(choices.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&choices, serde_json::to_vec(&preferences).unwrap()).unwrap();
    };
    let finish = |state: DesktopState| {
        let job = owned_generation_state(&state)
            .dependency_scan_job
            .expect("a check is running");
        let (state, _) = pointer_event(
            state,
            background_job_ended(job, BackgroundJobOutcome::Completed),
        );
        state
    };
    let mut state = desk_state();

    assert_eq!(
        schedule_dependency_scan(&mut state, None, 1000),
        DesktopAction::None,
        "nothing is checked before the handshake names a home"
    );
    let generation = owned_generation_state(&state);
    assert_eq!(
        generation.update_checks,
        Default::default(),
        "no home is neither the person's choice nor a failure"
    );
    assert_eq!(
        generation.dependency_scan_after, 0,
        "the first tick with a home asks at once"
    );

    assert_eq!(
        schedule_dependency_scan(&mut state, Some(home.path()), 1000),
        DesktopAction::None,
        "a session home with no saved choices runs no check"
    );
    assert_eq!(
        owned_generation_state(&state).update_checks,
        Default::default(),
        "nothing switched on is neither expected nor a failure"
    );

    // Maintainer Mode, which the Mutator also publishes in the session home,
    // lets the Rust check run as well
    // (`checks_of_seeddesks_own_sources_run_only_in_maintainer_mode`).
    let maintainer_mode = seeddesk_ui::network_activity::maintainer_mode_path(home.path());
    fs::create_dir_all(maintainer_mode.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(
        &maintainer_mode,
        serde_json::to_vec(&seeddesk_ui::network_activity::MaintainerModeDocument::new(
            true,
        ))
        .unwrap(),
    )
    .unwrap();
    save(Preferences::ENABLED);
    assert!(
        matches!(
            schedule_dependency_scan(&mut state, Some(home.path()), 1300),
            DesktopAction::StartBackgroundJob { .. }
        ),
        "the checks switched on in the session home run"
    );
    let facts = owned_generation_state(&state).update_checks;
    assert!(!facts.choices_unreadable);
    assert_eq!(facts.dependencies_expected_since, Some(1300));
    assert_eq!(facts.rust_expected_since, Some(1300));
    let mut state = finish(state);

    save(Preferences {
        dependency_updates: false,
        ..Preferences::ENABLED
    });
    assert!(
        matches!(
            schedule_dependency_scan(&mut state, Some(home.path()), 1600),
            DesktopAction::StartBackgroundJob { .. }
        ),
        "the checks still switched on run"
    );
    let facts = owned_generation_state(&state).update_checks;
    assert_eq!(
        facts.dependencies_expected_since, None,
        "dependency checks are switched off in the session home"
    );
    assert_eq!(facts.rust_expected_since, Some(1300));
    assert!(!facts.choices_unreadable);
    let mut state = finish(state);

    save(Preferences::DISABLED);
    assert_eq!(
        schedule_dependency_scan(&mut state, Some(home.path()), 1900),
        DesktopAction::None,
        "every check switched off in the session home starts no helper"
    );
    assert_eq!(owned_generation_state(&state).dependency_scan_job, None);
}

#[test]
fn the_package_row_opens_nothing_without_seedterm() {
    let _backend =
        crate::warnings::hold_package_backend(seeddesk_core::host_profiles::Backend::Dpkg);
    let catalog = hold_catalog(vec![catalog_app("focus-timer", 640, 480)]);
    let _warnings = hold_snapshot(vec![warnings::apt_for_test(
        "upgrades:0123456789abcdef",
        "3 package updates are ready to install",
        "curl, firefox, libwidget",
    )]);
    let mut state = desk_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    let item = warning_tray_item_rect(shell(state.outputs[0])).expect("the warning has a badge");
    (state, _) = press_in(state, item);
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    let title = layout.rows[0].title;
    state.pointer = pt(f64::from(title.x + 1), f64::from(title.y + 1));
    assert!(
        !shell_widget_inspection(&state)
            .unwrap()
            .nodes
            .last()
            .unwrap()
            .interactive
    );
    let (state, action) = press_in(state, title);
    assert_eq!(action, DesktopAction::None);
    assert!(owned_generation_state(&state).warning_window.is_some());
    assert!(owned_generation_state(&state)
        .pending_terminal_command
        .is_none());
}

/// Settings' network warnings name its network page, so a press on one opens
/// Settings there rather than on whichever page it opens on.
#[test]
fn a_row_naming_a_section_opens_its_application_at_that_section() {
    let catalog = hold_catalog(vec![catalog_app(SETTINGS_APPLICATION_ID, 1280, 800)]);
    let _warnings = hold_snapshot(vec![warnings::sectioned_for_test(
        SETTINGS_APPLICATION_ID,
        "offline",
        "This machine is not on any network",
        "Open Network in Settings to connect one",
        "network",
    )]);
    let mut state = desk_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    let item =
        warning_tray_item_rect(shell(state.outputs[0])).expect("the warning put up its badge");
    let (state, _) = press_in(state, item);
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    let (state, action) = press_in(state, layout.rows[0].rectangle);
    assert!(
        matches!(&action, DesktopAction::LaunchApplication { application_id, .. }
            if application_id == SETTINGS_APPLICATION_ID),
        "the row did not open Settings: {action:?}"
    );
    assert!(owned_generation_state(&state).warning_window.is_none());
    let pending = &owned_generation_state(&state).activation.pending;
    assert!(
        pending
            .iter()
            .any(|pending| pending.application_id == SETTINGS_APPLICATION_ID
                && pending.section == "network"),
        "Settings was not asked for its network page: {pending:?}"
    );
}

#[test]
fn a_row_naming_an_application_this_catalog_no_longer_carries_opens_nothing() {
    let catalog = hold_catalog(Vec::new());
    let _warnings = hold_snapshot(vec![warnings::application_for_test(
        "focus-timer",
        "unfinished",
        "Notice me!",
        "One work block was never finished",
    )]);
    let mut state = desk_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    let item =
        warning_tray_item_rect(shell(state.outputs[0])).expect("the warning put up its badge");
    let (state, _) = press_in(state, item);
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    let (state, action) = press_in(state, layout.rows[0].rectangle);
    assert_eq!(action, DesktopAction::None);
    assert!(
        owned_generation_state(&state).warning_window.is_some(),
        "there is nothing to open and therefore no reason to put the list away"
    );
}

#[test]
fn an_unfinished_first_scan_does_not_discard_an_open_warning_window() {
    let _warnings = hold_warnings(1);
    let mut state = desk_state();
    set_warning_window(&mut state, 0);
    WARNINGS.with(|warnings| *warnings.borrow_mut() = Arc::new(Vec::new()));
    let outputs = shell_outputs(&state);
    settle_warning_window(&mut state, &outputs, false);
    assert_eq!(
        owned_generation_state(&state).warning_window,
        Some(WarningWindow {
            output: 0,
            first: 0,
        })
    );
}

use seeddesk_core::desktop_protocol::{DesktopInlay, MAX_INLAYS};

fn offering(state: DesktopState, roles: &[&str]) -> DesktopState {
    let mut state = state;
    state.inlays = roles
        .iter()
        .enumerate()
        .map(|(index, role)| DesktopInlay {
            id: index as u64 + 1,
            role: (*role).to_owned(),
            mapped: true,
            placement: None,
        })
        .collect();
    migrate_state(state)
}

fn offered_tray(state: &DesktopState) -> Rect {
    shell_outputs(state)
        .into_iter()
        .find(|output| output.tray_inlays > 0)
        .and_then(|output| bar_status(output).tray)
        .expect("a full width bar carries a tray with room for an offered icon")
}

/// A program draws its own tray icon, so the shell owes it a box of its
/// own on the strip — left of the shell's own controls, which must not
/// move as programs come and go.
#[test]
fn an_offered_tray_icon_gets_a_box_left_of_the_shells_own_items() {
    let bare = offering(desk_state(), &[]);
    let shell_item = tray_item_rect(BarEdge::Bottom, offered_tray_or_none(&bare), 0);
    let state = offering(desk_state(), &[TRAY_ICON_ROLE, TRAY_ICON_ROLE]);
    let tray = offered_tray(&state);
    assert_eq!(
        tray_item_rect(BarEdge::Bottom, tray, 0),
        shell_item,
        "the shell's own tray item must keep its place beside the clock"
    );
    let placements = state
        .inlays
        .iter()
        .map(|inlay| inlay.placement.expect("both offers were placed"))
        .collect::<Vec<_>>();
    assert_eq!(placements.len(), 2);
    assert!(
        placements[0].x > placements[1].x,
        "the older offer stands nearer the shell's own items: {placements:?}"
    );
    for placement in &placements {
        assert!(
            rectangle_fits(*placement, bar_rect(shell(desk_output()))),
            "an offered icon stands inside the bar: {placement:?}"
        );
        assert!(placement.x >= tray.x && placement.right() <= shell_item.x);
    }
    assert!(
        placements[0].x >= placements[1].right(),
        "two offered icons never overlap: {placements:?}"
    );
}

fn offered_tray_or_none(state: &DesktopState) -> Rect {
    bar_status(shell_outputs(state).remove(0))
        .tray
        .expect("a full width bar carries the tray")
}

/// The role names a shell reads are its own policy. One it does not read
/// is not a reason to refuse the offer — the client keeps it standing —
/// but it is never given a box.
#[test]
fn an_offer_this_shell_does_not_read_is_shown_nowhere() {
    let state = offering(desk_state(), &["applet", TRAY_ICON_ROLE]);
    assert_eq!(state.inlays[0].placement, None);
    assert!(
        state.inlays[1].placement.is_some(),
        "an offer the shell does read is placed even behind one it does not"
    );
    assert_eq!(
        tray_item_count(BarEdge::Bottom, offered_tray(&state)),
        built_in_tray_items().len() + 1,
        "the strip only widens for the offers it actually shows"
    );
}

/// A program's icon is drawn above the shell's own art, so anything the
/// shell lays over the whole desktop has to take it away rather than be
/// drawn under it.
#[test]
fn a_curtained_or_snipping_desktop_shows_no_offered_icon() {
    for cover in ["locked", "snip"] {
        let mut state = desk_state();
        let outputs = state.outputs.clone();
        update_generation_state(&mut state, |generation| match cover {
            "locked" => generation.lock = Some(Lock::default()),
            _ => {
                generation.snip = Some(Snip {
                    frame: 1,
                    output: 0,
                    mode: SnipMode::Everything,
                    kind: SnipKind::Picture,
                    quality: RecordingQuality::Balanced,
                    microphone: false,
                    system: false,
                    camera: false,
                    outputs,
                    windows: Vec::new(),
                    focused_window: None,
                    drag: None,
                });
            }
        });
        if cover == "snip" {
            state.appearance.held_desktop_frame = Some(HeldDesktopFrame {
                frame: 1,
                presented: true,
            });
        }
        let state = offering(state, &[TRAY_ICON_ROLE]);
        assert_eq!(
            state.inlays[0].placement, None,
            "a {cover} desktop covers everything, so it shows no program's icon"
        );
    }
}

/// A client has one surface, so its icon stands on one bar. The rest of
/// the desktop's bars carry the shell's own items alone.
#[test]
fn an_offered_icon_stands_on_exactly_one_bar() {
    let state = offering(two_desk_state(), &[TRAY_ICON_ROLE]);
    let placement = state.inlays[0].placement.expect("the offer was placed");
    let placed = shell_outputs(&state)
        .into_iter()
        .filter(|output| rectangle_fits(placement, bar_rect(*output)))
        .count();
    assert_eq!(placed, 1, "one surface stands in one place");
    let strips = shell_outputs(&state)
        .into_iter()
        .filter_map(|output| bar_status(output).tray)
        .map(|tray| tray_item_count(BarEdge::Bottom, tray))
        .collect::<Vec<_>>();
    assert_eq!(
        strips,
        vec![built_in_tray_items().len() + 1, built_in_tray_items().len()]
    );
}

/// Verifies the generated D-Bus launcher config is accepted by the system bus launcher and places
/// its socket in `SESSION_BUS_DIRECTORY` where the tray host watches; otherwise the tray stays
/// empty.
#[test]
fn a_program_launched_under_the_desktops_configuration_gets_a_bus_it_watches() {
    let directory = tempfile::tempdir().expect("a directory to keep the bus in");
    let sockets = directory.path().join(SESSION_BUS_DIRECTORY);
    let configuration = directory.path().join(SESSION_BUS_CONFIGURATION);
    let services = appearance::publish(directory.path()).expect("publish the portal");
    write_session_bus_configuration(&sockets, &services, &configuration)
        .expect("write the session bus configuration");
    assert_eq!(
        fs::metadata(&sockets).unwrap().permissions().mode() & 0o777,
        0o700,
        "nothing outside this session may so much as list the sockets"
    );
    let written = fs::read_to_string(&configuration).expect("read back the configuration");
    let named = written
        .find(&format!("<servicedir>{}", services.display()))
        .unwrap_or_else(|| panic!("the configuration names no services of its own: {written}"));
    let included = written
        .find("<include>")
        .unwrap_or_else(|| panic!("the configuration includes nothing: {written}"));
    assert!(
        named < included,
        "a bus starts the first service file it finds for a name, so this \
         desktop's services must be named ahead of the machine's: {written}"
    );

    let started = std::process::Command::new("/usr/bin/dbus-run-session")
        .arg(format!("--config-file={}", configuration.display()))
        .args([
            "--",
            "/bin/sh",
            "-c",
            "printf %s \"$DBUS_SESSION_BUS_ADDRESS\"",
        ])
        .output()
        .expect("the system bus launcher used to probe the configuration is installed");
    assert!(
        started.status.success(),
        "the system bus launcher refused the desktop's configuration: {}",
        String::from_utf8_lossy(&started.stderr)
    );
    let address = String::from_utf8(started.stdout).expect("a bus address is text");
    assert!(
        address.contains(&format!("unix:path={}/", sockets.display())),
        "the launched program's bus listens outside the directory the desktop \
         watches: {address}"
    );
}

/// Verifies D-Bus activation by name picks SeedDesk's portal `.service` file over the host's
/// (`appearance` tests the portal's replies, whereas this test proves a launched app reaches it).
#[test]
fn a_program_asking_its_bus_for_the_portal_starts_this_desktops_own() {
    // SAFETY: getuid always succeeds and reads nothing.
    let uid = unsafe { libc::getuid() };
    let directory = tempfile::tempdir().expect("a directory to keep the bus in");
    let sockets = directory.path().join(SESSION_BUS_DIRECTORY);
    let configuration = directory.path().join(SESSION_BUS_CONFIGURATION);
    let services = appearance::publish(directory.path()).expect("publish the portal");
    write_session_bus_configuration(&sockets, &services, &configuration)
        .expect("write the session bus configuration");

    let started = directory.path().join("the-portal-ran");
    seeddesk_atomic_file::write(
        services.join("org.freedesktop.portal.Desktop.service"),
        format!(
            "[D-BUS Service]\nName=org.freedesktop.portal.Desktop\n\
             Exec=/bin/sh -c \"touch {}\"\n",
            started.display()
        ),
    )
    .expect("stand in for the portal");

    let mut daemon = std::process::Command::new("/usr/bin/dbus-daemon")
        .args([
            "--nofork",
            "--nopidfile",
            &format!("--config-file={}", configuration.display()),
        ])
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("SeedDesk requires dbus-daemon, and so does this test");
    let bus = (|| {
        let deadline = seeddesk_test_seal::hang_guard::deadline(std::time::Duration::from_secs(20));
        let socket = || {
            fs::read_dir(&sockets)
                .ok()
                .and_then(|listing| listing.flatten().next())
                .map(|socket| socket.path())
        };
        seeddesk_wait::Changes::of(&sockets)
            .ok()?
            .wait_until(
                &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                || socket().is_some(),
            )
            .ok()?;
        socket()
    })()
    // The daemon binds the path before it listens on it, so a socket that
    // exists is not yet a bus a program can reach.
    .filter(|socket| dbus::Connection::wait_until_listening(socket));
    let outcome = bus.map(|socket| {
        let mut program = dbus::Connection::open(&socket, uid).expect("join the bus");
        program
            .send(
                dbus::Message::call(
                    dbus::BUS_SERVICE,
                    dbus::BUS_PATH,
                    dbus::BUS_INTERFACE,
                    "StartServiceByName",
                )
                .with_body(vec![
                    dbus::Value::Str("org.freedesktop.portal.Desktop".to_owned()),
                    dbus::Value::Uint32(0),
                ]),
            )
            .expect("ask the bus for the portal");
        let deadline = seeddesk_test_seal::hang_guard::deadline(std::time::Duration::from_secs(20));
        let _ = program.flush();
        let _ = seeddesk_wait::Changes::of(started.parent().unwrap()).map(|appeared| {
            appeared.wait_until(
                &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                || started.exists(),
            )
        });
        let _ = program.receive();
        started.exists()
    });
    let _ = daemon.kill();
    let _ = daemon.wait();

    assert_eq!(
        outcome,
        Some(true),
        "a program asking its session bus for the desktop portal reached \
         something other than the portal this desktop wrote"
    );
}

/// Bypasses the tray host's D-Bus background thread (`HELD_TRAY`) to inject synthetic tray items
/// directly: `(title, Some(rgba))` or `None` when the app's icon could not be read.
fn publishing(state: DesktopState, icons: &[(&str, Option<[u8; 4]>)]) -> DesktopState {
    HELD_TRAY.with(|held| held.set(true));
    let state = migrate_state(state);
    let size = u32::try_from(TRAY_INLAY_SIZE).unwrap();
    TRAY.with(|tray| {
        *tray.borrow_mut() = Rc::new(
            icons
                .iter()
                .enumerate()
                .map(|(index, (title, colour))| PublishedIcon {
                    key: format!("bus\u{1}item-{index}"),
                    title: (*title).to_owned(),
                    tooltip: String::new(),
                    icon: colour.map(|colour| icon::Bitmap {
                        width: size,
                        height: size,
                        pixels: vec![colour; (size * size) as usize],
                    }),
                    menu: false,
                    entries: Vec::new(),
                })
                .collect(),
        );
    });
    set_tray_menu(None);
    state
}

fn published_menu_row(id: i32, label: &str, children: Vec<tray::MenuEntry>) -> tray::MenuEntry {
    tray::MenuEntry {
        id,
        label: label.to_owned(),
        enabled: true,
        separator: false,
        checked: None,
        submenu: !children.is_empty(),
        children,
    }
}

fn publishing_menu(state: DesktopState, entries: Vec<tray::MenuEntry>) -> DesktopState {
    let state = publishing(state, &[("Chatter", Some([200, 40, 40, 255]))]);
    TRAY.with(|tray| {
        let mut items = tray.borrow().as_ref().clone();
        items[0].entries = entries;
        *tray.borrow_mut() = Rc::new(items);
    });
    state
}

fn published_icon_box(state: &DesktopState) -> Rect {
    tray_item_boxes(state)
        .first()
        .expect("the program's icon has a box on the bar")
        .0
}

fn published_tray(state: &DesktopState) -> Rect {
    shell_outputs(state)
        .into_iter()
        .find(|output| output.tray_items > 0)
        .and_then(|output| bar_status(output).tray)
        .expect("a full width bar carries a tray with room for a published icon")
}

/// Returning no wake request cancels the broker's pending wake-up and stalls animated tray icons
/// after frame 2 until the next clock tick, so `wake_after_micros` must stay set while an icon
/// moves even on unchanged frames.
#[test]
fn a_tray_icon_that_is_still_moving_keeps_the_desktop_asking() {
    let mut state = publishing(desk_state(), &[("Chatter", Some([200, 40, 40, 255]))]);
    TRAY_CHANGED.with(|changed| changed.set(false));
    TRAY_MOVING.with(|moving| moving.set(true));
    refresh_scene(&mut state);
    assert_eq!(
        state.wake_after_micros,
        Some(TRAY_FRAME_MICROS),
        "a moving tray icon stopped buying the round trip that draws it"
    );

    TRAY_MOVING.with(|moving| moving.set(false));
    refresh_scene(&mut state);
    assert_eq!(
        state.wake_after_micros, None,
        "a tray that has settled goes on waking the desktop"
    );
}

#[test]
fn a_published_tray_icon_gets_a_box_beyond_the_ones_programs_draw_in() {
    let shell_item = tray_item_rect(
        BarEdge::Bottom,
        offered_tray_or_none(&publishing(desk_state(), &[])),
        0,
    );
    let state = publishing(
        offering(desk_state(), &[TRAY_ICON_ROLE]),
        &[("Chatter", Some([200, 40, 40, 255]))],
    );
    let tray = published_tray(&state);
    assert_eq!(
        tray_item_rect(BarEdge::Bottom, tray, 0),
        shell_item,
        "the shell's own tray item keeps its place beside the clock"
    );
    assert_eq!(
        tray_item_count(BarEdge::Bottom, tray),
        built_in_tray_items().len() + 2,
        "the strip widens for the drawn icon and the published one alike"
    );
    let drawn = state.inlays[0].placement.expect("the offer was placed");
    let published = tray_item_boxes(&state);
    assert_eq!(published.len(), 1);
    assert!(
        published[0].0.right() <= drawn.x,
        "a published icon stands beyond the ones programs draw for themselves: \
         {:?} against {drawn:?}",
        published[0].0
    );
    assert!(
        rectangle_fits(published[0].0, bar_rect(shell(desk_output()))),
        "a published icon stands inside the bar: {:?}",
        published[0].0
    );
}

#[test]
fn the_picture_a_program_published_is_drawn_in_its_own_box() {
    let colour = [200, 40, 40, 255];
    let mut state = publishing(desk_state(), &[("Chatter", Some(colour))]);
    refresh_scene(&mut state);
    let square = tray_inlay_rect(tray_item_boxes(&state)[0].0);
    let drawn = state
        .scene
        .iter()
        .filter(|element| element.rgba == colour)
        .collect::<Vec<_>>();
    assert!(
        !drawn.is_empty(),
        "the picture the program published is nowhere on the bar"
    );
    for element in drawn {
        assert!(
            element.rectangle.fits(square),
            "a published icon is drawn inside its own box: {:?} against {square:?}",
            element.rectangle
        );
    }
}

#[test]
fn the_secondary_button_opens_the_menu_a_program_published() {
    let state = publishing_menu(
        desk_state(),
        vec![
            published_menu_row(1, "Show", Vec::new()),
            published_menu_row(2, "Quit", Vec::new()),
        ],
    );
    let icon = published_icon_box(&state);
    let aim = pt(
        f64::from(icon.x + icon.width / 2),
        f64::from(icon.y + icon.height / 2),
    );
    assert!(open_tray_menu(&state).is_none(), "nothing is open yet");

    let (mut state, action) = press_button_at(state, aim.x, aim.y, CONTEXT_MENU_BUTTON);
    assert_eq!(action, DesktopAction::None);
    let (_, layout) = open_tray_menu(&state).expect("the program's menu stands open");
    assert_eq!(layout.panels.len(), 1);
    let rows = &layout.panels[0].rows;
    assert_eq!(
        rows.iter()
            .map(|row| row.label.as_str())
            .collect::<Vec<_>>(),
        vec!["Show", "Quit"]
    );
    assert!(
        rows.iter()
            .all(|row| rectangle_fits(row.rectangle, layout.panels[0].panel)),
        "every row stands inside the panel drawn for it"
    );
    assert!(
        layout.panels[0].panel.bottom() <= bar_rect(shell(desk_output())).y,
        "the menu stands above the bar its icon is on"
    );
    assert!(
        rectangle_fits(layout.panels[0].panel, desk_output()),
        "the menu stands on the screen: {:?}",
        layout.panels[0].panel
    );

    // Every row is drawn, and the desktop asks to be composed again while
    // the menu stands, because the program may still be filling it in.
    refresh_scene(&mut state);
    assert_eq!(state.wake_after_micros, Some(TRAY_FRAME_MICROS));
    assert!(
        state
            .scene
            .iter()
            .any(|element| element.rgba == menu_rgba()
                && element.rectangle.fits(layout.panels[0].panel)),
        "the menu panel is nowhere in the scene"
    );

    let (state, _) = press_button_at(state, aim.x, aim.y, CONTEXT_MENU_BUTTON);
    assert!(
        open_tray_menu(&state).is_none(),
        "a second press on the icon left its menu standing"
    );
    set_tray_menu(None);
}

#[test]
fn a_row_that_opens_a_list_opens_it_beside_the_panel_it_came_from() {
    let state = publishing_menu(
        desk_state(),
        vec![
            published_menu_row(1, "Show", Vec::new()),
            published_menu_row(2, "More", vec![published_menu_row(3, "Exit", Vec::new())]),
        ],
    );
    let icon = published_icon_box(&state);
    let (state, _) = press_button_at(
        state,
        f64::from(icon.x + icon.width / 2),
        f64::from(icon.y + icon.height / 2),
        CONTEXT_MENU_BUTTON,
    );
    let (_, layout) = open_tray_menu(&state).expect("the program's menu stands open");
    let opening = layout.panels[0]
        .rows
        .iter()
        .find(|row| row.label == "More")
        .expect("the row that opens a list of its own")
        .clone();
    assert!(opening.opens);

    let (state, _) = press_button_at(
        state,
        f64::from(opening.rectangle.x + 4),
        f64::from(opening.rectangle.y + opening.rectangle.height / 2),
        RESIZE_BUTTON,
    );
    let (_, layout) = open_tray_menu(&state).expect("the list it opens stands open");
    assert_eq!(layout.panels.len(), 2, "both lists stand");
    assert_eq!(
        layout.panels[1]
            .rows
            .iter()
            .map(|row| row.label.as_str())
            .collect::<Vec<_>>(),
        vec!["Exit"]
    );
    assert!(
        layout.panels[1].panel.right() <= layout.panels[0].panel.x
            || layout.panels[1].panel.x >= layout.panels[0].panel.right(),
        "a list stands beside the panel that opened it rather than over it"
    );
    assert!(
        rectangle_fits(layout.panels[1].panel, desk_output()),
        "the opened list stands on the screen: {:?}",
        layout.panels[1].panel
    );

    let (state, _) = press_at(state, 200.0, 200.0);
    assert!(
        open_tray_menu(&state).is_none(),
        "a press outside the menu left it standing"
    );
    set_tray_menu(None);
}

/// A program that publishes no menu keeps the press for itself, so the
/// secondary button on its icon opens nothing this shell drew.
#[test]
fn an_icon_without_a_published_menu_opens_no_panel() {
    let state = publishing(desk_state(), &[("Chatter", Some([200, 40, 40, 255]))]);
    let icon = published_icon_box(&state);
    let (state, _) = press_button_at(
        state,
        f64::from(icon.x + icon.width / 2),
        f64::from(icon.y + icon.height / 2),
        CONTEXT_MENU_BUTTON,
    );
    assert!(
        open_tray_menu(&state).is_none(),
        "the shell drew a menu for a program that published none"
    );
}

/// A program whose picture this desktop could not read is still a program
/// standing on the bar: it is drawn under its own initial, in a box that
/// can be pressed exactly like every other one.
#[test]
fn a_published_icon_without_a_picture_still_stands_on_the_bar() {
    let mut state = publishing(desk_state(), &[("Chatter", None)]);
    refresh_scene(&mut state);
    let square = tray_inlay_rect(tray_item_boxes(&state)[0].0);
    let marked = state
        .scene
        .iter()
        .filter(|element| element.rectangle.fits(square) && element.rgba[3] > 0)
        .count();
    assert!(
        marked > 4,
        "an unread picture leaves a mark of the program's own, not an empty box"
    );
}

/// What a status icon does when it is pressed is the program's to decide,
/// so the shell takes the press and opens nothing of its own — and above
/// all does not reach past the bar into whatever window is under it.
#[test]
fn a_press_on_a_published_icon_is_the_programs_and_opens_nothing_here() {
    let state = publishing(desk_state(), &[("Chatter", Some([200, 40, 40, 255]))]);
    let box_rectangle = tray_item_boxes(&state)[0].0;
    let focused = state.focused_window;
    let (state, action) = press_in(state, box_rectangle);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(state.focused_window, focused, "no window took the press");
    let generation = owned_generation_state(&state);
    assert!(
        generation.settings.is_none() && generation.calendar.is_none(),
        "a press on a program's icon opens none of the shell's own panels"
    );
}

/// A published icon is drawn above the shell's own art, exactly as a drawn
/// one is, so anything the shell lays over the whole desktop takes it away
/// too.
#[test]
fn a_curtained_desktop_shows_no_published_icon() {
    let mut state = desk_state();
    update_generation_state(&mut state, |generation| {
        generation.lock = Some(Lock::default())
    });
    let state = publishing(state, &[("Chatter", Some([200, 40, 40, 255]))]);
    assert!(tray_item_boxes(&state).is_empty());
    assert_eq!(
        tray_item_count(BarEdge::Bottom, offered_tray_or_none(&state)),
        built_in_tray_items().len(),
        "a curtained desktop's strip holds the shell's own items alone"
    );
}

#[test]
fn the_shells_display_button_still_opens_display_settings_beside_an_offered_icon() {
    let state = offering(desk_state(), &[TRAY_ICON_ROLE]);
    let rectangle = display_button_rect(&state);
    let (state, action) = press_button_at(
        state,
        f64::from(rectangle.x + rectangle.width / 2),
        f64::from(rectangle.y + rectangle.height / 2),
        PRIMARY_POINTER_BUTTON,
    );
    assert_eq!(action, DesktopAction::None);
    assert!(
        owned_generation_state(&state).settings.is_some(),
        "the display button must still open the display settings"
    );
}

/// Caps offered tray icons to available space beside shell controls and the window strip, leaving
/// overflow unplaced rather than widening the strip or displacing shell controls.
#[test]
fn a_bar_takes_the_offers_it_has_room_for_and_shows_the_rest_nowhere() {
    let shell_item = tray_item_rect(
        BarEdge::Bottom,
        offered_tray_or_none(&offering(desk_state(), &[])),
        0,
    );
    let crowd = vec![TRAY_ICON_ROLE; MAX_INLAYS];
    let state = offering(desk_state(), &crowd);
    let tray = offered_tray(&state);
    assert_eq!(
        tray_item_rect(BarEdge::Bottom, tray, 0),
        shell_item,
        "the shell's own tray item keeps its place however many icons are offered"
    );
    assert!(rectangle_fits(tray, bar_rect(shell(desk_output()))));
    assert!(
        tray.x >= menu_button_rect(shell(desk_output())).right(),
        "the strip never reaches into the Menu button: {tray:?}"
    );
    let placed = state
        .inlays
        .iter()
        .filter(|inlay| inlay.placement.is_some())
        .count();
    assert_eq!(
        placed,
        tray_item_count(BarEdge::Bottom, tray) - built_in_tray_items().len()
    );
    assert!(
        placed < MAX_INLAYS,
        "this desktop is meant to run out of room before it runs out of offers"
    );
    assert!(
        state.inlays[..placed]
            .iter()
            .all(|inlay| inlay.placement.is_some())
            && state.inlays[placed..]
                .iter()
                .all(|inlay| inlay.placement.is_none()),
        "the offers that fit are the oldest ones, in the order they arrived"
    );
}

#[test]
fn the_tray_keeps_one_place_through_every_clock_reading() {
    let mut places = Vec::new();
    for second in [0, 11, 59] {
        let mut state = desk_state();
        update_generation_state(&mut state, |generation| {
            generation.clock = Some(WallClockTime {
                second,
                ..evening_time()
            });
        });
        refresh_scene(&mut state);
        places.push(bar_status(shell(state.outputs[0])).tray);
    }
    assert!(
        places.windows(2).all(|pair| pair[0] == pair[1]),
        "the tray must not move as the clock ticks: {places:?}"
    );
    // A session that has not received its first tick reserves the box too.
    assert_eq!(bar_status(desk_shell()).tray, places[0]);
}

#[test]
fn a_bar_too_narrow_for_the_status_area_keeps_only_the_menu_button() {
    let narrow = rect(
        0,
        0,
        menu_button_width() + 2 * clock_margin() + clock_box_width() - 1,
        600,
    );
    assert!(fits_bar(narrow));
    let status = bar_status(shell(narrow));
    assert!(status.tray.is_none());
    assert!(status.status.is_none());
    assert!(status.clock.is_none());
}

#[test]
fn settings_and_published_tray_menus_remain_reachable_at_every_text_size() {
    use seeddesk_ui::appearance::{self, Snapshot, TextSize};
    let _restore = AppearanceGuard::capture().with_cleanup(|| set_tray_menu(None));
    let _clock = StableTargetClock::new();
    for size in TextSize::CHECKED {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        appearance::adopt(snapshot);
        let state = publishing_menu(
            desk_state(),
            vec![published_menu_row(1, "Show", Vec::new())],
        );
        let output = shell_outputs(&state)[0];
        let layout = settings_layout(output)
            .unwrap_or_else(|| panic!("Settings must fit a 1920x1080 output at {size:?}"));
        assert!(rectangle_fits(layout.panel, work_area(output)));
        for control in [layout.preview, layout.scale, layout.apply, layout.close] {
            assert!(rectangle_fits(control, layout.panel));
        }
        let tray = bar_status(output)
            .tray
            .unwrap_or_else(|| panic!("the tray must be published at {size:?}"));
        assert!(rectangle_fits(tray, bar_rect(output)));
        let mut settings = open_settings_panel(state.clone());
        refresh_scene(&mut settings);
        assert!(settings
            .scene
            .iter()
            .any(|element| { element.pointer_opaque && element.rectangle.fits(layout.panel) }));

        let icon = published_icon_box(&state);
        assert!(rectangle_fits(icon, tray));
        let at = centre_of(icon);
        let (mut state, action) = press_button_at(state, at.x, at.y, CONTEXT_MENU_BUTTON);
        assert_eq!(action, DesktopAction::None);
        let (_, menu) = open_tray_menu(&state)
            .unwrap_or_else(|| panic!("the published tray menu must open at {size:?}"));
        assert_eq!(menu.panels.len(), 1);
        assert_eq!(menu.panels[0].rows[0].label, "Show");
        assert!(rectangle_fits(menu.panels[0].panel, work_area(output)));
        refresh_scene(&mut state);
        assert!(state.scene.iter().any(|element| {
            element.rgba == menu_rgba() && element.rectangle.fits(menu.panels[0].panel)
        }));
        set_tray_menu(None);
    }
}

#[test]
fn shell_content_minimum_widths_follow_the_text_size() {
    use seeddesk_ui::appearance::{self, Snapshot, TextSize};
    let _restore = AppearanceGuard::capture();
    for size in TextSize::CHECKED {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        appearance::adopt(snapshot);
        let settings_output = Rect {
            width: appearance::metric(420) + clock_margin() * 2,
            ..desk_output()
        };
        assert!(
            settings_layout(shell(settings_output)).is_some(),
            "{size:?}"
        );
        assert!(
            settings_layout(shell(Rect {
                width: settings_output.width - 1,
                ..settings_output
            }))
            .is_none(),
            "{size:?}"
        );

        // Room for the fixed icon, scaled value and gaps, and the shortest
        // scaled track, with padding inside the panel and outside it.
        let volume_output = Rect {
            width: VOLUME_ICON_SIZE
                + volume_value_width()
                + volume_gap() * 2
                + appearance::metric(VOLUME_MIN_TRACK)
                + volume_padding() * 4,
            ..desk_output()
        };
        let volume = notice_layout(shell(volume_output), 50)
            .unwrap_or_else(|| panic!("a scaled volume track must fit at {size:?}"));
        assert!(rectangle_fits(volume.track, volume.panel));
        assert!(
            notice_layout(
                shell(Rect {
                    width: volume_output.width - 1,
                    ..volume_output
                }),
                50
            )
            .is_none(),
            "{size:?}"
        );
    }
}

#[test]
fn an_output_with_no_room_for_the_panel_offers_no_tray_item() {
    // Only hardware below the protocol's scaling floor is this small, and
    // such a display is always unscaled, so no scale can hide the tray.
    let cramped = rect(0, 0, 640, 300);
    assert!(fits_bar(cramped));
    assert!(settings_layout(shell(cramped)).is_none());
    assert!(bar_status(shell(cramped)).tray.is_none());
    assert!(settings_layout(desk_shell()).is_some());
}

#[test]
fn the_display_button_toggles_the_panel_and_closes_the_menu() {
    let state = open_settings_panel(open_desk_menu(desk_state()));
    assert_eq!(
        open_menu_output(&state),
        None,
        "opening the panel must close the menu"
    );
    let button = display_button_rect(&state);
    let (state, _) = press_in(state, button);
    assert!(
        settings_state(&state).is_none(),
        "pressing the display button again must close the panel"
    );
}

#[test]
fn the_open_panel_starts_from_the_running_configuration() {
    let state = open_settings_panel(desk_state());
    let settings = settings_state(&state).unwrap();
    assert_eq!(settings.output, 0);
    assert_eq!(settings.selected, 0);
    assert_eq!(settings.displays.len(), state.displays.len());
    assert_eq!(settings.displays[0].mode, state.displays[0].mode);
    assert_eq!(settings.displays[0].scale_percent, 100);
    assert!(settings.displays[0].primary);
    assert_eq!(settings.displays[0].rectangle(), state.outputs[0]);
}

#[test]
fn the_lock_after_setting_offers_ordinary_choices_and_persists_immediately() {
    assert_eq!(
        LOCK_AFTER_CHOICES_SECONDS,
        &[0, 60, 5 * 60, 10 * 60, 30 * 60]
    );
    let mut state = desk_state();
    update_persistent_state(&mut state, |persistent| {
        persistent.lock_after_seconds = LockAfterSeconds(10 * 60);
    });
    let state = open_settings_panel(migrate_state(state));
    let layout = settings_layout(desk_shell()).unwrap();
    let (decrement, _, _) = stepper_boxes(layout.lock_after);
    let (state, action) = press_in(state, decrement);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        owned_persistent_state(&state).lock_after_seconds,
        LockAfterSeconds(5 * 60)
    );
    assert_eq!(
        owned_generation_state(&state)
            .idle_lock
            .deadline_idle_micros,
        state.activity.idle_micros + 5 * 60 * MICROS_PER_SECOND
    );
    let restarted = restarted(&state);
    assert_eq!(
        owned_persistent_state(&restarted).lock_after_seconds,
        LockAfterSeconds(5 * 60),
        "the choice returns in a new broker/desktop session"
    );

    // A future numeric choice still steps toward the nearest ordinary
    // choices instead of making this older panel unusable.
    assert_eq!(stepped_lock_after(120, false), Some(60));
    assert_eq!(stepped_lock_after(120, true), Some(5 * 60));
}

#[test]
fn keep_awake_status_uses_trusted_identity_and_explains_manual_lock() {
    let mut state = desk_state();
    state.idle_inhibitors = vec![
        inhibitor(TERMINAL_APPLICATION_ID, 1),
        ApplicationIdleInhibitor {
            application_id: None,
            count: 1,
        },
    ];
    let (held, explanation) = idle_inhibitor_status(&state);
    assert!(held.contains("Terminal"), "{held}");
    assert!(held.contains("an application"), "{held}");
    assert!(!held.contains("reason"));
    assert!(explanation.contains("manual Lock"));
}

#[test]
fn the_panel_scene_passes_broker_migration_validation() {
    let before = desk_state();
    let state = open_settings_panel(before.clone());
    let panel = settings_layout(desk_shell()).unwrap().panel;
    assert!(
        state.scene.iter().any(|element| {
            element.rectangle == SceneRect::from_logical(panel)
                && element.rgba == panel_rgba()
                && element.pointer_opaque
        }),
        "the panel must claim its own pointer input"
    );
    validate_migration(&before, &state)
        .expect("the settings scene must pass broker migration validation");
}

#[test]
fn the_open_panel_outranks_window_borders() {
    let mut state = desk_state();
    let layout = settings_layout(desk_shell()).unwrap();
    // A window edge running straight through where the panel will stand.
    state.windows[1].rectangle = rect(layout.panel.x, layout.panel.y, 400, 300);
    state.pointer = pt(
        f64::from(layout.panel.x) + 1.0,
        f64::from(layout.panel.y) + 40.0,
    );
    assert!(
        resize_zone_at(&state).is_some(),
        "the border arms while nothing covers it"
    );
    let state = open_settings_panel(state);
    assert_eq!(
        resize_zone_at(&state),
        None,
        "the open panel must claim the border band it covers"
    );
}

#[test]
fn a_press_outside_the_panel_closes_it() {
    let state = open_settings_panel(desk_state());
    let (state, action) = press_at(state, 20.0, 20.0);
    assert_eq!(action, DesktopAction::None);
    assert!(settings_state(&state).is_none());
}

#[test]
fn locking_the_desktop_closes_the_panel() {
    let state = open_settings_panel(desk_state());
    let state = open_desk_menu(state);
    let position = desk_menu_footer_center("Lock");
    let (state, _) = press_at(state, position.x, position.y);
    assert!(owned_generation_state(&state).locked());
    assert!(settings_state(&state).is_none());
}

#[test]
fn stepping_the_refresh_rate_walks_the_advertised_modes() {
    let state = open_settings_panel(desk_state());
    let layout = settings_layout(desk_shell()).unwrap();
    let (decrement, _, increment) = stepper_boxes(layout.refresh);
    assert_eq!(pending(&state)[0].mode.refresh_mhz, 60_000);
    let (state, _) = press_in(state, increment);
    assert_eq!(
        pending(&state)[0].mode.refresh_mhz,
        144_000,
        "stepping forward must reach the next advertised rate"
    );
    let (state, _) = press_in(state, increment);
    assert_eq!(
        pending(&state)[0].mode.refresh_mhz,
        144_000,
        "the highest rate is the end of the ladder"
    );
    let (state, _) = press_in(state, decrement);
    assert_eq!(pending(&state)[0].mode.refresh_mhz, 60_000);
    let (state, _) = press_in(state, decrement);
    assert_eq!(pending(&state)[0].mode.refresh_mhz, 60_000);
}

#[test]
fn a_refresh_step_never_changes_the_resolution() {
    let state = open_settings_panel(desk_state());
    let layout = settings_layout(desk_shell()).unwrap();
    let (_, _, increment) = stepper_boxes(layout.refresh);
    let (state, _) = press_in(state, increment);
    assert_eq!(pending(&state)[0].mode.width, 1920);
    assert_eq!(pending(&state)[0].mode.height, 1080);
}

#[test]
fn stepping_the_render_scale_resizes_the_logical_display() {
    let state = open_settings_panel(desk_state());
    let layout = settings_layout(desk_shell()).unwrap();
    let (decrement, _, increment) = stepper_boxes(layout.scale);
    assert_eq!(pending(&state)[0].scale_percent, 100);
    let (state, _) = press_in(state, decrement);
    assert_eq!(
        pending(&state)[0].scale_percent,
        100,
        "1 is the smallest scale and the default"
    );
    let (state, _) = press_in(state, increment);
    assert_eq!(
        pending(&state)[0].scale_percent,
        101,
        "an arrow moves by the finest scale there is, not by a preset step"
    );
    assert_eq!(
        pending(&state)[0].size(),
        (1901, 1069),
        "a larger scale draws a smaller logical desktop, so everything grows"
    );
}

fn drag_scale(state: DesktopState, pixels: f64) -> DesktopState {
    let (_, value, _) = stepper_boxes(settings_layout(desk_shell()).unwrap().scale);
    let x = f64::from(value.x + value.width / 2);
    let y = f64::from(value.y + value.height / 2);
    let (state, _) = pointer_down_at(state, x, y);
    assert!(
        settings_state(&state).unwrap().scale_drag.is_some(),
        "pressing the value box must take hold of the scale"
    );
    drag_event(state, pointer_motion(x + pixels, y))
}

#[test]
fn dragging_the_scale_value_walks_it_one_percent_per_pixel() {
    let state = drag_scale(open_settings_panel(desk_state()), 70.0);
    assert_eq!(
        pending(&state)[0].scale_percent,
        170,
        "the drag must reach a scale no ladder of quarters contains"
    );
    assert_eq!(scale_label(pending(&state)[0].scale_percent), "1.70");
    // Every scale on the way there is one the panel may hand the broker.
    for pixels in 0..=125 {
        let state = drag_scale(open_settings_panel(desk_state()), f64::from(pixels));
        let settings = settings_state(&state).unwrap();
        assert_eq!(settings.displays[0].scale_percent, 100 + pixels as u32);
        assert!(
            applicable_configuration(&state, &settings).is_some(),
            "scale {} must be one the broker accepts",
            settings.displays[0].scale_percent
        );
    }
}

#[test]
fn a_scale_drag_derives_the_scale_from_where_it_started() {
    let state = drag_scale(open_settings_panel(desk_state()), 40.0);
    assert_eq!(pending(&state)[0].scale_percent, 140);
    let pointer = state.pointer;
    // Coming back to the press lands on the scale the press began with,
    // and running far past either end just rests against it.
    for (offset, expected) in [(0.0, 100), (-500.0, 100), (500.0, 225)] {
        let state = drag_event(
            state.clone(),
            pointer_motion(pointer.x - 40.0 + offset, pointer.y),
        );
        assert_eq!(pending(&state)[0].scale_percent, expected);
    }
    let state = drag_event(state, pointer_up_event(272, pointer));
    assert!(settings_state(&state).unwrap().scale_drag.is_none());
    let state = drag_event(state, pointer_motion(pointer.x + 300.0, pointer.y));
    assert_eq!(pending(&state)[0].scale_percent, 140);
}

#[test]
fn the_scale_range_stops_where_the_desktop_would_stop_working() {
    assert_eq!(
        max_scale_percent(mode(1080, 1920, 60_000)),
        225,
        "portrait retains the landscape scale range"
    );
    assert_eq!(
        max_scale_percent(mode(1920, 1080, 60_000)),
        225,
        "1080p stops at the last scale leaving a 640x480 desktop"
    );
    assert_eq!(max_scale_percent(mode(3840, 2160, 60_000)), 400);
    assert_eq!(
        max_scale_percent(mode(480, 320, 60_000)),
        100,
        "hardware below the floor keeps the one scale that describes it"
    );
    // Every whole percent up to that end is a scale the panel may offer,
    // with no preset ladder skipping over the ones in between.
    for mode in [
        mode(1920, 1080, 60_000),
        mode(3840, 2160, 60_000),
        mode(480, 320, 60_000),
    ] {
        for scale in MIN_DISPLAY_SCALE_PERCENT..=max_scale_percent(mode) {
            assert!(
                display_logical_size(mode, scale).is_some(),
                "{mode:?} must carry scale {scale}"
            );
        }
    }
}

#[test]
fn the_scale_arrows_walk_every_percent_and_stop_at_both_ends() {
    let full_hd = mode(1920, 1080, 60_000);
    assert_eq!(stepped_scale(full_hd, 100, true), Some(101));
    assert_eq!(stepped_scale(full_hd, 169, true), Some(170));
    assert_eq!(stepped_scale(full_hd, 170, false), Some(169));
    assert_eq!(stepped_scale(full_hd, 100, false), None);
    assert_eq!(stepped_scale(full_hd, 225, true), None);
    assert_eq!(stepped_scale(mode(480, 320, 60_000), 100, true), None);
}

#[test]
fn marking_a_display_primary_clears_every_other() {
    let mut state = desk_state();
    state.outputs = vec![rect(0, 0, 1920, 1080), rect(1920, 0, 1280, 1024)];
    rehome_displays(&mut state);
    let state = open_settings_panel(migrate_state(state));
    let layout = settings_layout(desk_shell()).unwrap();
    assert!(pending(&state)[0].primary);
    let rectangles = pending_rectangles(&pending(&state));
    let map = preview_map(layout.preview, &rectangles).unwrap();
    let second = map.tile(rectangles[1]);
    let (state, _) = press_in(state, second);
    assert_eq!(settings_state(&state).unwrap().selected, 1);
    let (state, _) = press_in(state, layout.display_primary);
    let displays = pending(&state);
    assert!(!displays[0].primary);
    assert!(displays[1].primary);
    assert_eq!(displays.iter().filter(|display| display.primary).count(), 1);
}

/// The state a fresh session hands a generation: everything the broker
/// rediscovers at startup, plus only what its durable store kept.
fn restarted(state: &DesktopState) -> DesktopState {
    let mut restarted = desk_state();
    restarted.outputs.clone_from(&state.outputs);
    rehome_displays(&mut restarted);
    restarted
        .persistent_state
        .clone_from(&state.persistent_state);
    migrate_state(restarted)
}

#[test]
fn a_confirmed_bar_choice_comes_back_after_a_restart() {
    let hidden = second_bar_hidden();
    let name = hidden.displays[1].name.clone();
    let restarted = restarted(&hidden);
    assert_eq!(
        owned_persistent_state(&restarted).hidden_bars,
        BTreeSet::from([name]),
        "Keep saves the settings; the broker hands the choice back next time"
    );
    assert!(shell_outputs(&restarted)[0].bar);
    assert!(
        !shell_outputs(&restarted)[1].bar,
        "the display whose bar was hidden must come up without one"
    );
}

#[test]
fn nothing_that_only_describes_this_session_is_kept_past_it() {
    let state = select_display(open_settings_panel(two_desk_state()), 1);
    let layout = settings_layout(desk_shell()).unwrap();
    let (state, _) = press_in(state, layout.display_bar);
    let (mut state, _) = press_in(state, stepper_boxes(layout.scale).2);
    update_generation_state(&mut state, |generation| {
        generation.menu_output = Some(0);
        generation.lock = Some(Lock::default());
    });
    assert_eq!(
        state.persistent_state,
        two_desk_state().persistent_state,
        "only Keep writes the durable display state; nothing transient reaches it"
    );
    let restarted = restarted(&state);
    assert!(settings_state(&restarted).is_none());
    assert!(open_menu_output(&restarted).is_none());
    assert!(
        !owned_generation_state(&restarted).locked(),
        "a session ends unlocked; the curtain is not a setting"
    );
    assert!(shell_outputs(&restarted).iter().all(|output| output.bar));
}

#[test]
fn hiding_a_bar_takes_it_off_that_display_alone() {
    let state = second_bar_hidden();
    let outputs = shell_outputs(&state);
    assert!(outputs[0].bar, "the other display keeps its bar");
    assert!(!outputs[1].bar);
    assert_eq!(
        owned_persistent_state(&state).hidden_bars,
        BTreeSet::from([state.displays[1].name.clone()]),
        "the choice is stored against the display's own stable name"
    );
    assert!(
        state.scene.iter().any(|element| {
            element.rectangle == SceneRect::from_logical(bar_rect(shell(state.outputs[0])))
                && element.rgba == bar_rgba()
        }),
        "the display that kept its bar must still draw one"
    );
    assert!(
        !state.scene.iter().any(|element| {
            element.rectangle == SceneRect::from_logical(bar_rect(shell(state.outputs[1])))
                && element.rgba == bar_rgba()
        }),
        "the display the bar was hidden on must draw none"
    );
    assert_eq!(
        work_area(outputs[1]),
        state.outputs[1],
        "a hidden bar gives its whole output back to the windows"
    );
}

#[test]
fn a_hidden_bar_takes_the_menu_button_and_the_tray_with_it() {
    let state = second_bar_hidden();
    let hidden = shell_outputs(&state)[1];
    assert!(bar_status(hidden).tray.is_none());
    assert!(bar_status(hidden).clock.is_none());
    assert!(settings_layout(hidden).is_none());
    let (pressed, action) = press_in(state.clone(), menu_button_rect(shell(state.outputs[1])));
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        owned_generation_state(&pressed).menu_output,
        None,
        "a bar that is not drawn has no Menu button to press"
    );
    // The strip is ordinary desktop again, so a window border in it arms.
    let mut state = state;
    state.windows[0].rectangle = rect(2000, 1080 - 200, 400, 200);
    state.pointer = pt(
        2000.0,
        f64::from(bar_rect(shell(state.outputs[1])).y) + 10.0,
    );
    assert!(
        resize_zone_at(&state).is_some(),
        "the hidden bar must stop claiming its strip"
    );
}

#[test]
fn the_primary_display_never_gives_up_its_bar() {
    let state = open_settings_panel(two_desk_state());
    let layout = settings_layout(desk_shell()).unwrap();
    assert!(pending(&state)[0].primary);
    let (state, action) = press_in(state, layout.display_bar);
    assert_eq!(action, DesktopAction::None);
    assert!(
        pending(&state)[0].bar,
        "the primary display's bar row must not answer"
    );
}

/// Reports that display `index` can switch adaptive sync without a modeset.
fn with_adaptive_sync(mut state: DesktopState, index: usize) -> DesktopState {
    use seeddesk_core::desktop_protocol::{
        DisplayHardwareCapabilities, DisplayHardwareFact, DisplayMonitorIdentity,
        DisplayVrrSupport, PhysicalDisplayInfo,
    };
    state.displays[index].physical = Some(PhysicalDisplayInfo {
        incarnation: 3,
        capability_revision: 1,
        monitor: DisplayMonitorIdentity::Edid {
            fingerprint: "b".repeat(64),
            manufacturer: "DEL".into(),
            product_code: 2,
            serial_number: None,
        },
        capabilities: DisplayHardwareCapabilities {
            gamma_lut_size: DisplayHardwareFact::Absent,
            degamma_lut_size: DisplayHardwareFact::Absent,
            ctm: DisplayHardwareFact::Absent,
            hdr_output_metadata: DisplayHardwareFact::Absent,
            colorspace: DisplayHardwareFact::Absent,
            max_bpc: DisplayHardwareFact::Absent,
            vrr_capable: DisplayHardwareFact::Known { value: true },
            vrr: DisplayHardwareFact::Known {
                value: DisplayVrrSupport::Advertised,
            },
        },
    });
    state
}

#[test]
fn variable_refresh_is_offered_only_where_the_display_can_switch_it() {
    let layout = settings_layout(desk_shell()).unwrap();
    let state = open_settings_panel(two_desk_state());
    let (state, action) = press_in(state, layout.adaptive_sync);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        pending(&state)[0].adaptive_sync,
        DisplayAdaptiveSync::Off,
        "a display that does not advertise it offers no choice"
    );

    let state = open_settings_panel(with_adaptive_sync(two_desk_state(), 0));
    let (state, action) = press_in(state, layout.adaptive_sync);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        pending(&state)[0].adaptive_sync,
        DisplayAdaptiveSync::Fullscreen
    );
    assert_eq!(pending(&state)[1].adaptive_sync, DisplayAdaptiveSync::Off);
    assert!(
        pending(&state)[0].bar,
        "the neighbouring bar box is untouched"
    );
    let (_, action) = press_in(state, layout.apply);
    let displays = expect_configure_displays(&action).displays;
    assert_eq!(displays[0].adaptive_sync, DisplayAdaptiveSync::Fullscreen);
    assert_eq!(displays[1].adaptive_sync, DisplayAdaptiveSync::Off);
}

#[test]
fn a_display_that_refused_variable_refresh_says_so() {
    let mut state = with_adaptive_sync(two_desk_state(), 0);
    state.displays[0].adaptive_sync = DisplayAdaptiveSync::Fullscreen;
    state.displays[0].adaptive_sync_state = DisplayAdaptiveSyncState::Refused;
    let state = open_settings_panel(state);
    let settings = settings_state(&state).unwrap();
    assert_eq!(
        settings.displays[0].adaptive_sync,
        DisplayAdaptiveSync::Fullscreen,
        "the panel opens on the accepted choice"
    );
    assert_eq!(
        display_settings_status(&state, &settings),
        Some("This display refused variable refresh.")
    );
}

#[test]
fn a_display_that_becomes_primary_takes_its_bar_back() {
    let state = select_display(open_settings_panel(two_desk_state()), 1);
    let layout = settings_layout(desk_shell()).unwrap();
    let (state, _) = press_in(state, layout.display_bar);
    assert!(!pending(&state)[1].bar);
    let (state, _) = press_in(state, layout.display_primary);
    let displays = pending(&state);
    assert!(displays[1].primary);
    assert!(
        displays[1].bar,
        "the display taking the primary mark shows its bar again"
    );
    let (state, _) = press_in(state, layout.apply);
    assert!(
        owned_persistent_state(&state).hidden_bars.is_empty(),
        "no applied choice may name the primary display"
    );
}

#[test]
fn a_stored_hiding_never_reaches_the_primary_display() {
    let mut state = two_desk_state();
    let every_display = state
        .displays
        .iter()
        .map(|display| display.name.clone())
        .collect::<BTreeSet<_>>();
    update_persistent_state(&mut state, |persistent| {
        persistent.hidden_bars = every_display;
    });
    let state = migrate_state(state);
    let outputs = shell_outputs(&state);
    assert!(
        outputs[0].bar,
        "a state that hides every bar still leaves the primary display one"
    );
    assert!(!outputs[1].bar);
    assert!(
        state.scene.iter().any(|element| element.rgba == bar_rgba()),
        "some output always draws the bar the menu and the tray live on"
    );
}

#[test]
fn applying_keeps_the_choice_made_for_a_monitor_that_is_away() {
    let state = second_bar_hidden();
    let unplugged = state.displays[1].name.clone();
    let mut alone = state;
    alone.outputs.truncate(1);
    rehome_displays(&mut alone);
    let alone = open_settings_panel(migrate_state(alone));
    let layout = settings_layout(desk_shell()).unwrap();
    let (alone, _) = press_in(alone, layout.apply);
    assert!(
        owned_persistent_state(&alone)
            .hidden_bars
            .contains(&unplugged),
        "applying without a monitor present must not revoke its bar choice"
    );
}

#[test]
fn the_panel_reopens_on_the_bars_that_are_really_up() {
    let state = open_settings_panel(second_bar_hidden());
    let displays = pending(&state);
    assert!(displays[0].bar);
    assert!(!displays[1].bar, "the panel shows the hiding it applied");
}

#[test]
fn close_discards_a_pending_bar_change() {
    let state = select_display(open_settings_panel(two_desk_state()), 1);
    let layout = settings_layout(desk_shell()).unwrap();
    let (state, _) = press_in(state, layout.display_bar);
    let (state, action) = press_in(state, layout.close);
    assert_eq!(action, DesktopAction::None);
    assert!(owned_persistent_state(&state).hidden_bars.is_empty());
    assert!(
        shell_outputs(&state)[1].bar,
        "an unapplied hiding never takes a bar down"
    );
}

#[test]
fn a_returning_bar_draws_over_the_window_it_covers() {
    let mut state = second_bar_hidden();
    state.windows[0].rectangle = state.outputs[1];
    let state = migrate_state(state);
    assert_eq!(
        state.windows[0].rectangle, state.outputs[1],
        "a hidden bar lets a window own its whole output"
    );
    let mut shown = state;
    update_persistent_state(&mut shown, |persistent| persistent.hidden_bars.clear());
    let shown = migrate_state(shown);
    assert_eq!(
        shown.windows[0].rectangle, shown.outputs[1],
        "a bar stands over the windows on its display rather than resizing them"
    );
    assert!(
        window_is_reachable(shown.windows[0].rectangle, &work_areas(&shown)),
        "what the strip leaves showing is still enough to take hold of"
    );
}

#[test]
fn a_panel_cannot_stand_on_an_output_whose_bar_is_hidden() {
    let mut state = open_settings_panel(two_desk_state());
    let hidden = state.displays[1].name.clone();
    update_generation_state(&mut state, |generation| {
        if let Some(settings) = generation.settings.as_mut() {
            settings.output = 1;
        }
    });
    update_persistent_state(&mut state, |persistent| {
        persistent.hidden_bars.insert(hidden);
    });
    let state = migrate_state(state);
    assert!(
        settings_state(&state).is_none(),
        "the panel hangs from a bar, so it goes when that bar does"
    );
}

#[test]
fn apply_hands_the_broker_the_whole_configuration_and_closes_the_panel() {
    let state = open_settings_panel(desk_state());
    let layout = settings_layout(desk_shell()).unwrap();
    let (_, _, increment) = stepper_boxes(layout.scale);
    let (state, _) = press_in(state, increment);
    let inventory = state.displays.clone();
    let (state, action) = press_in(state, layout.apply);
    let displays = expect_configure_displays(&action).displays;
    assert_eq!(displays.len(), inventory.len());
    assert_eq!(displays[0].name, inventory[0].name);
    assert_eq!(displays[0].scale_percent, 101);
    assert!(displays[0].primary);
    validate_display_configuration(&inventory, displays)
        .expect("the panel may only offer a configuration the broker accepts");
    assert!(
        settings_state(&state).is_none(),
        "applying closes the panel; the new inventory rebuilds it"
    );
}

#[test]
fn close_discards_every_pending_edit() {
    let state = open_settings_panel(desk_state());
    let layout = settings_layout(desk_shell()).unwrap();
    let (_, _, increment) = stepper_boxes(layout.scale);
    let (state, _) = press_in(state, increment);
    let (state, action) = press_in(state, layout.close);
    assert_eq!(action, DesktopAction::None);
    assert!(settings_state(&state).is_none());
    assert_eq!(
        state.displays[0].scale_percent, 100,
        "an unapplied edit never touches the running configuration"
    );
}

#[test]
fn the_panel_never_offers_a_configuration_the_broker_would_refuse() {
    let mut state = desk_state();
    state.outputs.push(rect(1920, 0, 1920, 1080));
    rehome_displays(&mut state);
    let state = open_settings_panel(migrate_state(state));
    let mut settings = settings_state(&state).unwrap();
    // Force an overlap past the panel's own editing rules. The pending
    // configuration still covers the inventory, so migration keeps the
    // panel open and only Apply itself may refuse it.
    settings.displays[1].x = settings.displays[0].x;
    assert!(
        applicable_configuration(&state, &settings).is_none(),
        "a torn layout is never handed to the broker"
    );
    let mut state = state;
    update_generation_state(&mut state, |generation| {
        generation.settings = Some(settings);
    });
    let layout = settings_layout(desk_shell()).unwrap();
    let (state, action) = press_in(state, layout.apply);
    assert_eq!(action, DesktopAction::None);
    assert!(
        settings_state(&state).is_some(),
        "a refused Apply leaves the panel open for repair"
    );
}

/// Two side-by-side displays with the second one selected and grabbed at
/// its own origin, ready to be dragged across the preview.
fn dragging_settings() -> (DesktopState, SettingsLayout, PreviewMap) {
    let mut state = desk_state();
    state.outputs = vec![rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)];
    rehome_displays(&mut state);
    let state = open_settings_panel(migrate_state(state));
    let layout = settings_layout(desk_shell()).unwrap();
    let rectangles = pending_rectangles(&pending(&state));
    let map = preview_map(layout.preview, &rectangles).unwrap();
    let tile = map.tile(rectangles[1]);
    let (state, _) = pointer_down_at(state, f64::from(tile.x) + 1.0, f64::from(tile.y) + 1.0);
    assert_eq!(settings_state(&state).unwrap().selected, 1);
    assert!(settings_state(&state).unwrap().drag.is_some());
    (state, layout, map)
}

#[test]
fn dragging_a_display_across_the_preview_moves_it_in_the_layout() {
    let (state, _, map) = dragging_settings();
    let before = pending(&state)[1];
    // Aim well below the first display: the only attachment that reaches
    // is the one under it.
    let target = map.tile(rect(0, 1080, 1920, 1080));
    let state = motion_to(state, f64::from(target.x) + 1.0, f64::from(target.y) + 1.0);
    let after = pending(&state)[1];
    assert_ne!(after.rectangle(), before.rectangle());
    assert_eq!(
        after.rectangle(),
        rect(0, 1080, 1920, 1080),
        "the dragged display snapped flush under the first one"
    );
}

#[test]
fn a_drag_can_only_ever_build_a_layout_the_broker_accepts() {
    let (state, _, map) = dragging_settings();
    let mut state = state;
    // Sweep the pointer right across and beyond the preview, including
    // positions that would overlap or strand a display.
    for step in -40..80 {
        let x = f64::from(map.origin_x + step * 7);
        for offset in [-60.0, 0.0, 45.0] {
            state = motion_to(state, x, f64::from(map.origin_y) + offset);
            let rectangles = pending_rectangles(&pending(&state));
            validate_display_layout(&rectangles).unwrap_or_else(|error| {
                panic!("a drag produced a layout the broker refuses: {error:#} {rectangles:?}")
            });
            assert!(
                applicable_configuration(&state, &settings_state(&state).unwrap()).is_some(),
                "every dragged layout must stay applicable: {rectangles:?}"
            );
        }
    }
}

#[test]
fn releasing_the_grab_button_ends_the_tile_drag() {
    let (state, _, _) = dragging_settings();
    let response = handle_request(
        BrokerRequest::Event {
            state,
            event: pointer_up_event(272, Point { x: 500.0, y: 500.0 }),
        },
        &DesktopPolicy::default(),
    );
    let state = updated_state(response);
    assert!(settings_state(&state).unwrap().drag.is_none());
    assert!(
        settings_state(&state).is_some(),
        "releasing a tile does not close the panel"
    );
}

#[test]
fn a_restore_drops_a_recorded_tile_drag() {
    let (state, _, _) = dragging_settings();
    let state = restore_state(state);
    assert!(
        settings_state(&state).unwrap().drag.is_none(),
        "a reload cannot know whether the grabbing button is still down"
    );
}

#[test]
fn a_lone_display_is_selected_but_never_dragged() {
    let state = open_settings_panel(desk_state());
    let layout = settings_layout(desk_shell()).unwrap();
    let rectangles = pending_rectangles(&pending(&state));
    let map = preview_map(layout.preview, &rectangles).unwrap();
    let (state, _) = press_in(state, map.tile(rectangles[0]));
    let settings = settings_state(&state).unwrap();
    assert_eq!(settings.selected, 0);
    assert!(settings.drag.is_none(), "a lone display has nowhere to go");
}

#[test]
fn a_scale_change_that_tears_the_layout_repacks_it() {
    let mut state = desk_state();
    state.outputs = vec![rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)];
    rehome_displays(&mut state);
    let state = open_settings_panel(migrate_state(state));
    // Shrinking the left display in place would leave a gap at its right
    // edge, so the pending layout falls back to a plain row.
    let layout = settings_layout(desk_shell()).unwrap();
    let (_, _, increment) = stepper_boxes(layout.scale);
    let (state, _) = press_in(state, increment);
    let displays = pending(&state);
    assert_eq!(displays[0].scale_percent, 101);
    assert_eq!(displays[0].size(), (1901, 1069));
    let rectangles = pending_rectangles(&displays);
    validate_display_layout(&rectangles)
        .expect("a resized display must leave a layout the broker accepts");
    assert_eq!(rectangles[0].x, 0);
    assert_eq!(rectangles[1].x, 1901, "the row closed the gap");
}

#[test]
fn migration_closes_a_panel_whose_displays_changed() {
    let state = open_settings_panel(desk_state());
    let mut changed = state.clone();
    changed.outputs.push(rect(1920, 0, 1280, 1024));
    rehome_displays(&mut changed);
    let migrated = migrate_state(changed);
    assert!(
        settings_state(&migrated).is_none(),
        "the panel is rebuilt from the new inventory, never repaired"
    );
    // The panel also cannot outlive the output that showed it.
    let mut gone = state;
    gone.outputs.clear();
    gone.displays.clear();
    assert!(settings_state(&migrate_state(gone)).is_none());
}

/// Sheds element-budget rungs one at a time: bar readings first (costless to reach elsewhere), then
/// listed app icons (costliest primitive)—preventing the old regression where exceeding budget
/// slightly stripped all icons along with the clock.
#[test]
fn a_display_over_its_budget_sheds_its_bar_readings_before_the_menus_pictures() {
    let mut state = crowded_desktop(1);
    update_generation_state(&mut state, |generation| {
        generation.menu_output = Some(0);
    });
    let output = state.outputs[0];
    let status = bar_status(shell(output));
    let readings = [
        status.clock.expect("a full width bar reserves a clock box"),
        status
            .frame_rate
            .expect("a full width bar reserves a frame-rate box"),
    ];
    let layout = menu_layout(shell(output)).expect("the open menu lays its rows out");
    assert!(
        !layout.rows.is_empty(),
        "the menu always lists this generation's own programs"
    );
    let squares = layout
        .rows
        .iter()
        .map(|row| menu_row_icon_square(row.rectangle))
        .collect::<Vec<_>>();
    let drawn_in = |detail: SceneDetail, box_rectangle: Rect| {
        let composed = compose_scene(&state, None, detail);
        composed
            .elements
            .iter()
            .any(|element| element.rectangle.fits(box_rectangle))
            || composed
                .rasters
                .iter()
                .any(|element| element.rectangle.fits(box_rectangle))
    };
    for reading in readings {
        assert!(
            drawn_in(SceneDetail::FULL, reading),
            "a bar at full detail draws the reading in {reading:?}"
        );
        assert!(
            !drawn_in(SceneDetail::READINGS, reading),
            "the first rung gives up the reading in {reading:?}"
        );
    }
    for square in &squares {
        assert!(
            drawn_in(SceneDetail::READINGS, *square),
            "the rung that gives up the readings still draws the picture in {square:?}"
        );
        assert!(
            !drawn_in(SceneDetail::CONTROLS, *square),
            "the rung below it is where the picture in {square:?} goes"
        );
    }
    // And what the rows are worked with survives both: the name beside the
    // picture, the Menu button's own label, and the tray.
    let names = Rect {
        x: squares[0].right(),
        width: layout.list.right() - squares[0].right(),
        ..layout.list
    };
    assert!(
        drawn_in(SceneDetail::CONTROLS, names),
        "the rows keep the names that say which program each one is"
    );
    assert!(
        status.tray.is_some_and(|tray| {
            let composed = compose_scene(&state, None, SceneDetail::CONTROLS);
            // The bar's own marks are complete images, because the bar redraws
            // every second and a mark is worth exactly one primitive there;
            // the runs are what a surface that may hold no image falls back to.
            composed
                .rasters
                .iter()
                .any(|raster| raster.rectangle.fits(tray))
                || composed
                    .elements
                    .iter()
                    .any(|element| element.rectangle.fits(tray) && element.rgba == tray_icon_rgba())
        }),
        "the bar keeps the tray it is the only way in through"
    );
}

#[test]
fn every_settings_label_is_covered_by_the_body_font() {
    let mut state = desk_state();
    state.displays[0].modes.push(mode(1920, 1080, 59_940));
    let state = open_settings_panel(state);
    let settings = settings_state(&state).unwrap();
    let mut labels = vec![
        "Displays".to_owned(),
        "Primary".to_owned(),
        "Menu bar".to_owned(),
        "Refresh".to_owned(),
        "Scale".to_owned(),
        "Apply".to_owned(),
        "Close".to_owned(),
        (settings.displays.len()).to_string(),
    ];
    for display in &state.displays {
        for mode in &display.modes {
            labels.push(refresh_label(*mode));
            labels.push(resolution_label(*mode));
        }
        for scale in MIN_DISPLAY_SCALE_PERCENT..=max_scale_percent(display.mode) {
            labels.push(scale_label(scale));
        }
    }
    for label in labels {
        assert!(
            label
                .chars()
                .all(|character| shell_font().lookup_glyph_index(character) != 0),
            "label {label:?} needs real glyphs in the required face"
        );
    }
}

#[test]
fn display_settings_fit_the_scaling_floor_and_portrait_floor() {
    for (width, height) in [(640, 480), (480, 640), (800, 600), (1080, 1920)] {
        let output = rect(0, 0, width, height);
        let layout = settings_layout(shell(output)).expect("Settings must remain reachable");
        assert!(rectangle_fits(layout.panel, output));
        assert!(rectangle_fits(layout.close, layout.panel));
        assert!(rectangle_fits(layout.apply, layout.panel));
        for row in [
            layout.selected,
            layout.arrangement,
            layout.primary,
            layout.enabled,
            layout.display_primary,
            layout.display_status,
            layout.menu_bar,
            layout.display_bar,
            layout.adaptive_sync,
            layout.resolution,
            layout.orientation,
            layout.refresh,
            layout.scale,
            layout.lock_after,
            layout.inhibit_status,
        ] {
            assert!(rectangle_fits(row, layout.panel));
        }
        let (panel, keep, revert) = display_confirmation_layout(output);
        assert!(rectangle_fits(panel, output));
        assert!(rectangle_fits(keep, panel));
        assert!(rectangle_fits(revert, panel));
    }
}

#[test]
fn apply_cannot_leave_the_primary_without_room_to_reopen_settings() {
    let mut state = two_desk_state();
    let small = mode(320, 200, 60_000);
    state.displays[0].modes.push(small);
    state.displays[1].modes.push(small);
    let mut settings = open_settings(&state, 0).unwrap();
    settings.displays[1].mode = small;
    settings.displays[1].scale_percent = 100;
    settings.displays[1].mirrored = true;
    settle_pending(&mut settings.displays);
    assert!(
        applicable_configuration(&state, &settings).is_some(),
        "small projectors can share a usable primary"
    );
    settings.displays[0].mode = small;
    settings.displays[0].scale_percent = 100;
    settle_pending(&mut settings.displays);
    assert!(applicable_configuration(&state, &settings).is_none());
}

#[test]
fn resolution_choices_keep_refresh_when_supported_and_otherwise_choose_nearest() {
    let mut state = desk_state();
    let display = &mut state.displays[0];
    display.modes = vec![
        mode(1920, 1080, 60_000),
        mode(1920, 1080, 120_000),
        mode(1280, 720, 50_000),
        mode(1280, 720, 59_940),
    ];
    assert_eq!(
        resolution_choices(display, mode(1920, 1080, 60_000)),
        vec![mode(1280, 720, 59_940), mode(1920, 1080, 60_000)]
    );
    assert_eq!(
        refresh_choices(display, mode(1280, 720, 50_000)),
        vec![mode(1280, 720, 50_000), mode(1280, 720, 59_940)]
    );
}

#[test]
fn apply_offers_bar_preferences_without_saving_them() {
    let state = select_display(open_settings_panel(two_desk_state()), 1);
    let before = state.persistent_state.encode();
    let layout = settings_layout(desk_shell()).unwrap();
    let (state, _) = press_in(state, layout.display_bar);
    let (state, action) = press_in(state, layout.apply);
    assert_eq!(state.persistent_state, before);
    assert_ne!(*expect_configure_displays(&action).persistent_state, before);
}

#[test]
fn mirror_workflow_uses_the_primary_source_and_extend_restores_separate_views() {
    let mut state = two_desk_state();
    state.displays[1].mode = mode(1280, 1024, 50_000);
    let projector_mode = state.displays[1].mode;
    state.displays[1].modes.push(projector_mode);
    state.outputs[1].x = 0;
    state.outputs[1].y = state.outputs[0].height;
    let state = open_settings_panel(state);
    let layout = settings_layout(desk_shell()).unwrap();
    let (state, _) = press_in(state, stepper_boxes(layout.arrangement).2);
    let config = applicable_configuration(&state, &settings_state(&state).unwrap()).unwrap();
    assert_eq!(
        config[1].mirror_of.as_deref(),
        Some(config[0].name.as_str())
    );
    assert_eq!(config[1].mode, mode(1280, 1024, 50_000));
    let (_, action) = press_in(state.clone(), layout.apply);
    let persistent: PersistentState =
        serde_json::from_value(expect_configure_displays(&action).persistent_state.clone())
            .unwrap();
    assert_eq!(
        persistent.extend_positions[&config[1].name],
        (0, state.outputs[0].height)
    );
    let (state, _) = press_in(state, stepper_boxes(layout.arrangement).0);
    let config = applicable_configuration(&state, &settings_state(&state).unwrap()).unwrap();
    assert!(config.iter().all(|display| display.mirror_of.is_none()));
    assert_eq!(config[1].x, 0);
    assert_eq!(
        config[1].y, state.outputs[0].height,
        "Extend restores the hand-arranged positions"
    );
}

#[test]
fn display_confirmation_remains_operable_over_an_authentication_prompt() {
    let _secret = crate::polkit::hold_test_secret();
    let _catalog = hold_catalog(vec![catalog_app(SEEDTERM_APPLICATION_ID, 940, 620)]);
    let mut state = desk_state();
    assert_eq!(open_polkit_prompt(&mut state, 801, 91), DesktopAction::None);
    state.display_change = DisplayChange::Pending {
        id: 42,
        remaining_millis: 18_000,
    };
    // The credential prompt answers presses before the shell route does, so
    // this proves the confirmation is reached ahead of it rather than covered
    // by it.
    let mut state = wake(migrate_state(state), 500_000);
    refresh_scene(&mut state);
    let (_, _, keep) = display_confirmation_layout(state.outputs[0]);
    state.pointer = pt(
        f64::from(keep.x + keep.width / 2),
        f64::from(keep.y + keep.height / 2),
    );
    let inspection = shell_widget_inspection(&state).unwrap();
    assert!(inspection.nodes.iter().any(|node| node.label == "Keep"));
    let (state, action) = press_in(state, keep);
    assert_eq!(
        action,
        DesktopAction::ResolveDisplayConfiguration { id: 42, keep: true }
    );
    assert!(
        owned_generation_state(&state).authentication.is_some(),
        "the covered prompt retains its conversation"
    );
}

#[test]
fn a_published_tray_item_raises_its_own_tooltip_without_taking_input() {
    let mut state = publishing(desk_state(), &[("Mail", None)]);
    TRAY.with(|tray| {
        let mut items = tray.borrow().as_ref().clone();
        items[0].tooltip = "2 unread messages".into();
        *tray.borrow_mut() = Rc::new(items);
    });
    state.pointer = centre_of(published_icon_box(&state));
    let (_, tip) = status_tip_layout(&state).expect("the tray item has a tooltip");
    assert_eq!(tip.text, "2 unread messages");
    assert!(tip.panel.bottom() <= bar_rect(shell(state.outputs[0])).y);
    refresh_scene(&mut state);
    let panel = SceneRect::from_logical(tip.panel);
    assert!(state.scene.iter().any(|element| {
        element.rectangle == panel && element.rgba == status_tip_rgba() && !element.pointer_opaque
    }));
}

#[test]
fn pressing_a_disabled_tray_submenu_keeps_its_children_closed() {
    let mut parent = published_menu_row(2, "More", vec![published_menu_row(3, "Exit", Vec::new())]);
    parent.enabled = false;
    let state = publishing_menu(desk_state(), vec![parent]);
    let icon = center_of(published_icon_box(&state));
    let (state, _) = press_button_at(state, icon.x, icon.y, CONTEXT_MENU_BUTTON);
    let before = tray_menu_state().expect("the menu is open");
    let (_, layout) = open_tray_menu(&state).unwrap();
    let row = &layout.panels[0].rows[0];
    assert!(row.opens && !row.enabled);
    let position = center_of(row.rectangle);
    let (state, action) = press_at(state, position.x, position.y);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(tray_menu_state().unwrap().path, before.path);
    let (_, layout) = open_tray_menu(&state).expect("the parent menu stays open");
    assert_eq!(layout.panels.len(), 1, "no child panel opens");
    set_tray_menu(None);
}

#[test]
fn an_item_is_menu_icon_keeps_its_middle_button_action() {
    let state = publishing_menu(
        desk_state(),
        vec![
            published_menu_row(1, "Show", Vec::new()),
            published_menu_row(2, "Quit", Vec::new()),
        ],
    );
    TRAY.with(|tray| {
        let mut items = tray.borrow().as_ref().clone();
        items[0].menu = true;
        *tray.borrow_mut() = Rc::new(items);
    });
    let aim = center_of(published_icon_box(&state));
    let (state, _) = press_button_at(state, aim.x, aim.y, TRAY_SECONDARY_BUTTON);
    assert!(open_tray_menu(&state).is_none());
    let (state, _) = press_button_at(state, aim.x, aim.y, PRIMARY_POINTER_BUTTON);
    assert!(open_tray_menu(&state).is_some());
    set_tray_menu(None);
}

#[test]
fn saved_settings_warning_wraps_completely_and_guards_moved_retry_targets() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
    let _restore = AppearanceGuard::capture();
    for percent in [100, 130] {
        let mut appearance = seeddesk_ui::appearance::Snapshot::default();
        appearance.preferences.text_size = seeddesk_ui::appearance::TextSize::from_percent(percent);
        seeddesk_ui::appearance::adopt(appearance);
        let _warnings = hold_warnings(12);
        let mut state = desk_state();
        // The warning panel also requires its badge and the Settings tray to
        // fit. Find the narrowest width at which the real surface can open.
        let warnings = current_warnings();
        state.outputs[0].width = (warning_window_min_width() + clock_margin() * 2
            ..=state.outputs[0].width)
            .find(|width| {
                let mut output = shell_outputs(&state)[0];
                output.rectangle.width = *width;
                warning_window_layout(output, &warnings, 0).is_some()
            })
            .expect("a supported narrow warning surface");
        drop(warnings);
        rehome_displays(&mut state);
        let _ = open_warning_window(&state); // a newly opened surface has no stale targets
        set_warning_window(&mut state, 0);
        let (_, before) = open_warning_window(&state).unwrap();
        update_generation_state(&mut state, |generation| {
            generation.preferences_read_error =
                Some("The file was written by a newer SeedDesk.".into());
        });
        refresh_saved_settings_warning(&state);
        let (_, layout) = open_warning_window(&state).unwrap();
        let warnings = current_warnings();
        let row = &layout.rows[0];
        let warning = &warnings[row.warning];
        assert!(warning.is_saved_settings());
        assert_eq!(row.close.width, 0);
        let title = wrapped_words(body_font(), &warning.title, row.title.width, usize::MAX);
        let detail = wrapped_words(detail_font(), &warning.detail, row.detail.width, usize::MAX);
        assert_eq!(
            title.join(" ").split_whitespace().collect::<Vec<_>>(),
            warning.title.split_whitespace().collect::<Vec<_>>()
        );
        assert_eq!(
            detail.join(" ").split_whitespace().collect::<Vec<_>>(),
            warning.detail.split_whitespace().collect::<Vec<_>>()
        );
        assert!(detail.len() > 1);
        assert_eq!(
            row.title.height,
            title.len() as i32 * body_font().line_height
        );
        assert_eq!(
            row.detail.height,
            detail.len() as i32 * detail_font().line_height
        );
        assert!(row.title.bottom() <= row.detail.y);
        assert!(row.detail.bottom() <= row.rectangle.bottom());
        assert!(rectangle_fits(layout.panel, state.outputs[0]));
        let moved = layout
            .rows
            .iter()
            .skip(1)
            .filter(|after| {
                before
                    .rows
                    .iter()
                    .any(|old| old.warning + 1 == after.warning && old.rectangle != after.rectangle)
            })
            .collect::<Vec<_>>();
        assert!(
            !moved.is_empty(),
            "the exceptional row moves existing targets"
        );
        for target in moved {
            assert!(inactive_warning_controls().contains(&target.rectangle));
            assert!(warning_controls_blocked(centre_of(target.rectangle)));
        }
        state.pointer = centre_of(row.rectangle);
        drop(warnings);
        assert_eq!(
            handle_warning_window_press(&mut state, 0, &layout, PRIMARY_POINTER_BUTTON),
            DesktopAction::None
        );
        clock.advance(Duration::from_millis(499));
        assert!(warning_controls_blocked(state.pointer));
        clock.advance(Duration::from_millis(1));
        assert!(!warning_controls_blocked(state.pointer));
        assert_eq!(
            handle_warning_window_press(&mut state, 0, &layout, PRIMARY_POINTER_BUTTON),
            DesktopAction::RetryPersistentStateRead
        );
        update_generation_state(&mut state, |generation| generation.warning_window = None);
        let _ = open_warning_window(&state);
    }
}

#[test]
fn background_work_unavailable_warning_is_persistent_interactive_and_recovers_on_event() {
    seeddesk_test_seal::seal_test!();
    let _warnings = hold_snapshot(vec![warnings::for_test(
        "other",
        "Another notice",
        "A separate ordinary notice.",
    )]);
    let mut state = desk_state();
    state.background_work_unavailable = Some(
        seeddesk_core::desktop_protocol::BackgroundWorkUnavailable::new(
            "background-work cgroup missing",
        ),
    );
    refresh_background_work_warning(&state);
    rehome_displays(&mut state);
    set_warning_window(&mut state, 0);
    let (_, layout) = open_warning_window(&state).unwrap();
    let warnings = current_warnings();
    let row = &layout.rows[0];
    let warning = &warnings[row.warning];
    assert!(warning.is_background_work_unavailable());
    assert_eq!(row.close.width, 0, "persistent warning cannot be dismissed");
    assert!(warning_row_answers_press(warning, &[]));
    assert!(warning.detail.contains("Heavy builds and gates are paused"));
    assert!(warning.detail.contains("background-work cgroup missing"));
    assert!(warning.detail.contains("Press to retry."));
    state.pointer = centre_of(row.rectangle);
    drop(warnings);
    assert_eq!(
        handle_warning_window_press(&mut state, 0, &layout, PRIMARY_POINTER_BUTTON),
        DesktopAction::RetryBackgroundWork
    );

    state.background_work_unavailable = None;
    let (state, _) = expect_updated(answered_event(state, DesktopEvent::BackgroundWorkChanged));
    assert!(
        !current_warnings()
            .iter()
            .any(warnings::Warning::is_background_work_unavailable),
        "BackgroundWorkChanged must clear the warning when recovered"
    );
    let _ = state;
}

#[test]
fn every_warning_row_wraps_its_whole_text_beside_its_close_mark() {
    seeddesk_test_seal::seal_test!();
    let _restore = AppearanceGuard::capture();
    // A row nothing opens is the only place its explanation can be read.
    let long = "The new root component starts once you log out of SeedDesk. Running apps keep working until then, and nothing has to be done before that.";
    for percent in [100, 130] {
        let mut appearance = seeddesk_ui::appearance::Snapshot::default();
        appearance.preferences.text_size = seeddesk_ui::appearance::TextSize::from_percent(percent);
        seeddesk_ui::appearance::adopt(appearance);
        let _warnings = hold_snapshot(vec![
            warnings::for_test("short", "Upgradeable app", "1.0 installed; 2.0 available"),
            warnings::for_test(
                "long",
                "A program launch update takes effect when you log out",
                long,
            ),
        ]);
        let mut state = desk_state();
        let warnings = current_warnings();
        state.outputs[0].width = (warning_window_min_width() + clock_margin() * 2
            ..=state.outputs[0].width)
            .find(|width| {
                let mut output = shell_outputs(&state)[0];
                output.rectangle.width = *width;
                warning_window_layout(output, &warnings, 0).is_some()
            })
            .expect("a supported narrow warning surface");
        drop(warnings);
        rehome_displays(&mut state);
        set_warning_window(&mut state, 0);
        let (_, layout) = open_warning_window(&state).unwrap();
        let warnings = current_warnings();
        assert_eq!(layout.rows.len(), 2, "both rows fit the window");
        let short = &layout.rows[0];
        assert_eq!(
            short.rectangle.height,
            warning_window_row_height(),
            "a row that fits keeps the standard height"
        );
        let row = &layout.rows[1];
        let warning = &warnings[row.warning];
        assert!(!warning.is_saved_settings());
        assert!(row.close.width > 0, "an ordinary row keeps its close mark");
        assert!(row.title.right() <= row.close.x && row.detail.right() <= row.close.x);
        let title = wrapped_words(body_font(), &warning.title, row.title.width, usize::MAX);
        let detail = wrapped_words(detail_font(), &warning.detail, row.detail.width, usize::MAX);
        assert_eq!(
            title.join(" ").split_whitespace().collect::<Vec<_>>(),
            warning.title.split_whitespace().collect::<Vec<_>>()
        );
        assert_eq!(
            detail.join(" ").split_whitespace().collect::<Vec<_>>(),
            warning.detail.split_whitespace().collect::<Vec<_>>()
        );
        assert!(
            detail.len() > 1,
            "the long detail wraps instead of being cut short"
        );
        assert_eq!(
            row.title.height,
            title.len() as i32 * body_font().line_height
        );
        assert_eq!(
            row.detail.height,
            detail.len() as i32 * detail_font().line_height
        );
        assert!(row.rectangle.height > warning_window_row_height());
        assert!(row.title.bottom() <= row.detail.y);
        assert!(row.detail.bottom() <= row.rectangle.bottom());
        assert_eq!(short.rectangle.bottom(), row.rectangle.y);
        assert!(rectangle_fits(layout.panel, state.outputs[0]));
        drop(warnings);
        update_generation_state(&mut state, |generation| generation.warning_window = None);
        let _ = open_warning_window(&state);
    }
}

fn replace_panel_menu_entries(entries: Vec<tray::MenuEntry>) {
    TRAY.with(|tray| {
        let mut items = tray.borrow().as_ref().clone();
        items[0].entries = entries;
        *tray.borrow_mut() = Rc::new(items);
    });
}

fn open_panel_menu_fixture(entries: Vec<tray::MenuEntry>, short: bool) -> DesktopState {
    set_tray_menu(None);
    tray_menu_button(false);
    let mut state = publishing_menu(desk_state(), entries);
    if short {
        state.outputs[0].height = bar_height() * 4;
        rehome_displays(&mut state);
    }
    let key = TRAY.with(|tray| tray.borrow()[0].key.clone());
    open_tray_menu_for(&mut state, 0, &key);
    synchronize_tray_menu(&state);
    let _ = open_tray_menu(&state).unwrap_or_else(|| panic!("the fixture opens its published root: outputs={:?}, boxes={:?}, covered={}, entries={}, state={:?}", shell_outputs(&state), tray_item_boxes_on(&state).iter().map(|(index, rect, icon)| (*index, *rect, icon.key.clone())).collect::<Vec<_>>(), tray_is_covered(&state), TRAY.with(|tray| tray.borrow()[0].entries.len()), tray_menu_state()));
    state
}

#[test]
fn panel_menu_tray_viewports_reach_all_64_rows_and_close_a_hidden_anchor() {
    let mut entries = (1..=64)
        .map(|id| published_menu_row(id, &format!("Row {id}"), Vec::new()))
        .collect::<Vec<_>>();
    entries[5].separator = true;
    entries[7].enabled = false;
    entries[0].children = vec![published_menu_row(100, "Child", Vec::new())];
    entries[0].submenu = true;
    let mut state = open_panel_menu_fixture(entries, false);
    let first = open_tray_menu(&state).unwrap().1;
    let panel = &first.panels[0];
    assert!(panel.viewport.scrollbar.is_some());
    assert_eq!(panel.rows.last().unwrap().id, 64);
    assert_eq!(panel.logical_rows.len(), 63);
    assert_eq!(
        ring_stops(&state).len(),
        62,
        "the disabled action is no keyboard stop"
    );
    for index in 0..62 {
        reveal_panel_ring_entry(&mut state, index);
        let stops = ring_stops(&state);
        let bounds = widget_region_bounds(&stops[index].region).unwrap();
        let layout = open_tray_menu(&state).unwrap().1;
        assert!(bounds.fits(layout.panels[0].panel));
        assert!(layout.panels[0]
            .rows
            .iter()
            .all(|row| rectangle_fits(row.rectangle, layout.panels[0].panel)));
    }
    let layout = open_tray_menu(&state).unwrap().1;
    set_panel_position(
        &mut state,
        layout.panels[0].panel,
        &layout.panels[0].viewport,
        0.0,
    );
    let row = open_tray_menu(&state).unwrap().1.panels[0].rows[0].rectangle;
    state.pointer = pt(f64::from(row.x + 2), f64::from(row.y + row.height / 2));
    synchronize_tray_menu(&state);
    let press = tray_menu_press_at(&state).unwrap();
    dispatch_tray_menu_press(&mut state, press);
    assert_eq!(open_tray_menu(&state).unwrap().1.panels.len(), 2);
    let layout = open_tray_menu(&state).unwrap().1;
    set_panel_position(
        &mut state,
        layout.panels[0].panel,
        &layout.panels[0].viewport,
        1000.0,
    );
    assert!(tray_menu_state().unwrap().path.is_empty());
    assert_eq!(open_tray_menu(&state).unwrap().1.panels.len(), 1);
    set_tray_menu(None);
}

#[test]
fn panel_menu_tray_slots_hold_geometry_and_revoke_changed_authority() {
    let original = vec![
        published_menu_row(1, "A", Vec::new()),
        published_menu_row(2, "B", Vec::new()),
        published_menu_row(3, "C", Vec::new()),
    ];
    let mut state = open_panel_menu_fixture(original.clone(), false);
    let first = open_tray_menu(&state).unwrap().1;
    let row = first.panels[0].rows[1].rectangle;
    state.pointer = pt(f64::from(row.x + 2), f64::from(row.y + row.height / 2));
    synchronize_tray_menu(&state);
    let _ = open_tray_menu(&state);
    replace_panel_menu_entries(vec![
        published_menu_row(4, "A much wider newcomer", Vec::new()),
        original[2].clone(),
        original[0].clone(),
    ]);
    synchronize_tray_menu(&state);
    let held = open_tray_menu(&state).unwrap().1;
    assert_eq!(held.panels[0].panel, first.panels[0].panel);
    assert_eq!(
        held.panels[0]
            .rows
            .iter()
            .map(|row| (row.id, row.rectangle))
            .collect::<Vec<_>>(),
        first.panels[0]
            .rows
            .iter()
            .map(|row| (row.id, row.rectangle))
            .collect::<Vec<_>>()
    );
    assert!(!held.panels[0].rows[1].enabled);
    let _ = shell_ui_inventory_within(&state, 256, false);
    assert_eq!(
        open_tray_menu(&state).unwrap().1.panels[0].rows,
        held.panels[0].rows,
        "inventory probes preserve the pending tray hold"
    );
    assert!(tray_menu_press_at(&state).is_none());
    replace_panel_menu_entries(original.clone());
    synchronize_tray_menu(&state);
    assert!(
        !open_tray_menu(&state).unwrap().1.panels[0].rows[1].enabled,
        "withdrawn authority never revives in a held slot"
    );
    let mut latest = original;
    latest[0].label = "Newest A".to_owned();
    replace_panel_menu_entries(latest);
    synchronize_tray_menu(&state);
    let _ = open_tray_menu(&state);
    state.pointer = Point { x: 20.0, y: 20.0 };
    synchronize_tray_menu(&state);
    let newest = open_tray_menu(&state).unwrap().1;
    assert_eq!(newest.panels[0].rows[0].label, "Newest A");
    assert!(newest.panels[0].rows[1].enabled);
    set_tray_menu(None);
}

#[test]
fn panel_menu_tray_presses_survive_exit_without_redirecting_to_a_same_label() {
    let mut state = open_panel_menu_fixture(vec![published_menu_row(1, "Same", Vec::new())], false);
    let layout = open_tray_menu(&state).unwrap().1;
    let row = layout.panels[0].rows[0].rectangle;
    state.pointer = pt(f64::from(row.x + 3), f64::from(row.y + row.height / 2));
    synchronize_tray_menu(&state);
    tray_menu_button(true);
    assert_eq!(
        press_shell_button(&state),
        Some(PressedShellButton::Ordinary)
    );
    state.pointer = Point { x: 20.0, y: 20.0 };
    synchronize_tray_menu(&state);
    replace_panel_menu_entries(vec![published_menu_row(2, "Same", Vec::new())]);
    synchronize_tray_menu(&state);
    assert_eq!(open_tray_menu(&state).unwrap().1.panels[0].rows[0].id, 1);
    replace_panel_menu_entries(vec![published_menu_row(3, "Newest", Vec::new())]);
    synchronize_tray_menu(&state);
    let _ = open_tray_menu(&state);
    state.pointer = pt(f64::from(row.x + 3), f64::from(row.y + row.height / 2));
    synchronize_tray_menu(&state);
    assert!(release_shell_button(&state).is_none());
    tray_menu_button(false);
    assert_eq!(
        open_tray_menu(&state).unwrap().1.panels[0].rows[0].id,
        1,
        "hover still holds the ended slot"
    );
    state.pointer = Point { x: 20.0, y: 20.0 };
    synchronize_tray_menu(&state);
    assert_eq!(open_tray_menu(&state).unwrap().1.panels[0].rows[0].id, 3);
    set_tray_menu(None);
    assert!(SHELL_BUTTONS.with(|buttons| buttons.borrow().armed().is_none()));
}

#[test]
fn panel_menu_tray_empty_arrivals_and_output_changes_retire_the_old_view() {
    let mut state = open_panel_menu_fixture(Vec::new(), false);
    let empty = open_tray_menu(&state).unwrap().1.panels[0].panel;
    state.pointer = pt(f64::from(empty.x + 3), f64::from(empty.y + 3));
    synchronize_tray_menu(&state);
    let _ = open_tray_menu(&state);
    replace_panel_menu_entries(vec![published_menu_row(1, "First", Vec::new())]);
    synchronize_tray_menu(&state);
    assert!(open_tray_menu(&state).unwrap().1.panels[0].rows.is_empty());
    state.pointer = Point { x: 20.0, y: 20.0 };
    synchronize_tray_menu(&state);
    assert_eq!(open_tray_menu(&state).unwrap().1.panels[0].rows[0].id, 1);
    state.outputs[0].height -= 50;
    rehome_displays(&mut state);
    synchronize_tray_menu(&state);
    assert!(
        open_tray_menu(&state).unwrap().1.panels[0].panel.bottom()
            <= bar_rect(shell(state.outputs[0])).y
    );
    TRAY.with(|tray| *tray.borrow_mut() = Rc::new(Vec::new()));
    assert!(open_tray_menu(&state).is_none());
    assert!(tray_menu_state().is_none());
}

#[test]
fn saved_settings_recovery_rejects_oversized_file_parts_and_merged_snapshots() {
    seeddesk_test_seal::seal_test!();
    fn rejected(action: &DesktopAction) -> bool {
        match action {
            DesktopAction::FinishPersistentStateRead { accepted } => !accepted,
            DesktopAction::Batch { actions } => actions.iter().any(rejected),
            _ => false,
        }
    }
    fn saves(action: &DesktopAction) -> usize {
        match action {
            DesktopAction::SavePersistentState { .. } => 1,
            DesktopAction::Batch { actions } => actions.iter().map(saves).sum(),
            _ => 0,
        }
    }
    let maximum = seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES;
    for merged in [false, true] {
        let mut state = desk_state();
        let base = serde_json::to_value(owned_persistent_state(&state)).unwrap();
        let mut mine = base.clone();
        let file = if merged {
            mine["mine_future"] = serde_json::json!("m".repeat(maximum / 2 + 1));
            let mut file = base.clone();
            file["file_future"] = serde_json::json!("f".repeat(maximum / 2 + 1));
            assert!(serde_json::to_vec(&mine).unwrap().len() <= maximum);
            assert!(serde_json::to_vec(&file).unwrap().len() <= maximum);
            file
        } else {
            serde_json::json!({"file_future":"f".repeat(maximum)})
        };
        state.persistent_state = PrivateState::received(mine.clone());
        update_generation_state(&mut state, |generation| {
            generation.preferences_read_error = Some("The file is damaged.".into());
            generation.preferences_recovery_base = Some(base);
        });
        let (state, action) = send_event(
            state,
            DesktopEvent::PersistentStateRead {
                state: Some(file),
                error: None,
            },
        );
        assert!(rejected(&action));
        assert_eq!(saves(&action), 0);
        assert_eq!(state.persistent_state, mine);
        assert_eq!(
            generation_state(&state).preferences_read_error.as_deref(),
            Some("The file is damaged.")
        );
    }
}

#[test]
fn an_accepted_recovery_ignores_a_stale_load_notice_after_migration() {
    seeddesk_test_seal::seal_test!();
    let mut state = desk_state();
    let base = serde_json::to_value(owned_persistent_state(&state)).unwrap();
    update_generation_state(&mut state, |generation| {
        generation.preferences_read_error = Some("The file is damaged.".into());
        generation.preferences_recovery_base = Some(base.clone());
    });
    let mut file = base.clone();
    file["do_not_disturb"] = serde_json::json!(true);
    let (state, _) = send_event(
        state,
        DesktopEvent::PersistentStateRead {
            state: Some(file),
            error: None,
        },
    );
    assert!(generation_state(&state).preferences_recovery_complete);
    let state = expect_restored(handle_request(
        BrokerRequest::Restore {
            state,
            repository_catalog: None,
        },
        &DesktopPolicy::default(),
    ));
    let (state, _) = send_event(
        state,
        DesktopEvent::PersistentStateSaved {
            request: None,
            state: base,
            error: Some("Saved desktop settings could not be read. The file is damaged.".into()),
        },
    );
    assert!(generation_state(&state).preferences_read_error.is_none());
    assert!(generation_state(&state).preferences_recovery_base.is_none());
    assert!(generation_state(&state).preferences_recovery_complete);
    assert!(persistent_state(&state).do_not_disturb);
}

#[test]
fn an_off_bar_live_tray_menu_keeps_its_anchor_until_its_owner_leaves() {
    let mut state = publishing(desk_state(), &[("Background", None); 24]);
    state.outputs[0].width = 640;
    rehome_displays(&mut state);
    let key = TRAY.with(|tray| {
        let mut items = tray.borrow().as_ref().clone();
        items[23].entries = vec![published_menu_row(1, "Inspect", Vec::new())];
        let key = items[23].key.clone();
        *tray.borrow_mut() = Rc::new(items);
        key
    });
    assert!(tray_item_boxes_on(&state)
        .iter()
        .all(|(_, _, item)| item.key != key));
    let anchor = rect(20, 100, 180, 24);
    dispatch_tray_control(
        &mut state,
        0,
        anchor,
        TrayControlPress {
            key: key.clone(),
            menu: false,
            kind: tray::PressKind::ContextMenu,
        },
    );
    assert_eq!(tray_menu_state().unwrap().anchor, anchor);
    assert!(
        open_tray_menu(&state).is_some(),
        "registered item access is independent of bar capacity"
    );
    state.outputs[0].width = 600;
    rehome_displays(&mut state);
    assert!(open_tray_menu(&state).is_some());
    assert_eq!(tray_menu_state().unwrap().key, key);
    TRAY.with(|tray| *tray.borrow_mut() = Rc::new(Vec::new()));
    assert!(
        open_tray_menu(&state).is_none(),
        "withdrawal still revokes the menu"
    );
}
