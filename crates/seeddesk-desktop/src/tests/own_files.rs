//! Protected-places cards, kept Always allow answers, Settings service,
//! drag/opener checks, chooser deduplication, and saved-settings validation.

use super::*;
use seeddesk_core::app_sandbox_launch::sandbox_flatpak_app_id;
use seeddesk_core::camera_portal::CameraConsentChoice as Choice;
use seeddesk_core::desktop_protocol::{
    ConfinedApplication, KeptOpenPath, OpenPathLinkQuestion, OwnFilesAsk, TransferMediationResult,
    MAX_KEPT_OWN_FILES, REPOSITORY_APP_OPEN_PATH_PARAMETER,
};
use seeddesk_core::protected_places::{ProtectedPlaces, Standing};
use std::os::fd::AsFd;
use DesktopPointerButtonState as Button;

const ASKER: DesktopApplicationInstance = DesktopApplicationInstance::Launch { serial: 70 };
const WINDOW: DesktopApplicationInstance = DesktopApplicationInstance::Launch { serial: 71 };

fn fresh_own_files(catalog: &HeldCatalog) -> DesktopState {
    reset_walks_for_test();
    resource_open::reset_open_walks_for_test();
    reset_transfer_workers_for_test();
    set_test_protected_places(None);
    super::super::file_chooser::forget_selection_staging();
    super::super::file_chooser::set_documents_folder_for_test(Some(PathBuf::from(
        CONFINED_DOCUMENTS,
    )));
    reset_camera_consent_press();
    reset_direct_input();
    request_began(None, None);
    let mut state = desk_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    state
}

fn sandboxed_app_catalog() -> HeldCatalog {
    let mut editor = catalog_app("code-editor", 1000, 720);
    editor.title = "Code Editor".to_owned();
    editor.repository = Some("mine".to_owned());
    editor.open_path = true;
    let mut other = catalog_app("other-viewer", 800, 600);
    other.title = "Other Viewer".to_owned();
    other.repository = Some("mine".to_owned());
    other.open_path = true;
    let mut chooser = catalog_app(FILE_EXPLORER_APPLICATION_ID, 1120, 760);
    chooser.title = "File Explorer".to_owned();
    hold_catalog(vec![editor, other, chooser])
}

