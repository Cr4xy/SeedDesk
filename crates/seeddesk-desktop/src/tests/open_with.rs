#[track_caller]
fn open_with_answer(action: &DesktopAction) -> OpenWithServiceReply {
    decode_service_reply(action)
}

fn open_with_list_body(mime_type: &str, path: &[u8], default: Option<&str>) -> Vec<u8> {
    serde_json::to_vec(&OpenWithServiceRequest::List {
        service: "open_with".to_owned(),
        version: OPEN_WITH_SERVICE_VERSION,
        path: path.to_vec(),
        uri: None,
        mime_type: mime_type.to_owned(),
        default: default.map(str::to_owned),
    })
    .unwrap()
}

fn open_with_open_body(
    mime_type: &str,
    path: &[u8],
    kind: OpenWithProgramKind,
    program: &str,
) -> Vec<u8> {
    serde_json::to_vec(&OpenWithServiceRequest::Open {
        service: "open_with".to_owned(),
        version: OPEN_WITH_SERVICE_VERSION,
        path: path.to_vec(),
        uri: None,
        mime_type: mime_type.to_owned(),
        kind,
        program: program.to_owned(),
    })
    .unwrap()
}

fn installed_entry(
    name: &str,
    desktop_id: &str,
    exec: &str,
    mime_types: &[&str],
) -> program::Application {
    program::Application {
        detail: format!("{name} detail"),
        command: exec
            .split(' ')
            .filter(|word| !word.starts_with('%'))
            .map(str::to_owned)
            .collect(),
        exec: exec.to_owned(),
        mime_types: mime_types.iter().map(|mime| (*mime).to_owned()).collect(),
        takes_file: program::exec_takes_file(exec),
        ..test_installed_app(name, desktop_id, &[])
    }
}

fn names(programs: &[OpenWithProgram]) -> Vec<&str> {
    programs
        .iter()
        .map(|program| program.name.as_str())
        .collect()
}

/// Rank order: current default, exact MIME, parent MIME, generic file handler, then rest
/// (alphabetical within each). Matching must bridge stored Desktop File IDs to listed launch
/// identities so the user's default is recognised.
#[test]
fn a_recorded_desktop_file_id_is_recognised_as_the_entry_it_names() {
    let entries = vec![
        installed_entry(
            "Editor",
            "org.example.Editor",
            "/usr/bin/editor %U",
            &["text/plain"],
        ),
        installed_entry("Viewer", "viewer", "/usr/bin/viewer %f", &["text/plain"]),
    ];
    let inputs = RankInputs {
        own: &[],
        catalog: &[],
        entries: &entries,
        unlisted: &[],
        mime_type: "text/plain",
        ancestors: &[],
        fallback: None,
        default: Some("org.example.Editor.desktop"),
        links: false,
    };
    let programs = rank_programs(&inputs);
    assert_eq!(programs[0].name, "Editor");
    assert!(
        programs[0].default,
        "the recorded choice has to be the one marked as today's answer: {programs:?}"
    );
    assert!(!programs[1].default);
}

/// A program list shows an Asset Repository app with its repository's name
/// in front, which stays when a long name is cut; a built-in shows its title.
#[test]
fn a_repository_app_is_listed_with_its_repository_in_front() {
    let mut paint = catalog_app("paint", 1100, 760);
    paint.title = "Paint".to_owned();
    paint.open_path = true;
    let mut garden = catalog_app("garden-notes", 900, 700);
    garden.repository = Some("garden".to_owned());
    garden.title = "Notes".to_owned();
    garden.description = "Keep notes".to_owned();
    garden.open_path = true;
    let mut long = catalog_app("garden-long", 900, 700);
    long.repository = Some("garden".to_owned());
    long.title = "L".repeat(120);
    long.open_path = true;
    let catalog = vec![paint, garden, long];
    let programs = rank_programs(&RankInputs {
        own: &[],
        catalog: &catalog,
        entries: &[],
        unlisted: &[],
        mime_type: "text/plain",
        ancestors: &[],
        fallback: None,
        default: None,
        links: false,
    });
    let row = |program: &str| {
        programs
            .iter()
            .find(|row| row.program == program)
            .unwrap_or_else(|| panic!("{program} is listed: {programs:?}"))
    };
    assert_eq!(row("paint").name, "Paint");
    assert_eq!(row("garden-notes.garden").name, "garden · Notes");
    assert_eq!(row("garden-notes.garden").detail, "Keep notes");
    let (bounded, _) = bounded_programs(programs.clone());
    let long = bounded
        .iter()
        .find(|row| row.program == "garden-long.garden")
        .expect("the long name is listed");
    assert!(long.name.starts_with("garden · "), "{}", long.name);
    assert!(long.name.chars().count() < "garden · ".len() + 120);
}

/// A link is the same question about a different thing, and what can be
/// handed one is not what can be handed a file: an entry whose command line
/// asks for a path on this machine has no place for an address.
#[test]
fn a_link_offers_only_what_can_actually_be_handed_one() {
    let entries = vec![
        installed_entry(
            "Browser",
            "browser",
            "/usr/bin/browser %u",
            &["x-scheme-handler/https"],
        ),
        installed_entry("Viewer", "viewer", "/usr/bin/viewer %f", &[]),
    ];
    let catalog = vec![catalog_app("paint", 1100, 760)];
    let inputs = RankInputs {
        own: &[],
        catalog: &catalog,
        entries: &entries,
        unlisted: &[],
        mime_type: "x-scheme-handler/https",
        ancestors: &[],
        fallback: None,
        default: None,
        links: true,
    };
    let programs = rank_programs(&inputs);
    let browser = programs.iter().find(|p| p.name == "Browser").unwrap();
    assert!(browser.takes_file, "an entry asking for %u takes a link");
    assert!(browser.claims);
    let viewer = programs.iter().find(|p| p.name == "Viewer").unwrap();
    assert!(
        !viewer.takes_file,
        "an entry asking only for %f cannot be handed a link"
    );
    let paint = programs.iter().find(|p| p.program == "paint").unwrap();
    assert!(
        !paint.takes_file,
        "no repository app opens a link, so none is offered one"
    );
    assert!(
        !programs.iter().any(|program| program.default),
        "a link has no SeedDesk fallback to claim as today's answer: {programs:?}"
    );
}

#[test]
fn open_with_lists_every_program_best_guess_first() {
    let own = [OwnProgram {
        application_id: MUTATOR_APPLICATION_ID,
        label: "Mutator",
        detail: "Change this desktop while it runs",
    }];
    let mut notepad = catalog_app("notepad", 960, 680);
    notepad.title = "Notepad".to_owned();
    notepad.open_path = true;
    let mut calculator = catalog_app("calculator", 400, 500);
    calculator.title = "Calculator".to_owned();
    let catalog = vec![calculator, notepad];
    let entries = vec![
        installed_entry(
            "Rusty",
            "rusty.desktop",
            "/usr/bin/rusty %f",
            &["text/x-rust"],
        ),
        installed_entry(
            "Editor",
            "editor.desktop",
            "/usr/bin/editor %U",
            &["text/plain"],
        ),
        installed_entry(
            "Player",
            "player.desktop",
            "/usr/bin/player %U",
            &["audio/mpeg"],
        ),
        installed_entry("Clock", "clock.desktop", "/usr/bin/clock", &[]),
    ];
    let unlisted = vec![installed_entry(
        "Handler",
        "handler.desktop",
        "/usr/bin/handler %f",
        &["text/plain"],
    )];
    let ancestors = vec![
        "text/plain".to_owned(),
        "application/octet-stream".to_owned(),
    ];
    let inputs = RankInputs {
        own: &own,
        catalog: &catalog,
        entries: &entries,
        unlisted: &unlisted,
        mime_type: "text/x-rust",
        ancestors: &ancestors,
        fallback: Some("notepad"),
        default: Some("editor.desktop"),
        links: false,
    };
    let programs = rank_programs(&inputs);
    assert_eq!(
        names(&programs),
        vec![
            "Editor",
            "Notepad",
            "Rusty",
            "Handler",
            "Player",
            "Calculator",
            "Clock",
            "Mutator"
        ]
    );
    let editor = &programs[0];
    assert!(editor.default);
    assert!(editor.claims);
    assert!(editor.takes_file);
    assert_eq!(editor.kind, OpenWithProgramKind::Entry);
    assert_eq!(editor.program, "editor.desktop");
    let notepad = &programs[1];
    assert_eq!(notepad.kind, OpenWithProgramKind::App);
    assert!(notepad.claims && notepad.takes_file && !notepad.default);
    let handler = &programs[3];
    assert!(
        handler.claims,
        "a NoDisplay handler claiming a parent type is a claim"
    );
    let player = &programs[4];
    assert!(!player.claims && player.takes_file);
    let mutator = &programs[7];
    assert_eq!(mutator.kind, OpenWithProgramKind::Desktop);
    assert!(!mutator.takes_file);
    assert_eq!(programs.iter().filter(|program| program.default).count(), 1);
}