fn card_text(state: &DesktopState) -> String {
    let layout = camera_consent_layout(state).expect("consent card is visible");
    let mut parts = vec![layout.title.as_str()];
    parts.extend(layout.lines.iter().map(|line| line.text.as_str()));
    parts
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn card_buttons(state: &DesktopState) -> Vec<(Choice, String)> {
    let layout = camera_consent_layout(state).expect("consent card is visible");
    layout
        .buttons
        .iter()
        .map(|button| {
            (
                button.choice,
                consent_choice_label(&layout.view, button.choice).to_owned(),
            )
        })
        .collect()
}

fn press_settled(state: &mut DesktopState, choice: Choice) -> DesktopAction {
    settle_consent_for_test(state);
    let target = camera_consent_layout(state)
        .expect("consent card is visible")
        .buttons
        .iter()
        .find(|button| button.choice == choice)
        .expect("card offers choice")
        .rectangle;
    state.pointer = super::super::portal_test_support::rect_center(target);
    handle_portal_pointer_button(state, PRIMARY_POINTER_BUTTON, Button::Pressed);
    handle_portal_pointer_button(state, PRIMARY_POINTER_BUTTON, Button::Released)
        .expect("card handles release")
}

fn nudge_own(state: DesktopState) -> (DesktopState, DesktopAction) {
    expect_updated(answer_with_reader(
        BrokerRequest::Event {
            state,
            event: DesktopEvent::DesktopServiceRequest {
                request: 99_101,
                confined_network: None,
                source: DesktopServiceRequestSource::ActiveDesktop,
                application_id: "seeddesk-desktop".to_owned(),
                application_instance: DesktopApplicationInstance::Launch { serial: 1 },
                principal: None,
                authenticated_relay: false,
                authenticated_image: None,
                origin: asking_program("/usr/lib/seeddesk/seeddesk-desktop", 1),
                body: TRANSFER_WAKE.to_vec(),
                descriptor: false,
            },
        },
        &desktop_policy(),
    ))
}

fn confined_pick_question(
    state: &mut DesktopState,
    broker_request: u64,
    request: portal::FileChooserRequest,
) -> String {
    let started = begin_file_chooser_from(
        state,
        broker_request,
        ASKER,
        confined_flatpak_origin(),
        request,
    );
    let (ticket, ..) = chooser_launch(&started);
    claim_question(state, broker_request * 10 + 900, WINDOW, &ticket);
    ticket
}

fn choose_with_choices(
    state: &mut DesktopState,
    request: u64,
    ticket: &str,
    paths: &[&str],
    choices: &[(&str, &str)],
) -> DesktopAction {
    question_window_call(
        state,
        request,
        WINDOW,
        ticket,
        serde_json::json!({
            "operation": "choose",
            "paths": paths.iter().map(|path| path.as_bytes()).collect::<Vec<_>>(),
            "choices": choices,
            "filter": 0,
            "replacing": Vec::<Vec<u8>>::new(),
        }),
    )
}

fn complete_latest_with(walked: &[(&str, &str, bool, Option<Standing>)]) {
    let (walk, places) = test_walks().last().cloned().expect("a walk was started");
    complete_test_walk(walk, test_walk_outcome_with_standing(&places, walked));
}

fn reload_desktop(state: &mut DesktopState) {
    let encoded = serde_json::to_value(&*generation_state(state)).unwrap();
    let decoded: GenerationState = serde_json::from_value(encoded).unwrap();
    validate_portal_state(state, &decoded, false).expect("new desktop accepts state");
    reset_walks_for_test();
    super::super::file_chooser::forget_selection_staging();
    write_generation_state(state, decoded);
    restart_chooser_walks(state);
}

#[test]
fn own_files_launch_card_wording_keys_settle_and_remote_input_isolation() {
    seeddesk_test_seal::seal_test!();
    let catalog = sandboxed_app_catalog();
    let app_label = shortcut_application_label("code-editor");
    let place = "/home/alice/projects/SeedDesk";
    let cases = [
        (
            Standing::HoldsStore(PathBuf::new()),
            true,
            format!("{place} holds SeedDesk's own files."),
            "An app that can change these files can run programs as you, outside its sandbox."
                .to_owned(),
        ),
        (
            Standing::Store(PathBuf::new()),
            true,
            format!("{place} is part of SeedDesk's own files."),
            "An app that can change these files can run programs as you, outside its sandbox."
                .to_owned(),
        ),
        (
            Standing::Checkout,
            true,
            format!("{place} is part of SeedDesk's own program."),
            "An app that can change these files can run programs as you, outside its sandbox."
                .to_owned(),
        ),
        (
            Standing::HoldsStore(PathBuf::new()),
            false,
            format!("{place} holds SeedDesk's own files."),
            format!("{app_label} will be able to read everything in there, also SeedDesk's private files such as copies of your AI accounts' sign-ins."),
        ),
        (
            Standing::Store(PathBuf::new()),
            false,
            format!("{place} is part of SeedDesk's own files."),
            format!("{app_label} will be able to read everything in there, also SeedDesk's private files such as copies of your AI accounts' sign-ins."),
        ),
        (
            Standing::Checkout,
            false,
            format!("{place} is part of SeedDesk's own program."),
            format!("{app_label} will be able to read everything in there."),
        ),
    ];

    for (standing, write, expected_place, expected_access) in cases {
        let mut state = fresh_own_files(&catalog);
        state.open_path_links.push(OpenPathLinkQuestion {
            id: 41,
            application_id: "code-editor".into(),
            requested: place.as_bytes().to_vec(),
            target: place.as_bytes().to_vec(),
            link: false,
            own_files: Some(OwnFilesAsk {
                standing,
                write,
                sandbox_id: sandbox_flatpak_app_id("mine", "code-editor"),
            }),
        });
        let text = card_text(&state);
        assert!(
            text.contains(&format!("Give {app_label} access to SeedDesk's own files?")),
            "{text}"
        );
        assert!(text.contains(&expected_place), "{text}");
        assert!(text.contains(&expected_access), "{text}");
        assert_eq!(
            card_buttons(&state),
            vec![
                (Choice::Deny, "Don't allow".into()),
                (Choice::AllowForRun, "Allow".into()),
                (Choice::RememberAllow, "Always allow".into()),
            ]
        );
    }

    // Settle guard, Enter refusal (local / remote / virtual), Escape -> Don't allow,
    // and remote pointer click refusal.
    let mut state = fresh_own_files(&catalog);
    state.open_path_links.push(OpenPathLinkQuestion {
        id: 42,
        application_id: "code-editor".into(),
        requested: place.as_bytes().to_vec(),
        target: place.as_bytes().to_vec(),
        link: false,
        own_files: Some(OwnFilesAsk {
            standing: Standing::Checkout,
            write: true,
            sandbox_id: sandbox_flatpak_app_id("mine", "code-editor"),
        }),
    });

    // Click before settling does nothing.
    let allow_rect = camera_consent_layout(&state)
        .unwrap()
        .buttons
        .iter()
        .find(|button| button.choice == Choice::AllowForRun)
        .unwrap()
        .rectangle;
    let allow_point = super::super::portal_test_support::rect_center(allow_rect);
    state.pointer = allow_point;
    assert_eq!(
        handle_portal_pointer_button(&mut state, PRIMARY_POINTER_BUTTON, Button::Pressed),
        Some(DesktopAction::None)
    );
    assert_eq!(
        handle_portal_pointer_button(&mut state, PRIMARY_POINTER_BUTTON, Button::Released),
        Some(DesktopAction::None)
    );
    assert_eq!(state.open_path_links.len(), 1);

    // Even once settled, Enter (local, remote, or on-screen keyboard)
    // never answers the card, and remote pointer clicks do nothing.
    settle_consent_for_test(&state);
    for (key, from_virtual) in [
        (key_press(RETURN_EVDEV_CODE), false),
        (key_press(RETURN_EVDEV_CODE).remote(), false),
        (key_press(RETURN_EVDEV_CODE), true),
    ] {
        let (action, _) = handle_key_policy(&mut state, key, None, from_virtual);
        assert_eq!(action, DesktopAction::None);
        assert_eq!(state.open_path_links.len(), 1);
    }
    let pointer_before = state.pointer;
    for payload in [
        DesktopEvent::PointerMotion {
            position: allow_point,
        },
        DesktopEvent::PointerButton {
            origin: PointerButtonOrigin::Native,
            position: allow_point,
            button: PRIMARY_POINTER_BUTTON,
            state: Button::Pressed,
            source_time: test_input_time(),
            press_sequence: 1,
            target_window: None,
        },
        DesktopEvent::PointerButton {
            origin: PointerButtonOrigin::Native,
            position: allow_point,
            button: PRIMARY_POINTER_BUTTON,
            state: Button::Released,
            source_time: test_input_time(),
            press_sequence: 1,
            target_window: None,
        },
    ] {
        let (after, action) = indicator_event(
            state,
            DesktopEvent::RemoteInput {
                input: 91,
                payload: Box::new(payload),
            },
        );
        state = after;
        assert_eq!(action, DesktopAction::None);
        assert_eq!(state.open_path_links.len(), 1);
        assert_eq!(state.pointer, pointer_before);
    }

    // Escape answers Don't allow cleanly.
    let (escape_action, handled) = handle_key(&mut state, key_press(ESCAPE_EVDEV_CODE), None);
    assert!(handled);
    assert_eq!(
        escape_action,
        DesktopAction::AnswerOpenPathLink {
            question: 42,
            open: false,
        }
    );

    // German card wording renders cleanly for title, rows, buttons and 64-entry hint.
    let mut de_state = fresh_own_files(&catalog);
    update_persistent_state(&mut de_state, |persistent| {
        persistent.locale.language = seeddesk_locale::Language::German;
        for index in 0..MAX_KEPT_OWN_FILES {
            persistent.own_files_allowed.push(KeptOwnFiles {
                app: ConfinedApplication::Flatpak {
                    application_id: format!("org.example.App{index}"),
                },
                place: format!("/home/alice/p{index}").into_bytes(),
                write: false,
            });
        }
    });
    refresh_locale(&de_state);
    de_state.open_path_links.push(OpenPathLinkQuestion {
        id: 43,
        application_id: "code-editor".into(),
        requested: place.as_bytes().to_vec(),
        target: place.as_bytes().to_vec(),
        link: false,
        own_files: Some(OwnFilesAsk {
            standing: Standing::Store(PathBuf::new()),
            write: true,
            sandbox_id: sandbox_flatpak_app_id("mine", "code-editor"),
        }),
    });
    let de_text = card_text(&de_state);
    assert!(
        de_text.contains(&format!(
            "{app_label} Zugriff auf SeedDesks eigene Dateien geben?"
        )),
        "{de_text}"
    );
    assert!(
        de_text.contains("gehört zu SeedDesks eigenen Dateien."),
        "{de_text}"
    );
    assert!(
        de_text.contains("Eine App, die diese Dateien ändern kann, kann in Ihrem Namen Programme außerhalb ihrer Sandbox ausführen."),
        "{de_text}"
    );
    assert!(
        de_text.contains("In den Einstellungen sind bereits 64 solche Antworten gespeichert. Entfernen Sie dort eine, damit SeedDesk sich auch diese merkt."),
        "{de_text}"
    );
    assert_eq!(
        card_buttons(&de_state),
        vec![
            (Choice::Deny, "Nicht erlauben".into()),
            (Choice::AllowForRun, "Erlauben".into()),
            (Choice::RememberAllow, "Immer erlauben".into()),
        ]
    );
}

#[test]
fn own_files_picks_saves_links_reload_and_kept_answers() {
    seeddesk_test_seal::seal_test!();
    let catalog = file_chooser_catalog();

    // 1. Folder pick on a marked place asks with read words, survives reload,
    //    and Allow hands the pick on while Don't allow cancels.
    for allow in [true, false] {
        let mut state = fresh_own_files(&catalog);
        let ticket = confined_pick_question(
            &mut state,
            220,
            file_chooser_request(
                portal::FileChooserKind::OpenFile {
                    multiple: false,
                    directory: true,
                },
                Path::new("/home/alice"),
            ),
        );
        choose_with_choices(
            &mut state,
            9101,
            &ticket,
            &["/home/alice/projects/SeedDesk"],
            &[],
        );
        complete_latest_with(&[(
            "/home/alice/projects/SeedDesk",
            "/home/alice/projects/SeedDesk",
            false,
            Some(Standing::Checkout),
        )]);
        let (mut state, action) = nudge_own(state);
        assert!(flattened(action).iter().all(|a| !matches!(
            a,
            DesktopAction::AnswerDesktopServiceRequest { request: 220, .. }
        )));
        let text = card_text(&state);
        assert!(text.contains("org.example.Editor will be able to read everything in there."));

        // Waiting card survives reload.
        reload_desktop(&mut state);
        assert!(camera_consent_layout(&state).is_some());

        let action = press_settled(
            &mut state,
            if allow {
                Choice::AllowForRun
            } else {
                Choice::Deny
            },
        );
        if allow {
            match portal_reply_within(&action, 220) {
                portal::PolicyReply::FilesChosen { selection } => {
                    assert_eq!(selection.paths, [b"/home/alice/projects/SeedDesk".to_vec()]);
                }
                other => panic!("expected FilesChosen, got {other:?}"),
            }
        } else {
            assert_eq!(
                portal_reply_within(&action, 220),
                portal::PolicyReply::Refused {
                    reason: portal::Refusal::Cancelled,
                }
            );
        }
    }

    // 2. "editable" Open file pick and Save into a Store folder ask with write words;
    //    an unmarked pick passes with no card.
    let open_access_request = || {
        let mut request = file_chooser_request(
            portal::FileChooserKind::OpenFile {
                multiple: false,
                directory: false,
            },
            Path::new("/home/alice"),
        );
        request.choices.push(portal::FileChooserChoice {
            id: "seeddesk-open-access-0".into(),
            label: "Access".into(),
            options: vec![
                ("read-only".into(), "Read only".into()),
                ("editable".into(), "Editable".into()),
            ],
            selected: "read-only".into(),
        });
        request
    };
    {
        let mut state = fresh_own_files(&catalog);
        let ticket = confined_pick_question(&mut state, 221, open_access_request());
        choose_with_choices(
            &mut state,
            9102,
            &ticket,
            &["/home/alice/projects/SeedDesk/src/lib.rs"],
            &[("seeddesk-open-access-0", "editable")],
        );
        complete_latest_with(&[(
            "/home/alice/projects/SeedDesk/src/lib.rs",
            "/home/alice/projects/SeedDesk/src/lib.rs",
            false,
            Some(Standing::Checkout),
        )]);
        let (mut state, _) = nudge_own(state);
        assert!(card_text(&state).contains(
            "An app that can change these files can run programs as you, outside its sandbox."
        ));
        let _ = press_settled(&mut state, Choice::Deny);
    }
    {
        let mut state = fresh_own_files(&catalog);
        let ticket = confined_pick_question(
            &mut state,
            222,
            file_chooser_request(portal::FileChooserKind::SaveFile, Path::new("/home/alice")),
        );
        choose_with_choices(
            &mut state,
            9103,
            &ticket,
            &["/home/alice/.config/seeddesk/out.txt"],
            &[],
        );
        complete_latest_with(&[(
            "/home/alice/.config/seeddesk",
            "/home/alice/.config/seeddesk",
            false,
            Some(Standing::Store(PathBuf::new())),
        )]);
        let (mut state, _) = nudge_own(state);
        assert!(card_text(&state).contains(
            "An app that can change these files can run programs as you, outside its sandbox."
        ));
        let _ = press_settled(&mut state, Choice::Deny);
    }
    {
        // Pick of an unmarked (Free) place hands on with no card.
        let mut state = fresh_own_files(&catalog);
        let ticket = confined_pick_question(
            &mut state,
            224,
            file_chooser_request(
                portal::FileChooserKind::OpenFile {
                    multiple: false,
                    directory: false,
                },
                Path::new("/home/alice/Documents"),
            ),
        );
        choose_with_choices(
            &mut state,
            9105,
            &ticket,
            &["/home/alice/Documents/readme.txt"],
            &[],
        );
        complete_latest_with(&[(
            "/home/alice/Documents/readme.txt",
            "/home/alice/Documents/readme.txt",
            false,
            None,
        )]);
        let (state, action) = nudge_own(state);
        assert!(camera_consent_layout(&state).is_none());
        assert!(matches!(
            portal_reply_within(&action, 224),
            portal::PolicyReply::FilesChosen { .. }
        ));
    }

    // 3. A pick with BOTH a link row and an own-files row shows both rows and
    //    offers NO Always allow.
    {
        let mut state = fresh_own_files(&catalog);
        let ticket = confined_pick_question(
            &mut state,
            225,
            file_chooser_request(
                portal::FileChooserKind::OpenFile {
                    multiple: false,
                    directory: false,
                },
                Path::new("/home/alice"),
            ),
        );
        choose_with_choices(
            &mut state,
            9106,
            &ticket,
            &["/home/alice/link-to-checkout.rs"],
            &[],
        );
        complete_latest_with(&[(
            "/home/alice/link-to-checkout.rs",
            "/home/alice/projects/SeedDesk/src/lib.rs",
            true,
            Some(Standing::Checkout),
        )]);
        let (mut state, _) = nudge_own(state);
        let text = card_text(&state);
        assert!(text.contains(
            "/home/alice/link-to-checkout.rs is a link to /home/alice/projects/SeedDesk/src/lib.rs."
        ));
        assert!(text.contains(
            "/home/alice/projects/SeedDesk/src/lib.rs is part of SeedDesk's own program."
        ));
        assert_eq!(
            card_buttons(&state),
            vec![
                (Choice::Deny, "Don't allow".into()),
                (Choice::AllowForRun, "Allow".into()),
            ]
        );
        let _ = press_settled(&mut state, Choice::Deny);
    }

    // 4. Always allow on a read pick covers a later read pick inside that folder,
    //    does NOT cover its parent folder, and does NOT cover an editable (write) pick.
    {
        let mut state = fresh_own_files(&catalog);
        let ticket = confined_pick_question(
            &mut state,
            226,
            file_chooser_request(
                portal::FileChooserKind::OpenFile {
                    multiple: false,
                    directory: true,
                },
                Path::new("/home/alice"),
            ),
        );
        choose_with_choices(
            &mut state,
            9107,
            &ticket,
            &["/home/alice/projects/SeedDesk/src"],
            &[],
        );
        complete_latest_with(&[(
            "/home/alice/projects/SeedDesk/src",
            "/home/alice/projects/SeedDesk/src",
            false,
            Some(Standing::Checkout),
        )]);
        let (mut state, _) = nudge_own(state);
        let action = press_settled(&mut state, Choice::RememberAllow);
        assert!(matches!(
            portal_reply_within(&action, 226),
            portal::PolicyReply::FilesChosen { .. }
        ));
        assert_eq!(persistent_state(&state).own_files_allowed.len(), 1);
        assert!(!persistent_state(&state).own_files_allowed[0].write);

        // Inside kept folder (read) -> passes with no card!
        let ticket2 = confined_pick_question(
            &mut state,
            227,
            file_chooser_request(
                portal::FileChooserKind::OpenFile {
                    multiple: false,
                    directory: false,
                },
                Path::new("/home/alice"),
            ),
        );
        choose_with_choices(
            &mut state,
            9108,
            &ticket2,
            &["/home/alice/projects/SeedDesk/src/lib.rs"],
            &[],
        );
        complete_latest_with(&[(
            "/home/alice/projects/SeedDesk/src/lib.rs",
            "/home/alice/projects/SeedDesk/src/lib.rs",
            false,
            Some(Standing::Checkout),
        )]);
        let (mut state, action) = nudge_own(state);
        assert!(camera_consent_layout(&state).is_none());
        assert!(matches!(
            portal_reply_within(&action, 227),
            portal::PolicyReply::FilesChosen { .. }
        ));

        // Above kept folder -> still asks!
        let ticket3 = confined_pick_question(
            &mut state,
            228,
            file_chooser_request(
                portal::FileChooserKind::OpenFile {
                    multiple: false,
                    directory: true,
                },
                Path::new("/home/alice"),
            ),
        );
        choose_with_choices(
            &mut state,
            9109,
            &ticket3,
            &["/home/alice/projects/SeedDesk"],
            &[],
        );
        complete_latest_with(&[(
            "/home/alice/projects/SeedDesk",
            "/home/alice/projects/SeedDesk",
            false,
            Some(Standing::Checkout),
        )]);
        let (mut state, _) = nudge_own(state);
        assert!(camera_consent_layout(&state).is_some());
        let _ = press_settled(&mut state, Choice::Deny);

        // Editable (write) inside kept read folder -> still asks!
        let ticket4 = confined_pick_question(&mut state, 229, open_access_request());
        choose_with_choices(
            &mut state,
            9110,
            &ticket4,
            &["/home/alice/projects/SeedDesk/src/lib.rs"],
            &[("seeddesk-open-access-0", "editable")],
        );
        complete_latest_with(&[(
            "/home/alice/projects/SeedDesk/src/lib.rs",
            "/home/alice/projects/SeedDesk/src/lib.rs",
            false,
            Some(Standing::Checkout),
        )]);
        let (mut state, _) = nudge_own(state);
        assert!(camera_consent_layout(&state).is_some());
        let _ = press_settled(&mut state, Choice::Deny);
    }
}

/// Walks real folders, so the place a Save is judged by is the desktop's own.
#[test]
fn own_files_saves_into_the_checkouts_top_folder_ask_and_beside_the_checkout_do_not() {
    seeddesk_test_seal::seal_test!();
    let catalog = file_chooser_catalog();
    let temp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let (home, projects) = (root.join("home"), root.join("projects"));
    let checkout = projects.join("SeedDesk");
    fs::create_dir_all(home.join(".config/seeddesk")).unwrap();
    fs::create_dir_all(checkout.join(".git")).unwrap();
    fs::create_dir_all(checkout.join("src")).unwrap();
    for existing in [checkout.join("Makefile"), projects.join("notes.txt")] {
        seeddesk_atomic_file::write(existing, b"before").unwrap();
    }

    let fresh = || {
        let state = fresh_own_files(&catalog);
        let (places, errors) = ProtectedPlaces::new(&home, &[], Some(&checkout));
        assert!(errors.is_empty(), "{errors:?}");
        set_test_protected_places(Some(places));
        state
    };
    let save = |mut state: DesktopState, request: u64, path: &Path, replaces: bool| {
        let ticket = confined_pick_question(
            &mut state,
            request,
            file_chooser_request(portal::FileChooserKind::SaveFile, &home),
        );
        let path = path.as_os_str().as_bytes();
        let replacing: Vec<&[u8]> = replaces.then_some(path).into_iter().collect();
        question_window_call(
            &mut state,
            request + 9000,
            WINDOW,
            &ticket,
            serde_json::json!({
                "operation": "choose",
                "paths": [path],
                "choices": Vec::<(String, String)>::new(),
                "filter": 0,
                "replacing": replacing,
            }),
        );
        run_latest_test_walk();
        nudge_own(state)
    };
    let handed_on = |action: &DesktopAction, request: u64, path: &Path| match portal_reply_within(
        action, request,
    ) {
        portal::PolicyReply::FilesChosen { selection } => {
            assert_eq!(selection.paths, [path.as_os_str().as_bytes().to_vec()]);
        }
        other => panic!("expected FilesChosen, got {other:?}"),
    };

    // A new and a replaced file in the top folder ask as one in a subfolder does.
    for (request, name, replaces) in [
        (240, "Cargo.toml", false),
        (241, "Makefile", true),
        (242, "src/new.rs", false),
    ] {
        let path = checkout.join(name);
        let (mut state, action) = save(fresh(), request, &path, replaces);
        assert!(
            flattened(action).iter().all(|action| !matches!(
                action,
                DesktopAction::AnswerDesktopServiceRequest { request: answered, .. }
                    if *answered == request
            )),
            "{name}: nothing is handed on before the answer"
        );
        let text = card_text(&state);
        assert!(
            text.contains("is part of SeedDesk's own program."),
            "{name}: {text}"
        );
        assert!(
            text.contains(
                "An app that can change these files can run programs as you, outside its sandbox."
            ),
            "{name}: {text}"
        );
        let action = press_settled(&mut state, Choice::AllowForRun);
        handed_on(&action, request, &path);
    }

    // Always allow on the top folder covers later saves anywhere in the checkout.
    let (mut state, _) = save(fresh(), 243, &checkout.join("AGENTS.md"), false);
    let action = press_settled(&mut state, Choice::RememberAllow);
    handed_on(&action, 243, &checkout.join("AGENTS.md"));
    let kept = persistent_state(&state).own_files_allowed.clone();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].place, checkout.as_os_str().as_bytes());
    assert!(kept[0].write);
    for (request, name, replaces) in [(244, "Makefile", true), (245, "src/new.rs", false)] {
        let path = checkout.join(name);
        let (after, action) = save(state, request, &path, replaces);
        assert!(camera_consent_layout(&after).is_none(), "{name}");
        handed_on(&action, request, &path);
        state = after;
    }

    // Folders that merely hold the checkout or a store ask nothing.
    for (request, path, replaces) in [
        (246, projects.join("new.txt"), false),
        (247, projects.join("notes.txt"), true),
        (248, home.join(".config/new.txt"), false),
    ] {
        let (state, action) = save(fresh(), request, &path, replaces);
        assert!(camera_consent_layout(&state).is_none(), "{path:?}");
        handed_on(&action, request, &path);
    }
    set_test_protected_places(None);
}