#[test]
fn open_with_marks_the_desktop_fallback_as_default_when_the_machine_names_none() {
    let mut notepad = catalog_app("notepad", 960, 680);
    notepad.title = "Notepad".to_owned();
    notepad.open_path = true;
    let catalog = vec![notepad];
    let entries = vec![installed_entry(
        "Anything",
        "anything.desktop",
        "/usr/bin/anything %f",
        &["text/plain"],
    )];
    let inputs = RankInputs {
        own: &[],
        catalog: &catalog,
        entries: &entries,
        unlisted: &[],
        mime_type: "text/plain",
        ancestors: &[],
        fallback: Some("notepad"),
        default: None,
        links: false,
    };
    let programs = rank_programs(&inputs);
    assert_eq!(names(&programs), vec!["Notepad", "Anything"]);
    assert!(programs[0].default);
    assert!(!programs[1].default);

    // A default the machine names but nothing here answers to — a program
    // that has since been removed — leaves the fallback as today's answer.
    let inputs = RankInputs {
        default: Some("gone.desktop"),
        ..inputs
    };
    let programs = rank_programs(&inputs);
    assert_eq!(names(&programs), vec!["Notepad", "Anything"]);
    assert!(programs[0].default);
}

/// An answer never outgrows one service packet: the lowest-ranked programs
/// are the ones left out, and the answer says how many.
#[test]
fn open_with_answers_are_bounded_to_one_packet() {
    let programs = (0..3000)
        .map(|index| OpenWithProgram {
            kind: OpenWithProgramKind::Entry,
            program: format!("program-{index:04}.desktop"),
            name: format!("Program {index:04} {}", "n".repeat(200)),
            detail: "d".repeat(300),
            claims: false,
            takes_file: true,
            default: false,
        })
        .collect::<Vec<_>>();
    let (kept, omitted) = bounded_programs(programs.clone());
    assert!(omitted > 0);
    assert_eq!(kept.len() + omitted, programs.len());
    assert!(kept
        .iter()
        .zip(&programs)
        .all(|(kept, wanted)| kept.program == wanted.program));
    assert!(kept.iter().all(
        |program| program.name.chars().count() <= MAX_OPEN_WITH_TEXT_CHARS
            && program.detail.chars().count() <= MAX_OPEN_WITH_TEXT_CHARS
    ));
    let encoded = serde_json::to_vec(&OpenWithServiceReply::Programs {
        version: OPEN_WITH_SERVICE_VERSION,
        programs: kept,
        omitted,
    })
    .unwrap();
    assert!(encoded.len() <= seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES);

    let (kept, omitted) = bounded_programs(programs[..3].to_vec());
    assert_eq!(kept.len(), 3);
    assert_eq!(omitted, 0);
}

/// Choosing a repository app launches it through the ordinary registry with
/// the exact path, and one that takes no path is started on its own.
#[test]
fn open_with_launches_a_catalog_app_with_the_exact_path() {
    let mut paint = catalog_app("paint", 1100, 760);
    paint.title = "Paint".to_owned();
    paint.open_path = true;
    let mut calculator = catalog_app("calculator", 400, 500);
    calculator.title = "Calculator".to_owned();
    let _catalog = hold_catalog(vec![paint, calculator]);
    let mut state = desk_state();
    let path = b"/home/seedtest/Pictures/caf\xe9.png";
    let action = handle_open_with_service_request(
        &mut state,
        81,
        open_with_open_body("image/png", path, OpenWithProgramKind::App, "paint"),
        false,
    );
    let (launch, reply) = expect_launch_and_reply(&action);
    assert_eq!(launch.application_id, "paint");
    assert_eq!(launch.size, LaunchSize::Desktop);
    assert_eq!(launch.parameters[REPOSITORY_APP_OPEN_PATH_PARAMETER], path);
    assert_eq!(
        launch.activation_source,
        LaunchActivationSource::DesktopServiceRequest { request: 81 }
    );
    assert_eq!(
        open_with_answer(reply),
        OpenWithServiceReply::Opened {
            version: OPEN_WITH_SERVICE_VERSION,
            application: "Paint".to_owned(),
            took_file: true,
        }
    );

    let action = handle_open_with_service_request(
        &mut state,
        82,
        open_with_open_body("image/png", path, OpenWithProgramKind::App, "calculator"),
        false,
    );
    let (launch, reply) = expect_launch_and_reply(&action);
    assert_eq!(
        launch
            .parameters
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["locale-preferences"]
    );
    assert_eq!(
        open_with_answer(reply),
        OpenWithServiceReply::Opened {
            version: OPEN_WITH_SERVICE_VERSION,
            application: "Calculator".to_owned(),
            took_file: false,
        }
    );

    let answer = handle_open_with_service_request(
        &mut state,
        83,
        open_with_open_body("image/png", path, OpenWithProgramKind::App, "gone"),
        false,
    );
    let OpenWithServiceReply::Unavailable { reason, .. } = open_with_answer(&answer) else {
        panic!("a missing app cannot report success");
    };
    assert!(reason.contains("no longer available"), "{reason}");
}

/// Tests byte-exact quoting into desktop Exec field codes (including non-UTF-8 bytes), URI delivery
/// via D-Bus activation, and launching entries with no file placeholder while reporting so.
#[test]
fn open_with_fills_an_installed_entry_with_the_file() {
    let path = b"/home/seedtest/it's caf\xe9.txt";
    let reader = installed_entry(
        "Reader",
        "reader.desktop",
        "/usr/bin/reader %f --keep",
        &["text/plain"],
    );
    let (launch, took_file) =
        entry_launch_action(&reader, OpenWithResource::File(path), shell(output()), 91)
            .expect("a file-taking entry launches");
    assert!(took_file);
    let launch = expect_launch(&launch);
    assert_eq!(launch.application_id, DESKTOP_ENTRY_APPLICATION_ID);
    let mut expected = b"exec '/usr/bin/reader' '/home/seedtest/it'\\''s caf".to_vec();
    expected.extend_from_slice(b"\xe9.txt' '--keep'");
    assert_eq!(launch.parameters[DESKTOP_ENTRY_COMMAND_PARAMETER], expected);
    assert_eq!(
        launch.activation_source,
        LaunchActivationSource::DesktopServiceRequest { request: 91 }
    );
    assert_eq!(
        launch.activation_target,
        LaunchActivationTarget::ApplicationId {
            app_id: "reader.desktop".to_owned()
        }
    );
    validate_launch_parameters(
        &application_spec(DESKTOP_ENTRY_APPLICATION_ID).unwrap(),
        launch.parameters,
    )
    .unwrap();

    let mut activatable = installed_entry("Viewer", "org.example.Viewer", "", &["image/png"]);
    activatable.dbus_name = Some("org.example.Viewer".to_owned());
    activatable.takes_file = true;
    let (launch, took_file) = entry_launch_action(
        &activatable,
        OpenWithResource::File(path),
        shell(output()),
        92,
    )
    .expect("a D-Bus entry launches");
    assert!(took_file);
    let launch = expect_launch(&launch);
    assert_eq!(launch.application_id, DESKTOP_ENTRY_DBUS_APPLICATION_ID);
    assert_eq!(
        launch.parameters[DESKTOP_ENTRY_DBUS_NAME_PARAMETER],
        b"org.example.Viewer".to_vec()
    );
    assert_eq!(
        launch.parameters[DESKTOP_ENTRY_DBUS_OPEN_PARAMETER],
        b"file:///home/seedtest/it%27s%20caf%E9.txt".to_vec()
    );
    assert!(!launch
        .parameters
        .contains_key(DESKTOP_ENTRY_DBUS_ACTION_PARAMETER));
    validate_launch_parameters(
        &application_spec(DESKTOP_ENTRY_DBUS_APPLICATION_ID).unwrap(),
        launch.parameters,
    )
    .unwrap();

    let clock = installed_entry("Clock", "clock.desktop", "/usr/bin/clock", &[]);
    let (launch, took_file) =
        entry_launch_action(&clock, OpenWithResource::File(path), shell(output()), 93)
            .expect("a clock still starts");
    assert!(!took_file);
    assert_eq!(
        expect_launch(&launch).parameters[DESKTOP_ENTRY_COMMAND_PARAMETER],
        b"exec '/usr/bin/clock'".to_vec()
    );

    let mut terminal = installed_entry(
        "Pager",
        "pager.desktop",
        "/usr/bin/pager %f",
        &["text/plain"],
    );
    terminal.terminal = true;
    assert!(
        entry_launch_action(
            &terminal,
            OpenWithResource::File(b"/home/seedtest/\xff"),
            shell(output()),
            94
        )
        .is_none(),
        "a terminal command travels as text and cannot carry a name that is not"
    );
    let empty = installed_entry("Nothing", "nothing.desktop", "", &[]);
    assert!(
        entry_launch_action(&empty, OpenWithResource::File(path), shell(output()), 95).is_none()
    );
}