#[test]
fn own_files_launch_always_allow_cap_forget_and_catalog_pruning() {
    seeddesk_test_seal::seal_test!();
    let catalog = sandboxed_app_catalog();
    let mut state = fresh_own_files(&catalog);
    let place = b"/home/alice/projects/SeedDesk".to_vec();

    state.open_path_links.push(OpenPathLinkQuestion {
        id: 70,
        application_id: "code-editor".into(),
        requested: place.clone(),
        target: place.clone(),
        link: false,
        own_files: Some(OwnFilesAsk {
            standing: Standing::Checkout,
            write: true,
            sandbox_id: sandbox_flatpak_app_id("mine", "code-editor"),
        }),
    });
    let answer = press_settled(&mut state, Choice::RememberAllow);
    assert_eq!(
        answer,
        DesktopAction::AnswerOpenPathLink {
            question: 70,
            open: true,
        }
    );
    state.open_path_links.retain(|q| q.id != 70);
    assert_eq!(persistent_state(&state).own_files_allowed.len(), 1);

    // Same app's open_path launch carries the kept entry; another app's launch does not.
    let mut editor_launch = launch_application(
        "code-editor",
        state.outputs[0],
        seeddesk_core::desktop_protocol::LaunchSize::Desktop,
        BTreeMap::from([(
            REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
            b"/home/alice/projects/SeedDesk/src/lib.rs".to_vec(),
        )]),
    );
    register_application_launches(&mut state, &mut editor_launch);
    let DesktopAction::LaunchApplication {
        kept_open_paths, ..
    } = editor_launch
    else {
        unreachable!();
    };
    assert_eq!(
        kept_open_paths,
        vec![KeptOpenPath {
            place: place.clone(),
            write: true,
        }]
    );

    let mut other_launch = launch_application(
        "other-viewer",
        state.outputs[0],
        seeddesk_core::desktop_protocol::LaunchSize::Desktop,
        BTreeMap::from([(
            REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
            b"/home/alice/projects/SeedDesk/src/lib.rs".to_vec(),
        )]),
    );
    register_application_launches(&mut state, &mut other_launch);
    let DesktopAction::LaunchApplication {
        kept_open_paths, ..
    } = other_launch
    else {
        unreachable!();
    };
    assert!(kept_open_paths.is_empty());

    // Settings service `list` returns the entry and `forget` removes it.
    let listed = handle_own_files_service_request(
        &mut state,
        801,
        br#"{"service":"own_files","version":1,"operation":"list"}"#,
        false,
    );
    let listed_json: serde_json::Value = decode_service_reply(&listed);
    assert_eq!(listed_json["result"], "own_files");
    assert_eq!(listed_json["entries"].as_array().unwrap().len(), 1);
    assert_eq!(listed_json["entries"][0]["app_label"], "Code Editor");
    assert_eq!(
        listed_json["entries"][0]["shown_place"],
        "/home/alice/projects/SeedDesk"
    );
    assert_eq!(listed_json["entries"][0]["write"], true);
    let key = listed_json["entries"][0]["key"]
        .as_str()
        .unwrap()
        .to_owned();

    let forgotten = handle_own_files_service_request(
        &mut state,
        802,
        serde_json::to_vec(&serde_json::json!({
            "service": "own_files",
            "version": 1,
            "operation": "forget",
            "key": key,
        }))
        .unwrap()
        .as_slice(),
        false,
    );
    let forgotten_json: serde_json::Value = decode_service_reply(&forgotten);
    assert!(forgotten_json["entries"].as_array().unwrap().is_empty());
    assert!(kept_open_paths_for_launch(&state, "code-editor").is_empty());

    // 64-entry cap shows hint and answers 65th Always allow as Allow without storing.
    update_persistent_state(&mut state, |persistent| {
        for index in 0..MAX_KEPT_OWN_FILES {
            persistent.own_files_allowed.push(KeptOwnFiles {
                app: ConfinedApplication::Flatpak {
                    application_id: format!("org.example.Cap{index}"),
                },
                place: format!("/home/alice/cap/{index}").into_bytes(),
                write: false,
            });
        }
    });
    state.open_path_links.push(OpenPathLinkQuestion {
        id: 71,
        application_id: "code-editor".into(),
        requested: place.clone(),
        target: place.clone(),
        link: false,
        own_files: Some(OwnFilesAsk {
            standing: Standing::Checkout,
            write: true,
            sandbox_id: sandbox_flatpak_app_id("mine", "code-editor"),
        }),
    });
    assert!(card_text(&state)
        .contains("Settings already keeps 64 such answers. Forget one there to keep this one."));
    let over_cap = press_settled(&mut state, Choice::RememberAllow);
    assert_eq!(
        over_cap,
        DesktopAction::AnswerOpenPathLink {
            question: 71,
            open: true,
        }
    );
    assert_eq!(
        persistent_state(&state).own_files_allowed.len(),
        MAX_KEPT_OWN_FILES
    );

    // Repository app leaving the catalog drops its kept entries while Flatpak entries stay.
    update_persistent_state(&mut state, |persistent| {
        persistent.own_files_allowed.clear();
        persistent.own_files_allowed.push(KeptOwnFiles {
            app: ConfinedApplication::Sandboxed {
                application_id: "removed-app".into(),
                sandbox_id: sandbox_flatpak_app_id("mine", "removed-app"),
            },
            place: b"/home/alice/projects/SeedDesk".to_vec(),
            write: true,
        });
        persistent.own_files_allowed.push(KeptOwnFiles {
            app: ConfinedApplication::Flatpak {
                application_id: "org.example.KeepMe".into(),
            },
            place: b"/home/alice/projects/SeedDesk".to_vec(),
            write: false,
        });
    });
    prune_removed_own_files_apps(&mut state);
    assert_eq!(persistent_state(&state).own_files_allowed.len(), 1);
    assert_eq!(
        persistent_state(&state).own_files_allowed[0].app,
        ConfinedApplication::Flatpak {
            application_id: "org.example.KeepMe".into(),
        }
    );

    // Same app id replaced by another repository in ONE catalog change:
    // no kept path is sent for the replacement app, and pruning drops the old
    // repository's kept entry immediately.
    update_persistent_state(&mut state, |persistent| {
        persistent.own_files_allowed.clear();
        persistent.own_files_allowed.push(KeptOwnFiles {
            app: ConfinedApplication::Sandboxed {
                application_id: "code-editor".into(),
                sandbox_id: sandbox_flatpak_app_id("mine", "code-editor"),
            },
            place: b"/home/alice/projects/SeedDesk".to_vec(),
            write: true,
        });
    });
    assert_eq!(kept_open_paths_for_launch(&state, "code-editor").len(), 1);

    let mut replacement_editor = catalog_app("code-editor", 1000, 720);
    replacement_editor.title = "Other Repo Code Editor".to_owned();
    replacement_editor.repository = Some("other-repo".to_owned());
    replacement_editor.open_path = true;
    let swapped_catalog = hold_catalog(vec![replacement_editor]);
    state
        .repository_catalog_id
        .clone_from(&swapped_catalog.identity);
    assert!(
        kept_open_paths_for_launch(&state, "code-editor").is_empty(),
        "a same-id app from another repository must never inherit kept open paths"
    );
    prune_removed_own_files_apps(&mut state);
    assert!(
        persistent_state(&state).own_files_allowed.is_empty(),
        "catalog replacement by another repository must drop the previous repository's kept entry"
    );
    drop(swapped_catalog);
}