/// Only File Explorer and the desktop's own file opener may ask; the answer
/// to anything else is not a launch.
#[test]
fn open_with_requires_file_explorer_or_the_file_opener() {
    let mut notepad = catalog_app("notepad", 960, 680);
    notepad.open_path = true;
    let _catalog = hold_catalog(vec![notepad]);
    let body = open_with_open_body(
        "text/plain",
        b"/home/seedtest/notes.txt",
        OpenWithProgramKind::App,
        "notepad",
    );
    let refused = app_service_call(
        &mut desk_state(),
        101,
        "another-app",
        9,
        asking_program("/usr/bin/another-app", 4242),
        body.clone(),
    );
    assert!(
        !matches!(refused, DesktopAction::Batch { .. }),
        "another app's opaque request must not become a launch"
    );
    for caller in [FILE_EXPLORER_APPLICATION_ID, FILE_OPENER_APPLICATION_ID] {
        let action = app_service_call(
            &mut desk_state(),
            102,
            caller,
            9,
            own_program("/usr/bin/caller", 4243),
            body.clone(),
        );
        assert!(
            matches!(action, DesktopAction::Batch { .. }),
            "{caller} may ask, got {action:?}"
        );
    }
}

/// A request that is not what the contract says gets a refusal, never a
/// launch: a relative path, a type that is not one, an identity with room for
/// a path in it, a descriptor nobody asked for, or the wrong version.
#[test]
fn open_with_refuses_malformed_requests() {
    let _catalog = hold_catalog(Vec::new());
    let mut state = desk_state();
    let refusals = [
        open_with_list_body("text/plain", b"notes.txt", None),
        open_with_list_body("text", b"/home/seedtest/notes.txt", None),
        open_with_list_body("text/plain", b"/home/seedtest/notes.txt", Some("../x.desktop")),
        open_with_open_body(
            "text/plain",
            b"/home/seedtest/notes.txt",
            OpenWithProgramKind::Entry,
            "../../etc/passwd",
        ),
        br#"{"service":"open_with","version":2,"operation":"list","path":[47],"mime_type":"text/plain"}"#.to_vec(),
        b"not json".to_vec(),
    ];
    for body in refusals {
        let answer = handle_open_with_service_request(&mut state, 111, body.clone(), false);
        assert!(
            matches!(
                open_with_answer(&answer),
                OpenWithServiceReply::Unavailable { .. }
            ),
            "{}",
            String::from_utf8_lossy(&body)
        );
    }
    let answer = handle_open_with_service_request(
        &mut state,
        112,
        open_with_list_body("text/plain", b"/home/seedtest/notes.txt", None),
        true,
    );
    assert!(matches!(
        open_with_answer(&answer),
        OpenWithServiceReply::Unavailable { .. }
    ));
    // A well-formed list is answered with a list, whatever this machine holds.
    let answer = handle_open_with_service_request(
        &mut state,
        113,
        open_with_list_body("text/plain", b"/home/seedtest/notes.txt", None),
        false,
    );
    assert!(matches!(
        open_with_answer(&answer),
        OpenWithServiceReply::Programs {
            version: OPEN_WITH_SERVICE_VERSION,
            ..
        }
    ));
}