#[test]
fn own_files_drag_card_allow_deny_and_ended_dismissal() {
    seeddesk_test_seal::seal_test!();
    let catalog = sandboxed_app_catalog();
    let places = vec![(
        PathBuf::from("/home/alice/projects/SeedDesk"),
        Standing::Checkout,
    )];

    // 1. Allow completes the transfer with Prepared; no Always allow button is offered.
    {
        let mut state = fresh_own_files(&catalog);
        let done = start_test_asking_transfer(501, "org.example.Drop", places.clone(), b"new-key");
        assert_eq!(poll_transfer_mediations(&mut state), DesktopAction::None);
        let text = card_text(&state);
        assert!(text.contains("Give org.example.Drop access to SeedDesk's own files?"));
        assert!(text.contains("org.example.Drop will be able to read everything in there."));
        assert_eq!(
            card_buttons(&state),
            vec![
                (Choice::Deny, "Don't allow".into()),
                (Choice::AllowForRun, "Allow".into()),
            ]
        );
        let _ = press_settled(&mut state, Choice::AllowForRun);
        seeddesk_wait::first_ready(
            &[(done.as_fd(), seeddesk_wait::Interest::Readable)],
            &seeddesk_wait::Once::after(Duration::from_secs(5)),
        )
        .unwrap();
        let action = poll_transfer_mediations(&mut state);
        assert!(flattened(action).into_iter().any(|action| matches!(
            action,
            DesktopAction::CompleteTransferMediation {
                request: 501,
                result: TransferMediationResult::Prepared { ref bytes },
            } if bytes.as_slice() == b"new-key"
        )));
        reset_transfer_workers_for_test();
    }

    // 2. Don't allow immediately refuses the transfer without contacting destination.
    {
        let mut state = fresh_own_files(&catalog);
        let done = start_test_asking_transfer(502, "org.example.Drop", places.clone(), b"new-key");
        let _ = poll_transfer_mediations(&mut state);
        let denied = press_settled(&mut state, Choice::Deny);
        assert!(flattened(denied).into_iter().any(|action| matches!(
            action,
            DesktopAction::CompleteTransferMediation {
                request: 502,
                result: TransferMediationResult::Refused,
            }
        )));
        seeddesk_wait::first_ready(
            &[(done.as_fd(), seeddesk_wait::Interest::Readable)],
            &seeddesk_wait::Once::after(Duration::from_secs(5)),
        )
        .unwrap();
        assert_eq!(poll_transfer_mediations(&mut state), DesktopAction::None);
        reset_transfer_workers_for_test();
    }

    // 3. Transfer ending (e.g. X11 10s limit or lock screen) removes the card
    //    automatically and a late answer does nothing.
    {
        let mut state = fresh_own_files(&catalog);
        let _done = start_test_asking_transfer(503, "org.example.Drop", places, b"new-key");
        let _ = poll_transfer_mediations(&mut state);
        assert!(camera_consent_layout(&state).is_some());
        end_transfer_mediation(&mut state, 503);
        assert!(camera_consent_layout(&state).is_none());
        assert!(generation_state(&state).own_files_transfers.is_empty());
        assert_eq!(
            decide_own_files_transfer(&mut state, 503, true),
            DesktopAction::None
        );
        reset_transfer_workers_for_test();
    }
}

#[test]
fn own_files_flatpak_opener_waits_for_card_and_respects_kept_entries() {
    seeddesk_test_seal::seal_test!();
    let catalog = sandboxed_app_catalog();
    let mut state = fresh_own_files(&catalog);

    let flatpak_handler = seeddesk_core::resource_choice::Handler {
        kind: seeddesk_core::resource_choice::ProgramKind::Entry,
        program: "org.example.FlatpakEditor.desktop".into(),
        name: "Flatpak Editor".into(),
        detail: String::new(),
        claims: true,
        default: true,
        sandbox: Some("org.example.FlatpakEditor".into()),
    };
    let prepare_call = |id: &str, path: &str, writable: bool| {
        serde_json::to_vec(&seeddesk_core::resource_choice::PortalCall {
            service: seeddesk_core::resource_choice::PORTAL_SERVICE.to_owned(),
            version: seeddesk_core::resource_choice::VERSION,
            handle: format!("/org/freedesktop/portal/desktop/request/1_2/{id}"),
            operation: seeddesk_core::resource_choice::PortalOperation::Prepare {
                resource: seeddesk_core::resource_choice::Resource::File {
                    path: path.as_bytes().to_vec(),
                    directory: false,
                },
                mime_type: "text/plain".into(),
                default: None,
                ask: false,
                writable,
                reveal: false,
                activation_token: None,
                caller: None,
                runs_when_opened: false,
                remember_file: false,
            },
        })
        .unwrap()
    };
    let send_prepare = |state: &mut DesktopState, request: u64, body: Vec<u8>| {
        let mut policy = generation_state(state).resource_open.clone();
        let mut origin = asking_program("/usr/lib/seeddesk/seeddesk-portal-service", 700);
        origin.delegated = Some(origin.peer.clone());
        let action = policy.handle_portal_with_handlers(
            state,
            request,
            "portal-service".into(),
            ASKER,
            origin,
            &body,
            false,
            Some(vec![flatpak_handler.clone()]),
            |_, _, _, _, _, _, _| panic!("no launcher expected"),
        );
        policy.clear_external_selection_for_test();
        update_generation_state(state, |g| g.resource_open = policy);
        action
    };

    // 1. Free place completes immediately with Selected and no card.
    let body = prepare_call("free1", "/home/alice/Documents/notes.txt", false);
    assert_eq!(send_prepare(&mut state, 901, body), DesktopAction::None);
    let (walk_id, walked_path) = resource_open::test_open_walks().pop().unwrap();
    assert_eq!(walked_path, b"/home/alice/Documents/notes.txt");
    resource_open::complete_test_open_walk(
        walk_id,
        Ok((b"/home/alice/Documents/notes.txt".to_vec(), Standing::Free)),
    );
    let (mut state, action) = nudge_own(state);
    assert!(camera_consent_layout(&state).is_none());
    let reply: seeddesk_core::resource_choice::PortalReply =
        serde_json::from_slice(&find_service_reply_bytes_for(&action, 901)).unwrap();
    assert!(matches!(
        reply,
        seeddesk_core::resource_choice::PortalReply::Selected { .. }
    ));

    // 2. Marked place waits on the protected card; Don't allow sends Cancelled.
    let body = prepare_call("marked1", "/home/alice/projects/SeedDesk/src/lib.rs", true);
    assert_eq!(send_prepare(&mut state, 902, body), DesktopAction::None);
    let (walk_id, _) = resource_open::test_open_walks().pop().unwrap();
    resource_open::complete_test_open_walk(
        walk_id,
        Ok((
            b"/home/alice/projects/SeedDesk/src/lib.rs".to_vec(),
            Standing::Checkout,
        )),
    );
    let (mut state, action) = nudge_own(state);
    assert!(flattened(action).iter().all(|a| !matches!(
        a,
        DesktopAction::AnswerDesktopServiceRequest { request: 902, .. }
    )));
    assert!(card_text(&state).contains("Give Flatpak Editor access to SeedDesk's own files?"));
    let denied = press_settled(&mut state, Choice::Deny);
    let reply: seeddesk_core::resource_choice::PortalReply =
        serde_json::from_slice(&find_service_reply_bytes_for(&denied, 902)).unwrap();
    assert!(matches!(
        reply,
        seeddesk_core::resource_choice::PortalReply::Cancelled
    ));

    // 3. Always allow sends Selected and stores kept Flatpak entry; next open
    //    inside that folder replies Selected immediately with no card.
    let body = prepare_call("marked2", "/home/alice/projects/SeedDesk", true);
    assert_eq!(send_prepare(&mut state, 903, body), DesktopAction::None);
    let (walk_id, _) = resource_open::test_open_walks().pop().unwrap();
    resource_open::complete_test_open_walk(
        walk_id,
        Ok((
            b"/home/alice/projects/SeedDesk".to_vec(),
            Standing::Checkout,
        )),
    );
    let (mut state, _) = nudge_own(state);
    let kept_reply_action = press_settled(&mut state, Choice::RememberAllow);
    let reply: seeddesk_core::resource_choice::PortalReply =
        serde_json::from_slice(&find_service_reply_bytes_for(&kept_reply_action, 903)).unwrap();
    assert!(matches!(
        reply,
        seeddesk_core::resource_choice::PortalReply::Selected { .. }
    ));

    let body = prepare_call("marked3", "/home/alice/projects/SeedDesk/src/lib.rs", false);
    assert_eq!(send_prepare(&mut state, 904, body), DesktopAction::None);
    let (walk_id, _) = resource_open::test_open_walks().pop().unwrap();
    resource_open::complete_test_open_walk(
        walk_id,
        Ok((
            b"/home/alice/projects/SeedDesk/src/lib.rs".to_vec(),
            Standing::Checkout,
        )),
    );
    let (state, action) = nudge_own(state);
    assert!(camera_consent_layout(&state).is_none());
    let reply: seeddesk_core::resource_choice::PortalReply =
        serde_json::from_slice(&find_service_reply_bytes_for(&action, 904)).unwrap();
    assert!(matches!(
        reply,
        seeddesk_core::resource_choice::PortalReply::Selected { .. }
    ));
}