#[test]
fn a_repository_app_has_one_association_identity() {
    assert_eq!(seeddesk_association_id("paint"), "seeddesk-paint.desktop");
    assert!(valid_open_with_program("org.gnome.TextEditor.desktop"));
    assert!(valid_open_with_program("seeddesk-paint.desktop"));
    assert!(!valid_open_with_program(""));
    assert!(!valid_open_with_program("a/b.desktop"));
    assert!(!valid_open_with_program(&"x".repeat(256)));
}

/// URI schemes share the MIME ranking pipeline: the resolved default ranks first, followed by
/// entries claiming the scheme.
#[test]
fn a_scheme_is_ranked_from_what_entries_claim_and_what_is_chosen_today() {
    let entries = [
        program::Application {
            detail: "Open web pages".to_owned(),
            search: String::new(),
            ..installed_entry(
                "Browser",
                "browser.desktop",
                "/usr/bin/browser %u",
                &["x-scheme-handler/https"],
            )
        },
        program::Application {
            detail: String::new(),
            search: String::new(),
            ..installed_entry(
                "Another Browser",
                "other.desktop",
                "/usr/bin/other %u",
                &["x-scheme-handler/https"],
            )
        },
    ];
    let ranked = rank_programs(&RankInputs {
        own: &[],
        catalog: &[],
        entries: &entries,
        unlisted: &[],
        mime_type: "x-scheme-handler/https",
        ancestors: &[],
        fallback: None,
        default: Some("other.desktop"),
        links: true,
    });
    assert_eq!(ranked[0].program, "other.desktop");
    assert!(ranked[0].default);
    assert_eq!(ranked[1].program, "browser.desktop");
    assert!(ranked[1].claims, "the entry claims the scheme");
}

#[test]
fn open_with_decodes_only_the_exec_template_and_keeps_resource_bytes_exact() {
    let bytes = b"/a\\% ' $ \xff";
    for (template, resource) in [
        (
            r#"/bin/sh "\\$HOME \\\\" %i %k %f"#,
            OpenWithResource::File(bytes.as_slice()),
        ),
        (
            r#"/bin/sh "\\$HOME \\\\" %i %k %u"#,
            OpenWithResource::Link(bytes.as_slice()),
        ),
    ] {
        let mut entry = installed_entry("Reader", "reader.desktop", template, &[]);
        entry.icon = r"an\sicon%k'$".to_owned();
        entry.desktop_file = Some(std::path::PathBuf::from(r"/entries/a %c '$\file.desktop"));
        let (launch, filled) = entry_launch_action(&entry, resource, shell(output()), 96).unwrap();
        assert!(filled);
        let parameters = expect_launch(&launch).parameters;
        let expected = [
            b"exec ".as_slice(),
            &shell_quoted_bytes(b"/bin/sh"),
            b" ",
            &shell_quoted_bytes(b"$HOME \\"),
            b" ",
            &shell_quoted_bytes(b"--icon"),
            b" ",
            &shell_quoted_bytes(b"an icon%k'$"),
            b" ",
            &shell_quoted_bytes(
                entry
                    .desktop_file
                    .as_ref()
                    .unwrap()
                    .as_os_str()
                    .as_encoded_bytes(),
            ),
            b" ",
            &shell_quoted_bytes(bytes),
        ]
        .concat();
        assert_eq!(parameters[DESKTOP_ENTRY_COMMAND_PARAMETER], expected);
    }
}