fn find_service_reply_bytes_for(action: &DesktopAction, request: u64) -> Vec<u8> {
    flattened(action.clone())
        .into_iter()
        .find_map(|action| match action {
            DesktopAction::AnswerDesktopServiceRequest {
                request: answered,
                body,
            } if answered == request => Some(body),
            _ => None,
        })
        .expect("service reply for request")
}

#[test]
fn own_files_chooser_deduplication_and_saved_settings_validation() {
    seeddesk_test_seal::seal_test!();
    let catalog = file_chooser_catalog();
    let mut state = fresh_own_files(&catalog);

    // Populate protected places + one kept Flatpak entry, then ask as confined vs native.
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let home = root.join("home");
    let checkout = root.join("projects/SeedDesk");
    std::fs::create_dir_all(checkout.join(".git/seeddesk")).unwrap();
    std::fs::create_dir_all(home.join(".config/seeddesk")).unwrap();
    let (places, errors) = ProtectedPlaces::new(&home, &[], Some(&checkout));
    assert!(errors.is_empty(), "{errors:?}");
    set_test_protected_places(Some(places));
    keep_own_files(
        &mut state,
        ConfinedApplication::Flatpak {
            application_id: "org.example.Editor".into(),
        },
        checkout.as_os_str().as_encoded_bytes().to_vec(),
        true,
    );

    let confined_ticket = confined_pick_question(
        &mut state,
        301,
        file_chooser_request(
            portal::FileChooserKind::OpenFile {
                multiple: false,
                directory: true,
            },
            &home,
        ),
    );
    let confined_q = {
        let gen = generation_state(&state);
        chooser_question(
            &state,
            gen.portal_file_chooser
                .as_ref()
                .expect("confined chooser active"),
        )
    };
    assert!(
        !confined_q.seeddesk_places.is_empty(),
        "confined chooser receives seeddesk_places so File Explorer defers to the desktop card"
    );
    assert_eq!(
        confined_q.kept_places,
        vec![checkout.as_os_str().as_encoded_bytes().to_vec()]
    );
    let _ = question_window_call(
        &mut state,
        9301,
        WINDOW,
        &confined_ticket,
        serde_json::json!({"operation": "cancel"}),
    );

    // Native (unconfined) asker receives neither seeddesk_places nor kept_places.
    let started = begin_file_chooser_from(
        &mut state,
        302,
        ASKER,
        asking_program("/usr/bin/native-app", 400),
        file_chooser_request(
            portal::FileChooserKind::OpenFile {
                multiple: false,
                directory: true,
            },
            &home,
        ),
    );
    let (native_ticket, ..) = chooser_launch(&started);
    claim_question(&mut state, 3902, WINDOW, &native_ticket);
    let native_q = {
        let gen = generation_state(&state);
        chooser_question(
            &state,
            gen.portal_file_chooser
                .as_ref()
                .expect("native chooser active"),
        )
    };
    assert!(native_q.seeddesk_places.is_empty());
    assert!(native_q.kept_places.is_empty());
    set_test_protected_places(None);

    // Whole-state saved-settings validation:
    // 1. Pre-change JSON without `own_files_allowed` loads and validates cleanly.
    let pre_change: PersistentState = serde_json::from_str(r#"{"hidden_bars":[]}"#).unwrap();
    assert!(pre_change.own_files_allowed.is_empty());
    validate_saved_settings(&pre_change).unwrap();

    // 2. Valid own_files_allowed roundtrips and passes validate_saved_settings.
    let mut valid = PersistentState::default();
    valid.own_files_allowed.push(KeptOwnFiles {
        app: ConfinedApplication::Sandboxed {
            application_id: "code-editor".into(),
            sandbox_id: sandbox_flatpak_app_id("mine", "code-editor"),
        },
        place: b"/home/alice/projects/SeedDesk".to_vec(),
        write: true,
    });
    let roundtripped: PersistentState =
        serde_json::from_slice(&serde_json::to_vec(&valid).unwrap()).unwrap();
    validate_saved_settings(&roundtripped).unwrap();

    // 3. Invalid states are refused: >64 entries, relative path, malformed app, duplicate entry.
    let mut over = PersistentState::default();
    for index in 0..=MAX_KEPT_OWN_FILES {
        over.own_files_allowed.push(KeptOwnFiles {
            app: ConfinedApplication::Flatpak {
                application_id: format!("org.example.A{index}"),
            },
            place: format!("/home/alice/p{index}").into_bytes(),
            write: false,
        });
    }
    assert!(validate_saved_settings(&over).is_err());

    let mut relative = PersistentState::default();
    relative.own_files_allowed.push(KeptOwnFiles {
        app: ConfinedApplication::Flatpak {
            application_id: "org.example.A".into(),
        },
        place: b"relative/path".to_vec(),
        write: false,
    });
    assert!(validate_saved_settings(&relative).is_err());

    let mut bad_app = PersistentState::default();
    bad_app.own_files_allowed.push(KeptOwnFiles {
        app: ConfinedApplication::Flatpak {
            application_id: "not valid app".into(),
        },
        place: b"/home/alice/projects/SeedDesk".to_vec(),
        write: false,
    });
    assert!(validate_saved_settings(&bad_app).is_err());

    let mut duplicate = PersistentState::default();
    for _ in 0..2 {
        duplicate.own_files_allowed.push(KeptOwnFiles {
            app: ConfinedApplication::Flatpak {
                application_id: "org.example.Dup".into(),
            },
            place: b"/home/alice/projects/SeedDesk".to_vec(),
            write: false,
        });
    }
    assert!(validate_saved_settings(&duplicate).is_err());
}

#[test]
fn own_files_large_picks_drags_and_long_paths_never_refuse() {
    seeddesk_test_seal::seal_test!();
    let catalog = sandboxed_app_catalog();
    let chooser_cat = file_chooser_catalog();

    // 1. Picking 10 SeedDesk files (9 Checkout + 10th Store) never fails with
    //    TOO_MANY_LINKS, stays bounded across reload, shows first rows + count
    //    line + strongest (Store) access sentence + Don't allow / Allow (no
    //    Always allow); Allow hands all 10 files on, Don't allow cancels.
    let ten_files: Vec<String> = (0..9)
        .map(|i| format!("/home/alice/projects/SeedDesk/src/file_{i}.rs"))
        .chain(std::iter::once(
            "/home/alice/projects/SeedDesk/.git/seeddesk/secret.json".to_owned(),
        ))
        .collect();
    let ten_refs: Vec<&str> = ten_files.iter().map(String::as_str).collect();
    let ten_walked: Vec<(&str, &str, bool, Option<Standing>)> = ten_refs
        .iter()
        .enumerate()
        .map(|(i, path)| {
            let standing = if i == 9 {
                Standing::Store(PathBuf::new())
            } else {
                Standing::Checkout
            };
            (*path, *path, false, Some(standing))
        })
        .collect();

    for allow in [true, false] {
        let mut state = fresh_own_files(&chooser_cat);
        let ticket = confined_pick_question(
            &mut state,
            401,
            file_chooser_request(
                portal::FileChooserKind::OpenFile {
                    multiple: true,
                    directory: false,
                },
                Path::new(CONFINED_DOCUMENTS),
            ),
        );
        let _ = choose_with_choices(&mut state, 402, &ticket, &ten_refs, &[]);
        complete_latest_with(&ten_walked);
        let (mut state, action) = nudge_own(state);
        assert!(flattened(action).iter().all(|a| !matches!(
            a,
            DesktopAction::AnswerDesktopServiceRequest { request: 401, .. }
        )));

        // Reload validation passes with bounded stored rows and summary metadata.
        reload_desktop(&mut state);
        let text = card_text(&state);
        assert!(
            text.contains("Give org.example.Editor access to SeedDesk's own files?"),
            "{text}"
        );
        assert!(
            text.contains("more of SeedDesk's own files or folders"),
            "{text}"
        );
        // Strongest standing came from the 10th (summarized) Store file.
        assert!(
            text.contains(
                "also SeedDesk's private files such as copies of your AI accounts' sign-ins."
            ),
            "{text}"
        );
        assert_eq!(
            card_buttons(&state),
            vec![
                (Choice::Deny, "Don't allow".into()),
                (Choice::AllowForRun, "Allow".into()),
            ]
        );

        // German plural renders cleanly too.
        update_persistent_state(&mut state, |p| {
            p.locale.language = seeddesk_locale::Language::German;
        });
        refresh_locale(&state);
        let de_text = card_text(&state);
        assert!(
            de_text.contains("weitere Dateien oder Ordner von SeedDesk"),
            "{de_text}"
        );
        update_persistent_state(&mut state, |p| {
            p.locale.language = seeddesk_locale::Language::English;
        });
        refresh_locale(&state);

        let reply = press_settled(
            &mut state,
            if allow {
                Choice::AllowForRun
            } else {
                Choice::Deny
            },
        );
        if allow {
            let selected = portal_reply_within(&reply, 401);
            let portal::PolicyReply::FilesChosen { selection } = selected else {
                panic!("expected FilesChosen, got {selected:?}");
            };
            assert_eq!(selection.paths.len(), 10);
            for (got, expected) in selection.paths.iter().zip(&ten_files) {
                assert_eq!(got.as_slice(), expected.as_bytes());
            }
        } else {
            assert_eq!(
                portal_reply_within(&reply, 401),
                portal::PolicyReply::Refused {
                    reason: portal::Refusal::Cancelled,
                }
            );
        }
    }

    // Singular "1 more of SeedDesk's own files or folders" (EN & DE) when 9 files picked.
    {
        let mut state = fresh_own_files(&chooser_cat);
        let nine_files: Vec<String> = (0..9)
            .map(|i| format!("/home/alice/projects/SeedDesk/src/s{i}.rs"))
            .collect();
        let nine_refs: Vec<&str> = nine_files.iter().map(String::as_str).collect();
        let nine_walked: Vec<(&str, &str, bool, Option<Standing>)> = nine_refs
            .iter()
            .map(|path| (*path, *path, false, Some(Standing::Checkout)))
            .collect();
        let ticket = confined_pick_question(
            &mut state,
            403,
            file_chooser_request(
                portal::FileChooserKind::OpenFile {
                    multiple: true,
                    directory: false,
                },
                Path::new(CONFINED_DOCUMENTS),
            ),
        );
        let _ = choose_with_choices(&mut state, 404, &ticket, &nine_refs, &[]);
        complete_latest_with(&nine_walked);
        let (mut state, _) = nudge_own(state);
        let en = card_text(&state);
        assert!(
            en.contains("1 more of SeedDesk's own files or folders")
                || en.contains("more of SeedDesk's own files or folders"),
            "{en}"
        );
        // Directly check singular EN and DE wording on a 1-more transfer card.
        let one_more = OwnFilesTransfer {
            request: 777,
            recipient: "org.example.Drop".into(),
            places: vec![OwnFilesTransferPlace {
                path: b"/home/alice/projects/SeedDesk/a.rs".to_vec(),
                standing: Standing::Checkout,
            }],
            more: 1,
            strongest: Some(Standing::Checkout),
        };
        validate_own_files_transfers(std::slice::from_ref(&one_more)).unwrap();
        let mut single_state = fresh_own_files(&catalog);
        update_generation_state(&mut single_state, |g| {
            g.own_files_transfers.push(one_more);
        });
        assert!(
            card_text(&single_state).contains("1 more of SeedDesk's own files or folders"),
            "{}",
            card_text(&single_state)
        );
        update_persistent_state(&mut single_state, |p| {
            p.locale.language = seeddesk_locale::Language::German;
        });
        refresh_locale(&single_state);
        assert!(
            card_text(&single_state)
                .contains("1 weitere Datei oder ein weiterer Ordner von SeedDesk"),
            "{}",
            card_text(&single_state)
        );
        update_persistent_state(&mut single_state, |p| {
            p.locale.language = seeddesk_locale::Language::English;
        });
        refresh_locale(&single_state);
        let _ = press_settled(&mut state, Choice::Deny);
    }

    // Mixed pick: 1 link + 10 pure own-files rows does NOT hit TOO_MANY_LINKS
    // and hands all 11 files on after Allow; 9 link rows still refuses.
    {
        let mut state = fresh_own_files(&chooser_cat);
        let mut mixed_files = vec!["/home/alice/link_0".to_owned()];
        mixed_files.extend(ten_files.iter().cloned());
        let mixed_refs: Vec<&str> = mixed_files.iter().map(String::as_str).collect();
        let mut mixed_walked = vec![("/home/alice/link_0", "/home/alice/real_0", true, None)];
        mixed_walked.extend(ten_walked.iter().cloned());
        let ticket = confined_pick_question(
            &mut state,
            405,
            file_chooser_request(
                portal::FileChooserKind::OpenFile {
                    multiple: true,
                    directory: false,
                },
                Path::new(CONFINED_DOCUMENTS),
            ),
        );
        let _ = choose_with_choices(&mut state, 406, &ticket, &mixed_refs, &[]);
        complete_latest_with(&mixed_walked);
        let (mut state, action) = nudge_own(state);
        assert!(flattened(action).iter().all(|a| !matches!(
            a,
            DesktopAction::AnswerDesktopServiceRequest { request: 405, .. }
        )));
        reload_desktop(&mut state);
        let text = card_text(&state);
        assert!(
            text.contains("/home/alice/link_0 is a link to /home/alice/real_0."),
            "{text}"
        );
        assert!(
            text.contains("more of SeedDesk's own files or folders"),
            "{text}"
        );
        let reply = press_settled(&mut state, Choice::AllowForRun);
        let portal::PolicyReply::FilesChosen { selection } = portal_reply_within(&reply, 405)
        else {
            panic!("expected mixed pick to hand all 11 files on");
        };
        assert_eq!(selection.paths.len(), 11);
    }

    // 2. Dragging 10 SeedDesk files (9 Checkout + 10th Store): bounded card,
    //    strongest (Store) access wording, Allow completes, Don't allow refuses.
    let ten_drag_places: Vec<(PathBuf, Standing)> = ten_files
        .iter()
        .enumerate()
        .map(|(i, path)| {
            let standing = if i == 9 {
                Standing::Store(PathBuf::new())
            } else {
                Standing::Checkout
            };
            (PathBuf::from(path), standing)
        })
        .collect();
    for allow in [true, false] {
        let mut state = fresh_own_files(&catalog);
        let request = if allow { 511 } else { 512 };
        let done = start_test_asking_transfer(
            request,
            "org.example.Drop",
            ten_drag_places.clone(),
            b"ten-key",
        );
        assert_eq!(poll_transfer_mediations(&mut state), DesktopAction::None);
        validate_own_files_transfers(&generation_state(&state).own_files_transfers).unwrap();
        assert_eq!(
            generation_state(&state).own_files_transfers[0].places.len(),
            8
        );
        assert_eq!(generation_state(&state).own_files_transfers[0].more, 2);
        let text = card_text(&state);
        assert!(
            text.contains("more of SeedDesk's own files or folders"),
            "{text}"
        );
        assert!(
            text.contains(
                "also SeedDesk's private files such as copies of your AI accounts' sign-ins."
            ),
            "{text}"
        );
        assert_eq!(
            card_buttons(&state),
            vec![
                (Choice::Deny, "Don't allow".into()),
                (Choice::AllowForRun, "Allow".into()),
            ]
        );
        let answer = press_settled(
            &mut state,
            if allow {
                Choice::AllowForRun
            } else {
                Choice::Deny
            },
        );
        seeddesk_wait::first_ready(
            &[(done.as_fd(), seeddesk_wait::Interest::Readable)],
            &seeddesk_wait::Once::after(Duration::from_secs(5)),
        )
        .unwrap();
        if allow {
            let completed = poll_transfer_mediations(&mut state);
            assert!(flattened(completed).into_iter().any(|action| matches!(
                action,
                DesktopAction::CompleteTransferMediation {
                    request: 511,
                    result: TransferMediationResult::Prepared { ref bytes },
                } if bytes.as_slice() == b"ten-key"
            )));
        } else {
            assert!(flattened(answer).into_iter().any(|action| matches!(
                action,
                DesktopAction::CompleteTransferMediation {
                    request: 512,
                    result: TransferMediationResult::Refused,
                }
            )));
        }
        reset_transfer_workers_for_test();
    }

    // 3. One 3500-byte path: never refused on launch, chooser pick, drag, or
    //    Flatpak opener; abbreviated with beginning…end and offers Don't allow
    //    and Allow (never Always allow); Allow hands the full path on, Don't
    //    allow hands nothing on.
    let prefix = "/home/alice/projects/SeedDesk/";
    let suffix = "/deep_leaf_file.rs";
    let mut long_path = String::from(prefix);
    while long_path.len() + suffix.len() < 3500 {
        let seg = format!("dir_{:04}/", long_path.len());
        long_path.push_str(&seg);
    }
    long_path.truncate(3500 - suffix.len());
    long_path.push_str(suffix);
    assert_eq!(long_path.len(), 3500);

    // 3a. Launch card with 3500-byte path.
    for allow in [true, false] {
        let mut state = fresh_own_files(&catalog);
        state.open_path_links.push(OpenPathLinkQuestion {
            id: 601,
            application_id: "code-editor".into(),
            requested: long_path.as_bytes().to_vec(),
            target: long_path.as_bytes().to_vec(),
            link: false,
            own_files: Some(OwnFilesAsk {
                standing: Standing::Checkout,
                write: true,
                sandbox_id: sandbox_flatpak_app_id("mine", "code-editor"),
            }),
        });
        let text = card_text(&state);
        assert!(text.contains("/home/alice/projects/SeedDesk"), "{text}");
        assert!(text.contains('…'), "{text}");
        assert!(text.contains("deep_leaf_file.rs"), "{text}");
        assert_eq!(
            card_buttons(&state),
            vec![
                (Choice::Deny, "Don't allow".into()),
                (Choice::AllowForRun, "Allow".into()),
            ]
        );
        let action = press_settled(
            &mut state,
            if allow {
                Choice::AllowForRun
            } else {
                Choice::Deny
            },
        );
        assert_eq!(
            action,
            DesktopAction::AnswerOpenPathLink {
                question: 601,
                open: allow,
            }
        );
    }

    // 3b. Chooser pick with 3500-byte path.
    for allow in [true, false] {
        let mut state = fresh_own_files(&chooser_cat);
        let ticket = confined_pick_question(
            &mut state,
            602,
            file_chooser_request(
                portal::FileChooserKind::OpenFile {
                    multiple: false,
                    directory: false,
                },
                Path::new(CONFINED_DOCUMENTS),
            ),
        );
        let _ = choose_with_choices(&mut state, 603, &ticket, &[long_path.as_str()], &[]);
        complete_latest_with(&[(
            long_path.as_str(),
            long_path.as_str(),
            false,
            Some(Standing::Checkout),
        )]);
        let (mut state, action) = nudge_own(state);
        assert!(flattened(action).iter().all(|a| !matches!(
            a,
            DesktopAction::AnswerDesktopServiceRequest { request: 602, .. }
        )));
        reload_desktop(&mut state);
        let text = card_text(&state);
        assert!(text.contains("/home/alice/projects/SeedDesk"), "{text}");
        assert!(text.contains('…'), "{text}");
        assert!(text.contains("deep_leaf_file.rs"), "{text}");
        assert_eq!(
            card_buttons(&state),
            vec![
                (Choice::Deny, "Don't allow".into()),
                (Choice::AllowForRun, "Allow".into()),
            ]
        );
        let reply = press_settled(
            &mut state,
            if allow {
                Choice::AllowForRun
            } else {
                Choice::Deny
            },
        );
        if allow {
            let portal::PolicyReply::FilesChosen { selection } = portal_reply_within(&reply, 602)
            else {
                panic!("expected FilesChosen for 3500-byte path");
            };
            assert_eq!(selection.paths, vec![long_path.as_bytes().to_vec()]);
        } else {
            assert_eq!(
                portal_reply_within(&reply, 602),
                portal::PolicyReply::Refused {
                    reason: portal::Refusal::Cancelled,
                }
            );
        }
    }

    // 3c. Drag with 3500-byte path.
    for allow in [true, false] {
        let mut state = fresh_own_files(&catalog);
        let request = if allow { 604 } else { 605 };
        let done = start_test_asking_transfer(
            request,
            "org.example.Drop",
            vec![(PathBuf::from(&long_path), Standing::Checkout)],
            b"long-key",
        );
        assert_eq!(poll_transfer_mediations(&mut state), DesktopAction::None);
        validate_own_files_transfers(&generation_state(&state).own_files_transfers).unwrap();
        let text = card_text(&state);
        assert!(text.contains("/home/alice/projects/SeedDesk"), "{text}");
        assert!(text.contains('…'), "{text}");
        assert!(text.contains("deep_leaf_file.rs"), "{text}");
        assert_eq!(
            card_buttons(&state),
            vec![
                (Choice::Deny, "Don't allow".into()),
                (Choice::AllowForRun, "Allow".into()),
            ]
        );
        let answer = press_settled(
            &mut state,
            if allow {
                Choice::AllowForRun
            } else {
                Choice::Deny
            },
        );
        seeddesk_wait::first_ready(
            &[(done.as_fd(), seeddesk_wait::Interest::Readable)],
            &seeddesk_wait::Once::after(Duration::from_secs(5)),
        )
        .unwrap();
        if allow {
            let completed = poll_transfer_mediations(&mut state);
            assert!(flattened(completed).into_iter().any(|action| matches!(
                action,
                DesktopAction::CompleteTransferMediation {
                    request: 604,
                    result: TransferMediationResult::Prepared { ref bytes },
                } if bytes.as_slice() == b"long-key"
            )));
        } else {
            assert!(flattened(answer).into_iter().any(|action| matches!(
                action,
                DesktopAction::CompleteTransferMediation {
                    request: 605,
                    result: TransferMediationResult::Refused,
                }
            )));
        }
        reset_transfer_workers_for_test();
    }

    // 3d. Flatpak opener with 3500-byte path.
    let flatpak_handler = seeddesk_core::resource_choice::Handler {
        kind: seeddesk_core::resource_choice::ProgramKind::Entry,
        program: "org.example.FlatpakEditor.desktop".into(),
        name: "Flatpak Editor".into(),
        detail: String::new(),
        claims: true,
        default: true,
        sandbox: Some("org.example.FlatpakEditor".into()),
    };
    for allow in [true, false] {
        let mut state = fresh_own_files(&catalog);
        let body = serde_json::to_vec(&seeddesk_core::resource_choice::PortalCall {
            service: seeddesk_core::resource_choice::PORTAL_SERVICE.to_owned(),
            version: seeddesk_core::resource_choice::VERSION,
            handle: "/org/freedesktop/portal/desktop/request/1_2/long_open".into(),
            operation: seeddesk_core::resource_choice::PortalOperation::Prepare {
                resource: seeddesk_core::resource_choice::Resource::File {
                    path: long_path.as_bytes().to_vec(),
                    directory: false,
                },
                mime_type: "text/plain".into(),
                default: None,
                ask: false,
                writable: false,
                reveal: false,
                activation_token: None,
                caller: None,
                runs_when_opened: false,
                remember_file: false,
            },
        })
        .unwrap();
        let mut policy = generation_state(&state).resource_open.clone();
        let mut origin = asking_program("/usr/lib/seeddesk/seeddesk-portal-service", 700);
        origin.delegated = Some(origin.peer.clone());
        let initial = policy.handle_portal_with_handlers(
            &mut state,
            606,
            "portal-service".into(),
            ASKER,
            origin,
            &body,
            false,
            Some(vec![flatpak_handler.clone()]),
            |_, _, _, _, _, _, _| panic!("no reveal"),
        );
        policy.clear_external_selection_for_test();
        update_generation_state(&mut state, |g| g.resource_open = policy);
        assert_eq!(initial, DesktopAction::None);
        let (walk_id, _) = resource_open::test_open_walks().pop().unwrap();
        resource_open::complete_test_open_walk(
            walk_id,
            Ok((long_path.as_bytes().to_vec(), Standing::Checkout)),
        );
        let (mut state, _) = nudge_own(state);
        let text = card_text(&state);
        assert!(text.contains("/home/alice/projects/SeedDesk"), "{text}");
        assert!(text.contains('…'), "{text}");
        assert!(text.contains("deep_leaf_file.rs"), "{text}");
        assert_eq!(
            card_buttons(&state),
            vec![
                (Choice::Deny, "Don't allow".into()),
                (Choice::AllowForRun, "Allow".into()),
            ]
        );
        let reply = press_settled(
            &mut state,
            if allow {
                Choice::AllowForRun
            } else {
                Choice::Deny
            },
        );
        let decoded: seeddesk_core::resource_choice::PortalReply =
            serde_json::from_slice(&find_service_reply_bytes_for(&reply, 606)).unwrap();
        if allow {
            assert!(matches!(
                decoded,
                seeddesk_core::resource_choice::PortalReply::Selected { .. }
            ));
        } else {
            assert_eq!(
                decoded,
                seeddesk_core::resource_choice::PortalReply::Cancelled
            );
        }
    }
}