#[test]
fn file_open_reuses_the_subscribed_instance_and_restores_its_window() {
    let mut editor = catalog_app("tabbed-editor", 960, 680);
    editor.open_path = true;
    editor.open_types = vec!["text/plain".into()];
    let _catalog = hold_catalog(vec![editor]);
    let path = b"/home/seedtest/caf\xff.txt";
    for fallback in [true, false] {
        let mut state = desk_state();
        state.windows.clear();
        let instance = DesktopApplicationInstance::Launch { serial: 91 };
        let mut editor = window_at(51, "tabbed-editor");
        editor.application_instance = Some(instance);
        state.windows.push(editor);
        // A later window without a subscription must not receive the file.
        let mut other = window_at(52, "tabbed-editor");
        other.application_instance = Some(DesktopApplicationInstance::Launch { serial: 92 });
        state.windows.push(other);
        settle_virtual_desktops(&mut state);
        update_generation_state(&mut state, |generation| {
            let membership = generation.desktops.windows.get_mut(&51).unwrap();
            membership.desktop = 1;
            membership.minimized = true;
        });
        handle_activation_service_request(
            &mut state,
            701,
            "tabbed-editor".into(),
            instance,
            br#"{"operation":"subscribe","service":"app_activation","version":1,"open_path":true}"#
                .to_vec(),
            false,
        );
        // A generation reload keeps this capability on the exact instance.
        validate_private_state(&state).unwrap();
        let carried: GenerationState =
            serde_json::from_value(state.generation_state.encode()).unwrap();
        assert!(carried.activation.sessions[0].open_path);
        let action = if fallback {
            handle_open_file_service_request(
                &mut state,
                702,
                open_file_body("text/plain", path),
                false,
            )
        } else {
            handle_open_with_service_request(
                &mut state,
                702,
                open_with_open_body(
                    "text/plain",
                    path,
                    OpenWithProgramKind::App,
                    "tabbed-editor",
                ),
                false,
            )
        };
        assert!(
            launched(&action).is_empty(),
            "the file belongs in a tab: {action:?}"
        );
        assert_eq!(state.focused_window, Some(51));
        assert_eq!(active_virtual_desktop(&state), 1);
        assert!(window_is_shown(&state, 51));
        let events = sent_events(&action);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, 701);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&events[0].1).unwrap(),
            serde_json::json!({"event":"open", "version":1, "path":path})
        );
        if fallback {
            let actions = expect_batch_ref(&action);
            assert!(matches!(
                decode_service_reply::<OpenFileServiceReply>(actions.last().unwrap()),
                OpenFileServiceReply::Opened { .. }
            ));
        }
        activation_request_closed(&mut state, 701);
        assert!(
            activation::open_in_existing_application(&mut state, "tabbed-editor", path).is_none()
        );
    }
}

#[test]
fn file_open_requires_opt_in_and_the_matching_live_application_instance() {
    let mut state = desk_state();
    state.windows.clear();
    let instance = DesktopApplicationInstance::Launch { serial: 91 };
    let mut window = window_at(51, "tabbed-editor");
    window.application_instance = Some(instance);
    state.windows.push(window);
    for (application, subscriber, open_path) in [
        ("tabbed-editor", instance, false),
        (
            "tabbed-editor",
            DesktopApplicationInstance::Launch { serial: 92 },
            true,
        ),
        ("other-editor", instance, true),
    ] {
        handle_activation_service_request(&mut state, 701, application.into(), subscriber,
            serde_json::to_vec(&serde_json::json!({"operation":"subscribe", "service":"app_activation", "version":1, "open_path":open_path})).unwrap(), false);
        assert!(activation::open_in_existing_application(
            &mut state,
            "tabbed-editor",
            b"/note.txt"
        )
        .is_none());
        activation_request_closed(&mut state, 701);
    }
    handle_activation_service_request(
        &mut state,
        701,
        "tabbed-editor".into(),
        instance,
        br#"{"operation":"subscribe","service":"app_activation","version":1}"#.to_vec(),
        false,
    );
    let mut legacy = state.generation_state.encode();
    legacy["activation"]["sessions"][0]
        .as_object_mut()
        .unwrap()
        .remove("open_path");
    let carried: GenerationState = serde_json::from_value(legacy).unwrap();
    assert!(!carried.activation.sessions[0].open_path);
}

#[test]
fn repository_app_defaults_match_same_repository_and_deliver_to_running_window() {
    let mut photos_app = catalog_app("viewer", 800, 600);
    photos_app.title = "Viewer".to_owned();
    photos_app.repository = Some("photos".to_owned());
    photos_app.open_path = true;
    photos_app.open_types = vec!["image/png".to_owned()];

    // Rows carry <id>.<repository>; both the full name and an older short name
    // mark it as default, while another repository's name does not.
    let list_with = |default: Option<&str>| {
        rank_programs(&RankInputs {
            own: &[],
            catalog: std::slice::from_ref(&photos_app),
            entries: &[],
            unlisted: &[],
            mime_type: "image/png",
            ancestors: &[],
            fallback: None,
            default,
            links: false,
        })
    };
    let paired = list_with(Some("seeddesk-viewer.photos.desktop"));
    assert_eq!(paired[0].program, "viewer.photos");
    assert!(paired[0].default);

    let short = list_with(Some("seeddesk-viewer.desktop"));
    assert_eq!(short[0].program, "viewer.photos");
    assert!(short[0].default);

    let other_repo = list_with(Some("seeddesk-viewer.studio.desktop"));
    assert_eq!(other_repo[0].program, "viewer.photos");
    assert!(!other_repo[0].default);

    // Implicit fallback still marks a repository app whose row carries <id>.<repo>.
    let fallback_ranked = rank_programs(&RankInputs {
        own: &[],
        catalog: std::slice::from_ref(&photos_app),
        entries: &[],
        unlisted: &[],
        mime_type: "image/png",
        ancestors: &[],
        fallback: Some("viewer"),
        default: None,
        links: false,
    });
    assert_eq!(fallback_ranked[0].program, "viewer.photos");
    assert!(fallback_ranked[0].default);
    assert!(fallback_ranked[0].claims);

    // Opening with another repository's full name is refused; both the matching
    // full name and an older short name open the app, and a running tabbed
    // window receives the file via its bare application id.
    let _catalog = hold_catalog(vec![photos_app]);
    let mut state = desk_state();
    state.windows.clear();
    let path = b"/home/user/picture.png";

    let refused = handle_open_with_service_request(
        &mut state,
        10,
        open_with_open_body("image/png", path, OpenWithProgramKind::App, "viewer.studio"),
        false,
    );
    assert!(matches!(
        open_with_answer(&refused),
        OpenWithServiceReply::Unavailable { .. }
    ));

    let opened_short = handle_open_with_service_request(
        &mut state,
        11,
        open_with_open_body("image/png", path, OpenWithProgramKind::App, "viewer"),
        false,
    );
    assert_eq!(launched(&opened_short), vec!["viewer"]);

    let opened_full = handle_open_with_service_request(
        &mut state,
        12,
        open_with_open_body("image/png", path, OpenWithProgramKind::App, "viewer.photos"),
        false,
    );
    assert_eq!(launched(&opened_full), vec!["viewer"]);

    let instance = DesktopApplicationInstance::Launch { serial: 77 };
    let mut window = window_at(55, "viewer");
    window.application_instance = Some(instance);
    state.windows.push(window);
    handle_activation_service_request(
        &mut state,
        701,
        "viewer".into(),
        instance,
        br#"{"operation":"subscribe","service":"app_activation","version":1,"open_path":true}"#
            .to_vec(),
        false,
    );
    let delivered = handle_open_with_service_request(
        &mut state,
        13,
        open_with_open_body("image/png", path, OpenWithProgramKind::App, "viewer.photos"),
        false,
    );
    assert!(
        launched(&delivered).is_empty(),
        "running repository app receives the file rather than starting a second window"
    );
    let events = sent_events(&delivered);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, 701);
}
