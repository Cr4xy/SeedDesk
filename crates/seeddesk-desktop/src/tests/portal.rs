fn test_portal_picker(
    broker_request: u64,
    handle_suffix: &str,
    origin_program: &str,
    allowed_types: u32,
) -> PortalPicker {
    PortalPicker {
        remember: Default::default(),
        additional_selected: Vec::new(),
        broker_request,
        request_handle: format!("/org/freedesktop/portal/desktop/request/1_2/{handle_suffix}"),
        application_id: "trusted-browser".to_owned(),
        application_instance: DesktopApplicationInstance::Launch { serial: 7 },
        origin: Some(asking_program(origin_program, 4242)),
        purpose: PortalPickerPurpose::Screenshot,
        allowed_types,
        cursor_mode: portal::CURSOR_HIDDEN,
        first_source: 0,
        selected: None,
    }
}

fn empty_portal_session(handle: &str, instance: DesktopApplicationInstance) -> PortalSession {
    PortalSession {
        persistence: Default::default(),
        additional_approvals: Vec::new(),
        additional_captures: BTreeSet::new(),
        remote: None,
        handle: handle.to_owned(),
        application_id: "trusted-browser".to_owned(),
        application_instance: instance,
        selection: None,
        start_attempted: false,
        approved: None,
        capture: None,
    }
}

fn active_portal_session(
    handle: &str,
    capture: u64,
    source: DesktopCaptureSource,
) -> PortalSession {
    PortalSession {
        selection: Some(PortalSelection {
            multiple: false,
            source_types: portal::SOURCE_MONITOR,
            cursor_mode: portal::CURSOR_HIDDEN,
        }),
        start_attempted: true,
        approved: Some(PortalApproval {
            capture,
            source,
            cursor_mode: DesktopCaptureCursorMode::Hidden,
            scale_percent: 100,
        }),
        capture: Some(capture),
        ..empty_portal_session(handle, DesktopApplicationInstance::Launch { serial: 7 })
    }
}

#[track_caller]
pub(super) fn attach_portal_monitor_share(
    state: &mut DesktopState,
    handle: &str,
    capture: u64,
    frames: u64,
) {
    let source = DesktopCaptureSource::Monitor {
        display: state.displays[0].name.clone(),
        region: state.outputs[0],
    };
    let (width, height) = capture_device_size(source.region(), 100);
    state
        .captures
        .push(seeddesk_core::desktop_protocol::DesktopCapture {
            capture,
            width: u32::try_from(width).unwrap(),
            height: u32::try_from(height).unwrap(),
            frames_per_second: portal::PORTAL_FRAME_RATE,
            source: source.identity(),
            cursor_mode: DesktopCaptureCursorMode::Hidden,
            scale_percent: 100,
            application_instance: Some(DesktopApplicationInstance::Launch { serial: 7 }),
            frames,
        });
    update_generation_state(state, |generation| {
        generation
            .portal_sessions
            .push(active_portal_session(handle, capture, source));
    });
}

const OPEN_SINGLE_FILE: portal::FileChooserKind = portal::FileChooserKind::OpenFile {
    multiple: false,
    directory: false,
};

#[track_caller]
fn expect_files_chosen(reply: portal::PolicyReply) -> portal::FileChooserSelection {
    let portal::PolicyReply::FilesChosen { selection } = reply else {
        panic!("expected FilesChosen reply, got {reply:?}");
    };
    selection
}

#[test]
fn shared_screens_show_a_content_free_notice_while_a_question_stands() {
    let mut picker_state = active_portal_capture_state();
    picker_state.power.session_active = true;
    update_generation_state(&mut picker_state, |generation| {
        generation.portal_picker = Some(test_portal_picker(
            41,
            "screenshot",
            "/usr/bin/example",
            portal::SOURCE_MONITOR | portal::SOURCE_WINDOW,
        ));
    });
    refresh_scene(&mut picker_state);
    assert_eq!(picker_state.appearance.scene_plane, ScenePlane::Exclusive);
    assert_eq!(picker_state.capture_scene_plane, ScenePlane::Modal);
    assert!(
        picker_state
            .capture_scene
            .iter()
            .any(|element| element.rgba == portal_veil_rgba()),
        "an application share must dim the shared screen while a question waits"
    );

    let mut background_state = active_portal_capture_state();
    background_state.power.session_active = true;
    initialize_background(&mut background_state);
    let now_millis =
        u64::try_from(seeddesk_core::clock::behaviour_monotonic().as_millis()).unwrap_or(u64::MAX);
    let request = seeddesk_core::background_portal::BackgroundRequest {
        service: seeddesk_core::background_portal::BACKGROUND_SERVICE.into(),
        version: seeddesk_core::background_portal::BACKGROUND_VERSION,
        issued_at_millis: Some(now_millis),
        operation: seeddesk_core::background_portal::BackgroundOperation::RequestBackground {
            sender: ":1.5".into(),
            request_handle: "/request/example1".into(),
            parent_window: String::new(),
            reason: Some("Finish transfer".into()),
            autostart: false,
            commandline: None,
            dbus_activatable: false,
        },
    };
    let body = serde_json::to_vec(&request).unwrap();
    let origin = super::portal_test_support::service_origin(
        (400, 40),
        Some((501, 51)),
        None,
        BTreeMap::new(),
    );
    let principal = seeddesk_core::service_principal::DesktopServicePrincipal::Registered {
        application_id: "fixture-app".into(),
    };
    let admission = BackgroundServiceAdmission {
        application_id: "fixture-app",
        instance: DesktopApplicationInstance::Launch { serial: 501 },
        origin: &origin,
        principal: Some(&principal),
        authenticated_relay: true,
    };
    let _ = handle_background_service(&mut background_state, 1, admission, &body, false);
    assert!(
        background_consent_is_pending(&background_state),
        "background consent must be pending before comparing capture_scene"
    );
    refresh_scene(&mut background_state);
    assert_eq!(
        background_state.appearance.scene_plane,
        ScenePlane::Exclusive
    );
    assert_eq!(background_state.capture_scene_plane, ScenePlane::Modal);
    assert_eq!(
        background_state.capture_scene, picker_state.capture_scene,
        "the share notice must be identical across question kinds"
    );

    // Clearing application_instance turns the capture into the person's own
    // recording, which shows neither the veil nor the notice.
    picker_state.captures[0].application_instance = None;
    refresh_scene(&mut picker_state);
    assert_eq!(picker_state.capture_scene_plane, ScenePlane::Chrome);
    assert!(
        picker_state
            .capture_scene
            .iter()
            .all(|element| element.rgba != portal_veil_rgba()),
        "a local recording alone must not show the share notice"
    );

    let _ = lock_desktop(&mut picker_state);
    refresh_scene(&mut picker_state);
    assert_eq!(picker_state.capture_scene_plane, ScenePlane::Exclusive);
}

#[test]
fn portal_picker_selects_without_granting_and_never_enters_capture_scene() {
    let mut state = desk_state();
    update_generation_state(&mut state, |generation| {
        generation.portal_picker = Some(test_portal_picker(
            41,
            "screenshot",
            "/usr/bin/example",
            portal::SOURCE_MONITOR | portal::SOURCE_WINDOW,
        ));
    });
    refresh_scene(&mut state);
    assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
    assert_eq!(
        state.capture_scene_plane,
        ScenePlane::Chrome,
        "the portal curtain cannot reorder an existing capture"
    );
    assert!(state
        .scene
        .iter()
        .any(|element| element.rgba == portal_veil_rgba()));
    assert!(
        state
            .capture_scene
            .iter()
            .all(|element| element.rgba != portal_veil_rgba()),
        "consent UI is never part of an application monitor source"
    );
    let layout = portal_picker_layout(
        &state,
        generation_state(&state).portal_picker.as_ref().unwrap(),
    )
    .expect("picker layout");
    assert!(layout
        .cards
        .iter()
        .any(|card| matches!(card.choice, PortalSourceChoice::Monitor { .. })));
    assert!(layout
        .cards
        .iter()
        .any(|card| matches!(card.choice, PortalSourceChoice::Window { .. })));

    let first = layout.cards[0].rectangle;
    settle_portal_question_for_test(&state);
    let (state, action) = press_in(state, first);
    assert_eq!(
        action,
        DesktopAction::None,
        "selection alone grants nothing"
    );
    assert!(generation_state(&state)
        .portal_picker
        .as_ref()
        .unwrap()
        .selected
        .is_some());
    let confirm = portal_picker_layout(
        &state,
        generation_state(&state).portal_picker.as_ref().unwrap(),
    )
    .unwrap()
    .confirm;
    let (state, action) = press_in(state, confirm);
    assert!(matches!(
        action,
        DesktopAction::AnswerDesktopServiceRequest { request: 41, .. }
    ));
    assert!(generation_state(&state).portal_picker.is_none());
    assert_eq!(generation_state(&state).portal_screenshots.len(), 1);
}

fn file_chooser_request(
    kind: portal::FileChooserKind,
    folder: &std::path::Path,
) -> portal::FileChooserRequest {
    portal::FileChooserRequest {
        parent_window: String::new(),
        title: "Choose a file".to_owned(),
        accept_label: Some("_Choose".to_owned()),
        modal: true,
        kind,
        filters: Vec::new(),
        current_filter: None,
        choices: Vec::new(),
        current_folder: Some(folder.as_os_str().as_bytes().to_vec()),
        current_file: None,
        current_name: None,
    }
}

fn begin_file_chooser(
    state: &mut DesktopState,
    broker_request: u64,
    instance: DesktopApplicationInstance,
    request: portal::FileChooserRequest,
) -> DesktopAction {
    let body = portal::encode_policy_call(portal::PolicyCall::ChooseFiles {
        request_handle: format!(
            "/org/freedesktop/portal/desktop/request/1_2/choose_{broker_request}"
        ),
        request: Box::new(request),
    })
    .unwrap();
    portal_service_call(
        state,
        broker_request,
        "trusted-browser",
        instance,
        asking_program("/usr/bin/example", 4242),
        body,
    )
}

/// The state one ordinary clock event later, which is where the desktop
/// retires what it has noticed since the last one.
#[track_caller]
fn after_one_wake(state: DesktopState) -> DesktopState {
    send_event(
        state,
        DesktopEvent::Wake {
            elapsed_micros: 1_000,
        },
    )
    .0
}

#[track_caller]
fn portal_reply_from(action: DesktopAction) -> portal::PolicyReply {
    portal::decode_policy_reply(expect_service_reply(&action).1).unwrap()
}

#[test]
fn file_chooser_policy_allows_one_owned_access_shape_beyond_public_choices() {
    let mut request = file_chooser_request(OPEN_SINGLE_FILE, Path::new("/"));
    request.choices = (0..portal::MAX_FILE_CHOOSER_CHOICES)
        .map(|index| portal::FileChooserChoice {
            id: format!("client-{index}"),
            label: "Client choice".into(),
            options: Vec::new(),
            selected: "false".into(),
        })
        .collect();
    assert!(valid_policy_file_chooser_request(&request));
    crate::portal_documents::open_access::OpenAccessChoice::insert(
        &mut request,
        "Access",
        "Read-only",
        "Editable",
    )
    .unwrap();
    assert!(valid_policy_file_chooser_request(&request));
    let mut malformed = request.clone();
    malformed.choices.last_mut().unwrap().id = "client-seventeenth".into();
    assert!(!valid_policy_file_chooser_request(&malformed));
    malformed.choices.last_mut().unwrap().id = "seeddesk-open-access-not-a-uuid".into();
    assert!(!valid_policy_file_chooser_request(&malformed));
    malformed = request.clone();
    malformed.choices.swap(0, portal::MAX_FILE_CHOOSER_CHOICES);
    assert!(!valid_policy_file_chooser_request(&malformed));
    malformed = request.clone();
    malformed.choices.last_mut().unwrap().options.reverse();
    assert!(!valid_policy_file_chooser_request(&malformed));
    malformed = request.clone();
    malformed.choices.last_mut().unwrap().selected = "editable".into();
    assert!(!valid_policy_file_chooser_request(&malformed));
    for kind in [
        portal::FileChooserKind::SaveFile,
        portal::FileChooserKind::OpenFile {
            multiple: false,
            directory: true,
        },
    ] {
        malformed = request.clone();
        malformed.kind = kind;
        assert!(!valid_policy_file_chooser_request(&malformed));
    }
    crate::portal_documents::open_access::OpenAccessChoice::insert(
        &mut request,
        "Access",
        "Read-only",
        "Editable",
    )
    .unwrap();
    assert!(
        !valid_policy_file_chooser_request(&request),
        "two extra choices are never admitted"
    );
}

#[test]
fn file_chooser_policy_boundary_rejects_ambiguous_choice_state() {
    let directory = tempfile::tempdir().unwrap();
    let mut request = file_chooser_request(OPEN_SINGLE_FILE, directory.path());
    request.choices = vec![portal::FileChooserChoice {
        id: "encoding".to_owned(),
        label: "Encoding".to_owned(),
        options: vec![
            ("text".to_owned(), "Text".to_owned()),
            ("text".to_owned(), "Again".to_owned()),
        ],
        selected: "text".to_owned(),
    }];
    assert!(!valid_policy_file_chooser_request(&request));

    request.choices = vec![portal::FileChooserChoice {
        id: "readonly".to_owned(),
        label: "Read only".to_owned(),
        options: Vec::new(),
        selected: String::new(),
    }];
    assert!(
        !valid_policy_file_chooser_request(&request),
        "the public parser must normalize an undecided boolean before the policy boundary"
    );
    request.choices[0].selected = "false".to_owned();
    assert!(valid_policy_file_chooser_request(&request));
}

/// A catalog with the one app that puts file questions, as this desktop needs
/// to find it: by identity, with a path slot to open a folder in.
fn file_chooser_catalog() -> HeldCatalog {
    let mut explorer = catalog_app(FILE_EXPLORER_APPLICATION_ID, 1000, 640);
    explorer.open_path = true;
    hold_catalog(vec![explorer])
}

/// The launch one accepted request made, and the ticket only it was given.
#[track_caller]
fn chooser_launch(action: &DesktopAction) -> (String, BTreeMap<String, Vec<u8>>, Rect) {
    let launch = expect_launch(action);
    assert_eq!(launch.application_id, FILE_EXPLORER_APPLICATION_ID);
    let ticket = String::from_utf8(
        launch
            .parameters
            .get(DESKTOP_REQUEST_PARAMETER)
            .expect("the launch carries its ticket")
            .clone(),
    )
    .expect("a ticket is text");
    (ticket, launch.parameters.clone(), launch.rectangle)
}

fn chooser_service_call(
    state: &mut DesktopState,
    request: u64,
    window: DesktopApplicationInstance,
    body: serde_json::Value,
) -> DesktopAction {
    handle_desktop_service_request(
        state,
        request,
        DesktopServiceRequestSource::Application,
        FILE_EXPLORER_APPLICATION_ID.to_owned(),
        window,
        asking_program("/usr/bin/file-explorer", 909),
        serde_json::to_vec(&body).unwrap(),
        false,
    )
}

fn claim_question(
    state: &mut DesktopState,
    request: u64,
    window: DesktopApplicationInstance,
    ticket: &str,
) -> DesktopAction {
    question_window_call(
        state,
        request,
        window,
        ticket,
        serde_json::json!({"operation": "claim"}),
    )
}

fn answer_question(
    state: &mut DesktopState,
    request: u64,
    window: DesktopApplicationInstance,
    ticket: &str,
    paths: &[&[u8]],
) -> DesktopAction {
    question_window_call(
        state,
        request,
        window,
        ticket,
        serde_json::json!({
            "operation": "choose",
            "paths": paths,
            "choices": Vec::<(String, String)>::new(),
            "filter": 0,
            "replacing": Vec::<Vec<u8>>::new(),
        }),
    )
}

#[track_caller]
fn chooser_answer(action: &DesktopAction) -> serde_json::Value {
    chooser_answer_for(action, None)
}

#[track_caller]
fn chooser_answer_for(action: &DesktopAction, expected: Option<u64>) -> serde_json::Value {
    if let Some(request) = expected {
        return decode_service_reply_for(action, request);
    }
    let body = match action {
        DesktopAction::AnswerDesktopServiceRequest { body, .. } => body.as_slice(),
        DesktopAction::Batch { actions } => actions
            .iter()
            .find_map(|action| match action {
                DesktopAction::AnswerDesktopServiceRequest { request, body } if *request >= 900 => {
                    Some(body.as_slice())
                }
                _ => None,
            })
            .expect("the window's own call is answered"),
        action => panic!("expected a service answer, got {action:?}"),
    };
    serde_json::from_slice(body).expect("the answer is JSON")
}

/// The portal reply inside one action, which may be batched with the answer to
/// the chooser window's own service call.
#[track_caller]
fn portal_reply_within(action: &DesktopAction, broker_request: u64) -> portal::PolicyReply {
    portal::decode_policy_reply(find_service_reply_bytes(action, broker_request)).unwrap()
}

#[test]
fn a_file_question_is_put_by_one_launched_window_holding_the_only_ticket() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 44 };
    let window = DesktopApplicationInstance::Launch { serial: 45 };
    let mut state = desk_state();
    let mut request = file_chooser_request(
        portal::FileChooserKind::OpenFile {
            multiple: true,
            directory: false,
        },
        directory.path(),
    );
    request.title = "Open documents".to_owned();
    request.filters = vec![portal::FileChooserFilter {
        label: "Text documents".to_owned(),
        rules: vec![portal::FileChooserFilterRule {
            kind: 0,
            pattern: "*.txt".to_owned(),
        }],
    }];
    request.current_filter = Some(request.filters[0].clone());
    let started = begin_file_chooser(&mut state, 220, instance, request);
    let (ticket, parameters, rectangle) = chooser_launch(&started);
    assert!(
        ticket.starts_with(FILE_CHOOSER_TICKET_PREFIX),
        "the ticket says which question it is: {ticket}"
    );
    assert_eq!(
        parameters.get(REPOSITORY_APP_OPEN_PATH_PARAMETER),
        Some(&directory.path().as_os_str().as_bytes().to_vec()),
        "the window opens in the folder the asking program named"
    );
    assert!(rectangle.width > 0 && rectangle.height > 0);
    // The whole of the launch is what may answer, so the ticket has to survive
    // the parameter validation the broker repeats.
    let mut explorer = catalog_app(FILE_EXPLORER_APPLICATION_ID, 1000, 640);
    explorer.open_path = true;
    validate_launch_parameters(&repository_program_spec(&explorer), &parameters)
        .expect("the chooser launch fills exactly the slots the registry declares");

    let asked = chooser_answer(&claim_question(&mut state, 900, window, &ticket));
    assert_eq!(asked["result"], "asked");
    assert_eq!(asked["question"]["asking"], "open_file");
    assert_eq!(asked["question"]["multiple"], true);
    assert_eq!(
        asked["question"]["accept"], "Choose",
        "the mnemonic marker the public interface allows on the button is taken off"
    );
    assert_eq!(
        asked["question"]["title"], "Open documents",
        "and a title, which may not carry one, keeps every character it was given"
    );
    assert_eq!(asked["question"]["filters"][0]["label"], "Text documents");
    assert!(
        asked["question"]["asking_line"]
            .as_str()
            .unwrap()
            .contains("/usr/bin/example"),
        "the person is told which program is asking: {asked}"
    );

    // A second window presenting the same ticket is another process holding a
    // secret it was never given.
    let stolen = chooser_answer(&claim_question(
        &mut state,
        901,
        DesktopApplicationInstance::Launch { serial: 46 },
        &ticket,
    ));
    assert_eq!(stolen["result"], "unavailable");

    let chosen = answer_question(
        &mut state,
        902,
        window,
        &ticket,
        &[b"/tmp/one.txt", b"/tmp/two.txt"],
    );
    assert_eq!(chooser_answer(&chosen)["result"], "accepted");
    let portal::PolicyReply::FilesChosen { selection } = portal_reply_within(&chosen, 220) else {
        panic!("the asking program is answered with what was chosen");
    };
    assert_eq!(
        selection.paths,
        vec![b"/tmp/one.txt".to_vec(), b"/tmp/two.txt".to_vec()]
    );
    assert_eq!(
        selection.current_filter.map(|filter| filter.label),
        Some("Text documents".to_owned())
    );
    assert!(generation_state(&state).portal_file_chooser.is_none());
    assert_eq!(generation_state(&state).portal_file_completions.len(), 1);
}

#[test]
fn only_the_window_that_claimed_a_question_may_answer_it() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 60 };
    let window = DesktopApplicationInstance::Launch { serial: 61 };
    let other = DesktopApplicationInstance::Launch { serial: 62 };
    let mut state = desk_state();
    let started = begin_file_chooser(
        &mut state,
        221,
        instance,
        file_chooser_request(OPEN_SINGLE_FILE, directory.path()),
    );
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 900, window, &ticket);

    let refused = chooser_answer(&answer_question(
        &mut state,
        901,
        other,
        &ticket,
        &[b"/tmp/one.txt"],
    ));
    assert_eq!(refused["result"], "unavailable");
    assert!(
        generation_state(&state).portal_file_chooser.is_some(),
        "another window's answer decides nothing"
    );

    let invented = chooser_answer(&answer_question(
        &mut state,
        902,
        window,
        "file-chooser:0000000000000000000000000000dead",
        &[b"/tmp/one.txt"],
    ));
    assert_eq!(invented["result"], "unavailable");
    assert!(generation_state(&state).portal_file_chooser.is_some());
}

#[test]
fn what_a_window_may_answer_is_shaped_by_the_request_it_answers() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 70 };
    let window = DesktopApplicationInstance::Launch { serial: 71 };

    let mut state = desk_state();
    let started = begin_file_chooser(
        &mut state,
        222,
        instance,
        file_chooser_request(OPEN_SINGLE_FILE, directory.path()),
    );
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 900, window, &ticket);
    let refused = chooser_answer(&answer_question(
        &mut state,
        901,
        window,
        &ticket,
        &[b"/tmp/one.txt", b"/tmp/two.txt"],
    ));
    assert_eq!(refused["result"], "unavailable");
    let relative = chooser_answer(&answer_question(
        &mut state,
        902,
        window,
        &ticket,
        &[b"one.txt"],
    ));
    assert_eq!(
        relative["result"], "unavailable",
        "a path that is not absolute is not a file on this machine"
    );

    // A set of names to save is answered with the folder alone, and this
    // desktop joins the names the asking program supplied.
    let mut state = desk_state();
    let started = begin_file_chooser(
        &mut state,
        223,
        instance,
        file_chooser_request(
            portal::FileChooserKind::SaveFiles {
                files: vec![b"one.txt".to_vec(), b"two.txt".to_vec()],
            },
            directory.path(),
        ),
    );
    let (ticket, ..) = chooser_launch(&started);
    let asked = chooser_answer(&claim_question(&mut state, 903, window, &ticket));
    assert_eq!(asked["question"]["asking"], "save_files");
    assert_eq!(
        asked["question"]["save_files"],
        serde_json::json!([b"one.txt", b"two.txt"]),
        "the window is told the names so it can say which the folder already holds"
    );
    let chosen = answer_question(&mut state, 904, window, &ticket, &[b"/tmp/into"]);
    let portal::PolicyReply::FilesChosen { selection } = portal_reply_within(&chosen, 223) else {
        panic!("saving a set of files answers one destination per name");
    };
    assert_eq!(
        selection.paths,
        vec![b"/tmp/into/one.txt".to_vec(), b"/tmp/into/two.txt".to_vec()]
    );
}

#[test]
fn a_set_save_may_approve_replacing_only_the_destinations_it_is_writing() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 84 };
    let window = DesktopApplicationInstance::Launch { serial: 85 };
    let mut state = desk_state();
    let started = begin_file_chooser(
        &mut state,
        230,
        instance,
        file_chooser_request(
            portal::FileChooserKind::SaveFiles {
                files: vec![b"one.txt".to_vec(), b"two.txt".to_vec()],
            },
            directory.path(),
        ),
    );
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 900, window, &ticket);
    let elsewhere = answer_replacing(
        &mut state,
        901,
        window,
        &ticket,
        b"/tmp/into",
        &[b"/tmp/into/three.txt"],
    );
    assert_eq!(
        chooser_answer(&elsewhere)["result"],
        "unavailable",
        "a name the asking program never supplied is not one of this save's destinations"
    );

    let approved = answer_replacing(
        &mut state,
        902,
        window,
        &ticket,
        b"/tmp/into",
        &[b"/tmp/into/one.txt"],
    );
    let selection = expect_files_chosen(portal_reply_within(&approved, 230));
    assert_eq!(
        selection.paths,
        vec![b"/tmp/into/one.txt".to_vec(), b"/tmp/into/two.txt".to_vec()]
    );
    assert_eq!(
        selection.overwrite_approved,
        vec![b"/tmp/into/one.txt".to_vec()]
    );
}

#[test]
fn only_a_save_may_approve_replacing_a_destination_it_is_writing() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 80 };
    let window = DesktopApplicationInstance::Launch { serial: 81 };
    let mut state = desk_state();
    let started = begin_file_chooser(
        &mut state,
        224,
        instance,
        file_chooser_request(portal::FileChooserKind::SaveFile, directory.path()),
    );
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 900, window, &ticket);

    let elsewhere = answer_replacing(
        &mut state,
        901,
        window,
        &ticket,
        b"/tmp/report.txt",
        &[b"/tmp/somebody-elses.txt"],
    );
    assert_eq!(
        chooser_answer(&elsewhere)["result"],
        "unavailable",
        "a window may only agree to replace what it is about to write"
    );

    let approved = answer_replacing(
        &mut state,
        902,
        window,
        &ticket,
        b"/tmp/report.txt",
        &[b"/tmp/report.txt"],
    );
    let selection = expect_files_chosen(portal_reply_within(&approved, 224));
    assert_eq!(
        selection.overwrite_approved,
        vec![b"/tmp/report.txt".to_vec()]
    );
}

#[test]
fn a_windows_extra_answers_must_be_ones_the_asking_program_offered() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 90 };
    let window = DesktopApplicationInstance::Launch { serial: 91 };
    let mut state = desk_state();
    let mut request = file_chooser_request(OPEN_SINGLE_FILE, directory.path());
    request.choices = vec![
        portal::FileChooserChoice {
            id: "encoding".to_owned(),
            label: "Encoding".to_owned(),
            options: vec![
                ("utf8".to_owned(), "Unicode".to_owned()),
                ("latin1".to_owned(), "Latin-1".to_owned()),
            ],
            selected: "utf8".to_owned(),
        },
        portal::FileChooserChoice {
            id: "readonly".to_owned(),
            label: "Read only".to_owned(),
            options: Vec::new(),
            selected: "false".to_owned(),
        },
    ];
    let started = begin_file_chooser(&mut state, 225, instance, request);
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 900, window, &ticket);
    let chosen = question_window_call(
        &mut state,
        901,
        window,
        &ticket,
        serde_json::json!({
            "operation": "choose",
            "paths": [b"/tmp/one.txt"],
            "choices": [
                ["encoding", "latin1"],
                ["readonly", "perhaps"],
                ["invented", "true"],
            ],
            "filter": 0,
            "replacing": Vec::<Vec<u8>>::new(),
        }),
    );
    let selection = expect_files_chosen(portal_reply_within(&chosen, 225));
    assert_eq!(
        selection.choices,
        vec![
            ("encoding".to_owned(), "latin1".to_owned()),
            // Neither an option the program never offered nor an identifier it
            // never named reaches it: the first keeps its own value and the
            // second is not there at all.
            ("readonly".to_owned(), "false".to_owned()),
        ]
    );
}

#[test]
fn a_question_whose_window_goes_without_answering_is_withdrawn() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 100 };
    let window = DesktopApplicationInstance::Launch { serial: 101 };
    let request = file_chooser_request(OPEN_SINGLE_FILE, directory.path());

    let mut state = desk_state();
    let started = begin_file_chooser(&mut state, 226, instance, request.clone());
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 900, window, &ticket);
    let cancelled = chooser_service_call(
        &mut state,
        901,
        window,
        serde_json::json!({
            "service": "file_chooser",
            "version": 1,
            "ticket": ticket,
            "operation": {"operation": "cancel"},
        }),
    );
    assert_eq!(chooser_answer(&cancelled)["result"], "accepted");
    assert_eq!(
        portal_reply_within(&cancelled, 226),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::Cancelled,
        }
    );
    assert!(generation_state(&state).portal_file_chooser.is_none());

    // And when it cannot — because it was killed — its exit does.
    let mut state = desk_state();
    let started = begin_file_chooser(&mut state, 227, instance, request.clone());
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 902, window, &ticket);
    let unrelated = stop_portal_application(
        &mut state,
        FILE_EXPLORER_APPLICATION_ID,
        DesktopApplicationInstance::Launch { serial: 102 },
    );
    assert_eq!(unrelated, DesktopAction::None);
    assert!(
        generation_state(&state).portal_file_chooser.is_some(),
        "another File Explorer closing is not this question's window closing"
    );
    let ended = stop_portal_application(&mut state, FILE_EXPLORER_APPLICATION_ID, window);
    assert_eq!(
        portal_reply_from(ended),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::Cancelled,
        }
    );
    assert!(generation_state(&state).portal_file_chooser.is_none());

    // A window that never claimed the question leaves nothing bound to it, so
    // an ordinary File Explorer closing must not answer for it either.
    let mut state = desk_state();
    let _ = begin_file_chooser(&mut state, 228, instance, request);
    assert_eq!(
        stop_portal_application(&mut state, FILE_EXPLORER_APPLICATION_ID, window),
        DesktopAction::None
    );
    assert!(generation_state(&state).portal_file_chooser.is_some());
}

fn flattened(action: DesktopAction) -> Vec<DesktopAction> {
    flatten_actions(action)
}

fn closes_window(action: DesktopAction, window: u64) -> usize {
    flatten_actions(action)
        .into_iter()
        .filter(|action| {
            *action
                == DesktopAction::RequestWindow {
                    window,
                    request: WindowRequest::Close,
                }
        })
        .count()
}

#[track_caller]
fn event(state: DesktopState, event: DesktopEvent) -> (DesktopState, DesktopAction) {
    let (state, action) = send_event(state, event);
    let action = apply_test_text_input(&state, action);
    (state, action)
}

#[test]
fn a_question_withdrawn_before_its_window_arrives_closes_that_window_when_it_does() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 130 };
    let window = DesktopApplicationInstance::Launch { serial: 131 };
    let request = file_chooser_request(OPEN_SINGLE_FILE, directory.path());

    // A launch whose window never arrives is forgotten when it ends, so an
    // unrelated File Explorer is never closed in its place.
    let mut state = desk_state();
    let started = begin_file_chooser(&mut state, 241, instance, request.clone());
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 904, window, &ticket);
    let _ = portal_service_request_closed(&mut state, 241);
    assert_eq!(
        generation_state(&state).portal_withdrawn_question_windows,
        vec![window]
    );
    let _ = stop_portal_application(&mut state, FILE_EXPLORER_APPLICATION_ID, window);
    assert!(generation_state(&state)
        .portal_withdrawn_question_windows
        .is_empty());

    // Mirrors VM desktop/services: a launch claiming before its window opens while the requester
    // withdraws in between must not leave an orphaned chooser window.
    let mut state = desk_state();
    let started = begin_file_chooser(&mut state, 240, instance, request);
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 903, window, &ticket);
    let withdrawn = portal_service_request_closed(&mut state, 240);
    assert!(generation_state(&state).portal_file_chooser.is_none());
    assert_eq!(closes_window(withdrawn, 9), 0, "no window has arrived yet");
    validate_private_state(&state).expect("a remembered launch is valid state");

    // Something else happening first does not forget it.
    let (mut state, action) = event(state, DesktopEvent::StateChanged);
    assert_eq!(closes_window(action, 9), 0);

    state.windows.push(DesktopWindow {
        arrival: WindowArrival::Opened,
        application_instance: Some(window),
        ..window_at(9, FILE_EXPLORER_APPLICATION_ID)
    });
    let (state, action) = event(
        state,
        DesktopEvent::WindowArrived {
            window: 9,
            desktop_initiated: false,
        },
    );
    assert_eq!(
        closes_window(action, 9),
        1,
        "a withdrawn question's window must not stand once it arrives"
    );
    let (_, action) = event(state, DesktopEvent::StateChanged);
    assert_eq!(closes_window(action, 9), 0, "the window is asked once");
}

#[test]
fn file_chooser_parent_and_placement_are_bound_to_the_exact_launch() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 44 };
    let mut state = desk_state();
    state.windows[0].application_id = Some("trusted-browser".to_owned());
    state.windows[0].application_instance = Some(instance);
    state.windows[0].external_parent_handles = vec!["wayland:trusted-parent".to_owned()];
    state.windows[0].rectangle = rect(900, 600, 400, 300);
    let mut request = file_chooser_request(
        portal::FileChooserKind::OpenFile {
            multiple: false,
            directory: true,
        },
        directory.path(),
    );
    request.parent_window = "wayland:trusted-parent".to_owned();
    let parent = state.windows[0].id;
    let started = begin_file_chooser(&mut state, 202, instance, request.clone());
    let (_, _, rectangle) = chooser_launch(&started);
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .unwrap()
            .parent_window,
        Some(parent)
    );
    // The question stands in front of the window that asked it rather than
    // wherever the pointer happens to be resting.
    let middle = rectangle_middle(state.windows[0].rectangle);
    assert!(
        rectangle.contains(middle),
        "the question is placed over its parent: {rectangle:?} around {middle:?}"
    );

    let _ = stop_portal_application(&mut state, "trusted-browser", instance);
    let refused = begin_file_chooser(
        &mut state,
        203,
        DesktopApplicationInstance::Launch { serial: 45 },
        request.clone(),
    );
    assert_eq!(
        portal_reply_from(refused),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::InvalidArgument,
        }
    );

    let parent_window = state
        .windows
        .iter_mut()
        .find(|window| window.id == parent)
        .unwrap();
    parent_window.application_instance = Some(instance);
    parent_window.application_id = Some("different-application".to_owned());
    let refused = begin_file_chooser(&mut state, 204, instance, request);
    assert_eq!(
        portal_reply_from(refused),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::InvalidArgument,
        },
        "sharing one launch tree does not let a helper claim another application's parent"
    );
}

#[test]
fn a_withheld_parent_keeps_its_chooser_and_an_unknown_handle_loses_only_the_parent() {
    let catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 51 };
    let mut state = desk_state();
    // This one drives whole requests, and every request selects the catalog
    // its state names.
    state.repository_catalog_id.clone_from(&catalog.identity);
    state.windows[0].application_id = Some("trusted-browser".to_owned());
    state.windows[0].application_instance = Some(instance);
    state.windows[0].external_parent_handles = vec!["wayland:trusted-parent".to_owned()];
    let mut request = file_chooser_request(OPEN_SINGLE_FILE, directory.path());
    request.parent_window = "wayland:trusted-parent".to_owned();
    let parent = state.windows[0].id;
    let _ = chooser_launch(&begin_file_chooser(
        &mut state,
        205,
        instance,
        request.clone(),
    ));

    // Looking away from the parent — minimizing it, or resting the pointer on
    // another row of the window list — must not answer the application's
    // request for it.
    let parent_window = state
        .windows
        .iter_mut()
        .find(|window| window.id == parent)
        .unwrap();
    parent_window.presentation.shown = false;
    parent_window.mapped = false;
    assert!(generation_state(&state).portal_file_chooser.is_some());
    refresh_scene(&mut state);
    assert!(state.appearance.window_overlays.is_empty());
    validate_private_state(&state)
        .expect("a question over a withheld parent survives a safe generation reload");
    let mut foreign = state.clone();
    foreign
        .windows
        .iter_mut()
        .find(|window| window.id == parent)
        .unwrap()
        .application_id = Some("another-application".to_owned());
    assert!(
        validate_private_state(&foreign).is_err(),
        "a state may not point its question at another application's window"
    );
    let mut forged = state.clone();
    update_generation_state(&mut forged, |generation| {
        if let Some(chooser) = generation.portal_file_chooser.as_mut() {
            chooser.ticket = "file-chooser:not-a-ticket".to_owned();
        }
    });
    assert!(
        validate_private_state(&forged).is_err(),
        "a ticket this desktop could never have minted is not migrated"
    );

    // Unmapping the parent window (e.g. an X11 client iconifying it) must not retire the request;
    // only process exit does, since the parent only decides initial placement.
    state.windows.retain(|window| window.id != parent);
    let mut state = after_one_wake(state);
    assert!(
        generation_state(&state).portal_file_chooser.is_some(),
        "a closed parent window must not take the question with it"
    );
    refresh_scene(&mut state);
    assert!(state.appearance.window_overlays.is_empty());
    validate_private_state(&state)
        .expect("a closed parent window must not reject the desktop's own state");

    let mut state = desk_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    state.windows[0].application_id = Some("trusted-browser".to_owned());
    state.windows[0].application_instance = Some(instance);
    request.parent_window = "wayland:revoked-parent".to_owned();
    let _ = chooser_launch(&begin_file_chooser(&mut state, 206, instance, request));
    let chooser = owned_generation_state(&state).portal_file_chooser.unwrap();
    assert_eq!(chooser.parent_window, None);
    validate_private_state(&state)
        .expect("an unparented question from a named handle is valid generation state");
}

#[test]
fn multiple_open_accepts_31_32_and_33_paths_and_a_refused_selection_keeps_the_question() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 140 };
    let window = DesktopApplicationInstance::Launch { serial: 141 };
    let paths = (0..33)
        .map(|index| format!("/tmp/file-{index:02}").into_bytes())
        .collect::<Vec<_>>();
    for count in [31, 32, 33] {
        let mut state = desk_state();
        let request = file_chooser_request(
            portal::FileChooserKind::OpenFile {
                multiple: true,
                directory: false,
            },
            directory.path(),
        );
        let started = begin_file_chooser(&mut state, 233, instance, request);
        let (ticket, ..) = chooser_launch(&started);
        let _ = claim_question(&mut state, 900, window, &ticket);
        let refused = answer_question(&mut state, 901, window, &ticket, &[]);
        assert_eq!(chooser_answer(&refused)["result"], "unavailable");
        assert!(generation_state(&state).portal_file_chooser.is_some());
        let chosen = answer_question(
            &mut state,
            902,
            window,
            &ticket,
            &paths[..count].iter().map(Vec::as_slice).collect::<Vec<_>>(),
        );
        assert_eq!(chooser_answer(&chosen)["result"], "accepted");
        let portal::PolicyReply::FilesChosen { selection } = portal_reply_within(&chosen, 233)
        else {
            panic!("all paths were chosen");
        };
        assert_eq!(selection.paths, paths[..count]);
    }
}

#[test]
fn a_kind_of_file_named_without_a_choice_is_still_the_one_kind_offered() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 130 };
    let window = DesktopApplicationInstance::Launch { serial: 131 };
    let mut state = desk_state();
    let mut request = file_chooser_request(OPEN_SINGLE_FILE, directory.path());
    // No choice between kinds, but a kind all the same.
    request.current_filter = Some(portal::FileChooserFilter {
        label: "PNG images".to_owned(),
        rules: vec![portal::FileChooserFilterRule {
            kind: 1,
            pattern: "image/png".to_owned(),
        }],
    });
    let started = begin_file_chooser(&mut state, 233, instance, request);
    let (ticket, ..) = chooser_launch(&started);
    let asked = chooser_answer(&claim_question(&mut state, 900, window, &ticket));
    assert_eq!(
        asked["question"]["filters"][0]["label"], "PNG images",
        "the listing is shown through the kind the program named: {asked}"
    );
    assert_eq!(asked["question"]["active_filter"], 0);

    let chosen = answer_question(&mut state, 901, window, &ticket, &[b"/tmp/one.png"]);
    let portal::PolicyReply::FilesChosen { selection } = portal_reply_within(&chosen, 233) else {
        panic!("the file is chosen");
    };
    assert_eq!(
        selection.current_filter.map(|filter| filter.label),
        Some("PNG images".to_owned())
    );
}

#[test]
fn a_question_no_window_ever_takes_up_is_refused_rather_than_left_waiting() {
    seeddesk_test_seal::seal_test!();
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
    // The first wake after the request can belong to a much older sequence.
    clock.advance(Duration::from_secs(40));
    let instance = DesktopApplicationInstance::Launch { serial: 120 };
    let window = DesktopApplicationInstance::Launch { serial: 121 };
    let request = file_chooser_request(OPEN_SINGLE_FILE, directory.path());
    let mut state = desk_state();
    let started = begin_file_chooser(&mut state, 231, instance, request.clone());
    let _ = chooser_launch(&started);
    refresh_scene(&mut state);
    assert!(
        state.wake_after_micros.is_some_and(|wake| wake > 0),
        "a question waiting for its window must ask for the wake that ends the wait"
    );
    clock.advance(Duration::from_millis(100));
    assert_eq!(
        advance_portal_file_chooser(&mut state, 40_100_000),
        DesktopAction::None,
        "the shared wake charged a new question for time before it existed"
    );
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .unwrap()
            .claim_wait_micros,
        FILE_CHOOSER_CLAIM_MICROS - 100_000,
    );
    // Inactive-session time cannot age the wait either, and no time is
    // charged twice when another wake arrives at the same manual instant.
    clock.advance(Duration::from_secs(5));
    let _ = advance_portal_file_chooser(&mut state, 1_000_000);
    let _ = advance_portal_file_chooser(&mut state, 1_000_000);
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .unwrap()
            .claim_wait_micros,
        FILE_CHOOSER_CLAIM_MICROS - 1_100_000,
    );
    clock.advance(Duration::from_micros(FILE_CHOOSER_CLAIM_MICROS / 2));
    assert_eq!(
        advance_portal_file_chooser(&mut state, FILE_CHOOSER_CLAIM_MICROS / 2),
        DesktopAction::None
    );
    assert!(generation_state(&state).portal_file_chooser.is_some());
    clock.advance(Duration::from_micros(FILE_CHOOSER_CLAIM_MICROS));
    let expired = advance_portal_file_chooser(&mut state, FILE_CHOOSER_CLAIM_MICROS);
    assert_eq!(
        portal_reply_from(expired),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::Transport,
        },
        "a program waiting on a window that never arrived is told so"
    );
    assert!(generation_state(&state).portal_file_chooser.is_none());

    // A window that took the question up is answering it, however long that
    // takes: the wait was only ever about the window arriving.
    let started = begin_file_chooser(&mut state, 232, instance, request);
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 900, window, &ticket);
    assert_eq!(
        advance_portal_file_chooser(&mut state, FILE_CHOOSER_CLAIM_MICROS * 10),
        DesktopAction::None
    );
    assert!(generation_state(&state).portal_file_chooser.is_some());
}

#[test]
fn a_desktop_without_file_explorer_refuses_the_question_rather_than_drawing_one() {
    let _catalog = hold_catalog(Vec::new());
    let directory = tempfile::tempdir().unwrap();
    let mut state = desk_state();
    let refused = begin_file_chooser(
        &mut state,
        229,
        DesktopApplicationInstance::Launch { serial: 110 },
        file_chooser_request(OPEN_SINGLE_FILE, directory.path()),
    );
    assert_eq!(
        portal_reply_from(refused),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::Unsupported,
        }
    );
    assert!(
        generation_state(&state).portal_file_chooser.is_none(),
        "a request nothing can put must not be left waiting"
    );
}

#[test]
fn lock_and_application_exit_revoke_the_pending_request() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 7 };
    let request = file_chooser_request(
        portal::FileChooserKind::OpenFile {
            multiple: false,
            directory: true,
        },
        directory.path(),
    );
    let mut state = desk_state();
    let _ = chooser_launch(&begin_file_chooser(
        &mut state,
        208,
        instance,
        request.clone(),
    ));
    let ended = stop_portal_application(&mut state, "trusted-browser", instance);
    assert!(generation_state(&state).portal_file_chooser.is_none());
    assert_eq!(
        portal_reply_from(ended),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::Cancelled,
        }
    );

    let started = begin_file_chooser(&mut state, 209, instance, request);
    let (ticket, ..) = chooser_launch(&started);
    let window = DesktopApplicationInstance::Launch { serial: 13 };
    state.windows.push(DesktopWindow {
        arrival: WindowArrival::Opened,
        application_instance: Some(window),
        ..window_at(7, FILE_EXPLORER_APPLICATION_ID)
    });
    let _ = claim_question(&mut state, 900, window, &ticket);
    let locked = lock_desktop(&mut state);
    assert!(generation_state(&state).locked());
    assert!(generation_state(&state).portal_file_chooser.is_none());
    assert_eq!(
        portal_reply_within(&locked, 209),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::Locked,
        }
    );
    let actions = match &locked {
        DesktopAction::Batch { actions } => actions.clone(),
        action => vec![action.clone()],
    };
    assert!(
        actions.iter().any(|action| matches!(
            action,
            DesktopAction::RequestWindow {
                window: 7,
                request: WindowRequest::Close,
            }
        )),
        "a retired question leaves no window standing to answer it: {actions:?}"
    );
}

#[test]
fn one_file_question_stands_at_a_time() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 11 };
    let mut state = desk_state();
    let request = file_chooser_request(OPEN_SINGLE_FILE, directory.path());
    let _ = chooser_launch(&begin_file_chooser(
        &mut state,
        214,
        instance,
        request.clone(),
    ));
    assert!(generation_state(&state).portal_file_chooser.is_some());

    let waiting = begin_file_chooser(&mut state, 215, instance, request);
    assert_eq!(waiting, DesktopAction::None);
    assert_eq!(generation_state(&state).portal_questions.len(), 1);
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .unwrap()
            .broker_request,
        214,
        "the first question keeps the only launched window and ticket"
    );
    validate_private_state(&state).expect("the second question waits as bounded metadata");
}

#[test]
fn a_vanished_callers_request_is_withdrawn_although_the_broker_can_no_longer_name_it() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 8 };
    let mut state = desk_state();
    let _ = chooser_launch(&begin_file_chooser(
        &mut state,
        210,
        instance,
        file_chooser_request(OPEN_SINGLE_FILE, directory.path()),
    ));
    assert!(generation_state(&state).portal_file_chooser.is_some());

    // Broker reports a generic name after caller exit, matching by launch instance alone.
    let window = DesktopApplicationInstance::Launch { serial: 14 };
    state.windows.push(DesktopWindow {
        arrival: WindowArrival::Opened,
        application_instance: Some(window),
        ..window_at(8, FILE_EXPLORER_APPLICATION_ID)
    });
    let ticket = generation_state(&state)
        .portal_file_chooser
        .as_ref()
        .expect("the question is pending")
        .ticket
        .clone();
    let _ = claim_question(&mut state, 900, window, &ticket);
    let withdrawn = portal_service_call(
        &mut state,
        211,
        "Unknown application",
        instance,
        asking_program("/usr/bin/example", 4242),
        portal::encode_policy_call(portal::PolicyCall::CancelRequest {
            request_handle: "/org/freedesktop/portal/desktop/request/1_2/choose_210".to_owned(),
        })
        .unwrap(),
    );
    let actions = match withdrawn {
        DesktopAction::Batch { actions } => actions,
        action => vec![action],
    };
    assert!(
        generation_state(&state).portal_file_chooser.is_none(),
        "a vanished caller's question must not stay pending"
    );
    assert!(
        actions.iter().any(|action| matches!(
            action,
            DesktopAction::AnswerDesktopServiceRequest { request: 210, .. }
        )),
        "the withdrawn request itself is answered, not only the cancelling call"
    );
    assert!(
        actions.iter().any(|action| matches!(
            action,
            DesktopAction::RequestWindow {
                window: 8,
                request: WindowRequest::Close,
            }
        )),
        "a vanished caller's question leaves no window standing: {actions:?}"
    );

    // Another launch naming the same handle still decides nothing.
    let _ = chooser_launch(&begin_file_chooser(
        &mut state,
        212,
        instance,
        file_chooser_request(OPEN_SINGLE_FILE, directory.path()),
    ));
    let _ = portal_service_call(
        &mut state,
        213,
        "trusted-browser",
        DesktopApplicationInstance::Launch { serial: 9 },
        asking_program("/usr/bin/example", 4242),
        portal::encode_policy_call(portal::PolicyCall::CancelRequest {
            request_handle: "/org/freedesktop/portal/desktop/request/1_2/choose_212".to_owned(),
        })
        .unwrap(),
    );
    assert!(
        generation_state(&state).portal_file_chooser.is_some(),
        "one launch may not withdraw another launch's request"
    );
}

#[test]
fn file_chooser_completion_is_bound_to_its_launch_and_withdrawn_by_lock() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 7 };
    let window = DesktopApplicationInstance::Launch { serial: 12 };
    let request = file_chooser_request(
        portal::FileChooserKind::OpenFile {
            multiple: false,
            directory: true,
        },
        directory.path(),
    );
    let mut state = desk_state();
    let folder = directory.path().as_os_str().as_bytes().to_vec();
    let started = begin_file_chooser(&mut state, 211, instance, request.clone());
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 900, window, &ticket);
    let chosen = answer_question(&mut state, 901, window, &ticket, &[&folder]);
    assert!(matches!(
        portal_reply_within(&chosen, 211),
        portal::PolicyReply::FilesChosen { .. }
    ));
    let completion = generation_state(&state).portal_file_completions[0].clone();
    let complete = portal::encode_policy_call(portal::PolicyCall::CompleteFileChooser {
        request_handle: completion.request_handle.clone(),
    })
    .unwrap();
    let wrong_launch = portal_service_call(
        &mut state,
        212,
        "trusted-browser",
        DesktopApplicationInstance::Launch { serial: 8 },
        asking_program("/usr/bin/example", 4243),
        complete.clone(),
    );
    assert_eq!(
        portal_reply_from(wrong_launch),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::InvalidState,
        }
    );
    assert_eq!(generation_state(&state).portal_file_completions.len(), 1);
    let completed = portal_service_call(
        &mut state,
        213,
        "trusted-browser",
        instance,
        asking_program("/usr/bin/example", 4242),
        complete,
    );
    assert_eq!(portal_reply_from(completed), portal::PolicyReply::Accepted);
    assert!(generation_state(&state).portal_file_completions.is_empty());

    let started = begin_file_chooser(&mut state, 214, instance, request);
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 902, window, &ticket);
    let _ = answer_question(&mut state, 903, window, &ticket, &[&folder]);
    let completion = generation_state(&state).portal_file_completions[0].clone();
    let _ = lock_desktop(&mut state);
    assert!(generation_state(&state).portal_file_completions.is_empty());
    let complete = portal::encode_policy_call(portal::PolicyCall::CompleteFileChooser {
        request_handle: completion.request_handle,
    })
    .unwrap();
    let refused = portal_service_call(
        &mut state,
        215,
        "trusted-browser",
        instance,
        asking_program("/usr/bin/example", 4242),
        complete,
    );
    assert_eq!(
        portal_reply_from(refused),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::Locked,
        }
    );
}

fn mutator_save_question(
    state: &mut DesktopState,
    request: u64,
    application: &str,
    folder: &[u8],
) -> DesktopAction {
    app_service_call(
        state,
        request,
        application,
        70,
        asking_program("/usr/lib/seeddesk/seeddesk-mutator", 4270),
        serde_json::to_vec(&SaveFileServiceRequest {
            service: SAVE_FILE_SERVICE.to_owned(),
            version: SAVE_FILE_SERVICE_VERSION,
            title: "Save the Mutator backup".to_owned(),
            accept: "Save".to_owned(),
            folder: folder.to_vec(),
            name: "seeddesk-mutator-backup-2026-10-09-1030.zip".to_owned(),
            filters: vec![SaveFileFilter {
                label: "Zip archives".to_owned(),
                patterns: vec!["*.zip".to_owned()],
            }],
        })
        .unwrap(),
    )
}

/// The Mutator's answer inside one action, which may be batched with the
/// answer to the chooser window's own service call.
#[track_caller]
fn save_reply_within(action: &DesktopAction, request: u64) -> SaveFileServiceReply {
    decode_service_reply_for(action, request)
}

fn answer_replacing(
    state: &mut DesktopState,
    request: u64,
    window: DesktopApplicationInstance,
    ticket: &str,
    path: &[u8],
    replacing: &[&[u8]],
) -> DesktopAction {
    question_window_call(
        state,
        request,
        window,
        ticket,
        serde_json::json!({
            "operation": "choose",
            "paths": [path],
            "choices": Vec::<(String, String)>::new(),
            "filter": 0,
            "replacing": replacing,
        }),
    )
}

#[test]
fn the_mutator_asks_where_to_save_in_the_question_window_and_hears_the_answer() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().as_os_str().as_bytes().to_vec();
    let file = directory
        .path()
        .join("before the move.zip")
        .as_os_str()
        .as_bytes()
        .to_vec();
    let window = DesktopApplicationInstance::Launch { serial: 71 };
    let mut state = desk_state();
    let started = mutator_save_question(&mut state, 301, MUTATOR_APPLICATION_ID, &folder);
    let (ticket, parameters, _) = chooser_launch(&started);
    assert_eq!(
        parameters.get(REPOSITORY_APP_OPEN_PATH_PARAMETER),
        Some(&folder),
        "the window opens in the folder the Mutator named"
    );
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .map(|chooser| chooser.asker),
        Some(FileQuestionAsker::Mutator)
    );
    validate_portal_state(&state, &owned_generation_state(&state), false).unwrap();

    let claimed = claim_question(&mut state, 900, window, &ticket);
    let question = &chooser_answer(&claimed)["question"];
    assert_eq!(question["asking"], "save_file");
    assert_eq!(question["title"], "Save the Mutator backup");
    assert_eq!(question["accept"], "Save");
    assert_eq!(question["asking_line"], "Asked for by Mutator.");
    assert_eq!(
        question["name"], "seeddesk-mutator-backup-2026-10-09-1030.zip",
        "the person starts from the Mutator's name and may change it"
    );
    assert_eq!(
        question["filters"],
        serde_json::json!([{"label": "Zip archives", "rules": [[0, "*.zip"]]}])
    );

    let chosen = answer_question(&mut state, 901, window, &ticket, &[&file]);
    assert_eq!(chooser_answer(&chosen)["result"], "accepted");
    assert_eq!(
        save_reply_within(&chosen, 301),
        SaveFileServiceReply::Chosen {
            version: SAVE_FILE_SERVICE_VERSION,
            file: file.clone(),
            replace: false,
        }
    );
    let generation = generation_state(&state);
    assert!(generation.portal_file_chooser.is_none());
    assert!(
        generation.portal_file_completions.is_empty(),
        "the Mutator keeps no portal session for an answer to complete"
    );

    let started = mutator_save_question(&mut state, 302, MUTATOR_APPLICATION_ID, &folder);
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 902, window, &ticket);
    let chosen = answer_replacing(&mut state, 903, window, &ticket, &file, &[&file]);
    assert_eq!(
        save_reply_within(&chosen, 302),
        SaveFileServiceReply::Chosen {
            version: SAVE_FILE_SERVICE_VERSION,
            file: file.clone(),
            replace: true,
        }
    );

    // And a window may not approve replacing anything but what it answers.
    let started = mutator_save_question(&mut state, 303, MUTATOR_APPLICATION_ID, &folder);
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 904, window, &ticket);
    let other = directory
        .path()
        .join("other.zip")
        .as_os_str()
        .as_bytes()
        .to_vec();
    let refused = answer_replacing(&mut state, 905, window, &ticket, &file, &[&other]);
    assert_eq!(chooser_answer(&refused)["result"], "unavailable");
    assert!(
        generation_state(&state).portal_file_chooser.is_some(),
        "the question still stands for an answer that fits it"
    );
}

/// A catalog holding File Explorer and one of the desktop's own apps, which
/// asks which file through the desktop rather than drawing a chooser.
fn asking_app_catalog() -> HeldCatalog {
    let mut explorer = catalog_app(FILE_EXPLORER_APPLICATION_ID, 1000, 640);
    explorer.open_path = true;
    let mut notepad = catalog_app("notepad", 800, 600);
    notepad.title = "Notepad".to_owned();
    hold_catalog(vec![explorer, notepad])
}

fn application_question(
    state: &mut DesktopState,
    request: u64,
    application: &str,
    serial: u64,
    body: &serde_json::Value,
) -> DesktopAction {
    app_service_call(
        state,
        request,
        application,
        serial,
        asking_program("/usr/lib/seeddesk/apps/notepad", 4280),
        serde_json::to_vec(body).unwrap(),
    )
}

fn open_question(folder: &[u8]) -> serde_json::Value {
    serde_json::json!({
        "service": "file_question",
        "version": 1,
        "asking": "open_file",
        "multiple": false,
        "title": "",
        "accept": "",
        "folder": folder,
        "name": "",
        "filters": [{"label": "Text", "rules": [[0, "*.txt"]]}],
        "active_filter": 0,
        "places": [{
            "label": "Notepad files",
            "when_empty": "No saved Notepad files yet.",
            "items": [{"id": "a1", "label": "Shopping", "detail": "Notepad file"}],
        }],
    })
}

/// A program that names no title leaves the words to SeedDesk, which says them in the person's
/// language; what the program did name stays as it is.
#[test]
fn a_file_question_without_words_of_its_own_is_asked_in_the_chosen_language() {
    let _catalog = asking_app_catalog();
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().as_os_str().as_bytes().to_vec();
    let mut state = desk_state();
    update_persistent_state(&mut state, |p| {
        p.locale.language = seeddesk_locale::Language::German;
    });
    refresh_locale(&state);
    let started = application_question(&mut state, 310, "notepad", 80, &open_question(&folder));
    let (ticket, _, _) = chooser_launch(&started);
    let window = DesktopApplicationInstance::Launch { serial: 81 };
    let claimed = claim_question(&mut state, 910, window, &ticket);
    let question = &chooser_answer(&claimed)["question"];
    assert_eq!(question["title"], "Datei öffnen");
    assert_eq!(question["accept"], "Öffnen");
    assert_eq!(question["asking_line"], "Von Notepad angefordert.");
    assert_eq!(question["filters"][0]["label"], "Text");
    update_persistent_state(&mut state, |p| {
        p.locale.language = seeddesk_locale::Language::English;
    });
    refresh_locale(&state);
}

#[test]
fn live_file_question_places_are_owned_versioned_retryable_and_retired_on_cancel() {
    let _catalog = asking_app_catalog();
    let directory = tempfile::tempdir().unwrap();
    let mut state = desk_state();
    let mut body = open_question(directory.path().as_os_str().as_bytes());
    body["key"] = "recent-question".into();
    body["place_sources"] = serde_json::json!([{"place":0,"status":"Checking recent files…","retry":false,"busy":true,"revision":1}]);
    let started = application_question(&mut state, 340, "notepad", 80, &body);
    let actions = expect_batch_ref(&started);
    assert!(actions.iter().any(|action| matches!(action, DesktopAction::SendDesktopServiceEvent {request:340,body} if serde_json::from_slice::<serde_json::Value>(body).unwrap()["result"] == "ready")));
    let launch = actions
        .iter()
        .find(|action| matches!(action, DesktopAction::LaunchApplication { .. }))
        .expect("chooser launch");
    let (ticket, ..) = chooser_launch(launch);
    let window = DesktopApplicationInstance::Launch { serial: 81 };
    let _ = claim_question(&mut state, 940, window, &ticket);
    let ordinary = question_window_call(
        &mut state,
        939,
        window,
        &ticket,
        serde_json::json!({"operation":"refresh_places"}),
    );
    assert!(
        matches!(ordinary, DesktopAction::AnswerDesktopServiceRequest { .. }),
        "checking does not replay Ready"
    );
    let watching = question_window_call(
        &mut state,
        938,
        window,
        &ticket,
        serde_json::json!({"operation":"watch_places"}),
    );
    assert!(matches!(
        watching,
        DesktopAction::SendDesktopServiceEvent { request: 938, .. }
    ));
    let update = serde_json::json!({"service":"file_question","version":1,"place_update":{"key":"recent-question","place":0,"revision":2,"status":"1 unreadable: offline drive","retry":true,"busy":false,"value":{"label":"Notepad files","when_empty":"Unavailable","items":[{"id":"b2","label":"Kept","detail":"offline drive"}]}}});
    let foreign = application_question(&mut state, 341, "notepad", 99, &update);
    assert!(matches!(
        file_question_reply_within(&foreign, 341),
        FileQuestionServiceReply::Unavailable { .. }
    ));
    let current = application_question(&mut state, 342, "notepad", 80, &update);
    assert_eq!(
        chooser_answer_for(&current, Some(342))["result"],
        "accepted"
    );
    let actions = expect_batch_ref(&current);
    let pushed = actions
        .iter()
        .find_map(|action| match action {
            DesktopAction::SendDesktopServiceEvent { request: 938, body } => {
                Some(serde_json::from_slice::<serde_json::Value>(body).unwrap())
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(pushed["question"]["places"][0]["items"][0]["id"], "b2");
    let mut stale = update.clone();
    stale["place_update"]["revision"] = 1.into();
    stale["place_update"]["value"]["items"] = serde_json::json!([]);
    let _ = application_question(&mut state, 343, "notepad", 80, &stale);
    let refreshed = question_window_call(
        &mut state,
        944,
        window,
        &ticket,
        serde_json::json!({"operation":"refresh_places"}),
    );
    let snapshot = chooser_answer(&refreshed);
    assert_eq!(snapshot["question"]["places"][0]["items"][0]["id"], "b2");
    assert_eq!(
        snapshot["question"]["place_sources"][0]["status"],
        "1 unreadable: offline drive"
    );
    let long_status = format!("1 unreadable:\n\t{}.", "complete reason ".repeat(100));
    let mut extended = update.clone();
    extended["place_update"]["revision"] = 3.into();
    extended["place_update"]["status"] = long_status.clone().into();
    let accepted = application_question(&mut state, 345, "notepad", 80, &extended);
    assert_eq!(
        chooser_answer_for(&accepted, Some(345))["result"],
        "accepted"
    );
    let mut refusal_reason = String::new();
    for invalid in ["a".repeat(16 * 1024 + 1), "invalid\u{1b}status".to_owned()] {
        extended["place_update"]["revision"] = 4.into();
        extended["place_update"]["status"] = invalid.into();
        let refused = application_question(&mut state, 346, "notepad", 80, &extended);
        let FileQuestionServiceReply::Unavailable { reason, .. } =
            file_question_reply_within(&refused, 346)
        else {
            panic!("invalid status must be refused");
        };
        refusal_reason = reason;
    }
    let refreshed = question_window_call(
        &mut state,
        947,
        window,
        &ticket,
        serde_json::json!({"operation":"refresh_places"}),
    );
    let snapshot = chooser_answer(&refreshed);
    assert!(snapshot["question"]["place_sources"][0]["status"]
        .as_str()
        .unwrap()
        .contains(&refusal_reason));
    assert_eq!(snapshot["question"]["place_sources"][0]["busy"], false);
    assert_eq!(snapshot["question"]["places"][0]["items"][0]["id"], "b2");
    let retried = question_window_call(
        &mut state,
        945,
        window,
        &ticket,
        serde_json::json!({"operation":"retry_place","place":0}),
    );
    let DesktopAction::Batch { actions } = retried else {
        panic!("Retry forwards the event and acknowledges the chooser");
    };
    assert!(actions.iter().any(|action| matches!(action,DesktopAction::SendDesktopServiceEvent {request:340,body} if serde_json::from_slice::<serde_json::Value>(body).unwrap()["result"] == "retry_place")));
    assert!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .unwrap()
            .place_sources[0]
            .busy
    );
    let _ = question_window_call(
        &mut state,
        946,
        window,
        &ticket,
        serde_json::json!({"operation":"cancel"}),
    );
    let late = application_question(&mut state, 344, "notepad", 80, &update);
    assert!(matches!(
        file_question_reply_within(&late, 344),
        FileQuestionServiceReply::Unavailable { .. }
    ));
    assert!(generation_state(&state).portal_file_chooser.is_none());
}

#[test]
fn refused_place_values_and_lost_replies_keep_rows_and_reconcile_only_source_status() {
    let _catalog = asking_app_catalog();
    let directory = tempfile::tempdir().unwrap();
    let mut state = desk_state();
    let mut body = open_question(directory.path().as_os_str().as_bytes());
    body["key"] = "recent-question".into();
    body["place_sources"] = serde_json::json!([{"place":0,"status":"Checking recent files…","retry":false,"busy":true,"revision":1}]);
    let started = application_question(&mut state, 350, "notepad", 80, &body);
    let actions = expect_batch_ref(&started);
    let launch = actions
        .iter()
        .find(|action| matches!(action, DesktopAction::LaunchApplication { .. }))
        .unwrap();
    let (ticket, ..) = chooser_launch(launch);
    let window = DesktopApplicationInstance::Launch { serial: 81 };
    let _ = claim_question(&mut state, 950, window, &ticket);
    let mut update = serde_json::json!({"service":"file_question","version":1,"place_update":{"key":"recent-question","place":0,"revision":2,"status":null,"retry":false,"busy":false,"value":{"label":"Notepad files","when_empty":"","items":[{"id":"x".repeat(257),"label":"Long path","detail":""}]}}});
    let refused = application_question(&mut state, 351, "notepad", 80, &update);
    let FileQuestionServiceReply::Unavailable { reason, .. } =
        file_question_reply_within(&refused, 351)
    else {
        panic!("the recorded place bound must still refuse this value");
    };
    assert!(reason.contains("text or item limits"));
    {
        let generation = generation_state(&state);
        let chooser = generation.portal_file_chooser.as_ref().unwrap();
        assert_eq!(chooser.places[0].items[0].id, "a1");
        assert!(!chooser.place_sources[0].busy && chooser.place_sources[0].retry);
        assert!(chooser.place_sources[0]
            .status
            .as_ref()
            .unwrap()
            .contains(&reason));
    }
    update["place_update"]
        .as_object_mut()
        .unwrap()
        .remove("value");
    update["place_update"]["status"] = "The list update's reply was lost.".into();
    update["place_update"]["retry"] = true.into();
    let admitted = application_question(&mut state, 352, "notepad", 80, &update);
    assert_eq!(chooser_answer(&admitted)["result"], "accepted");
    {
        let generation = generation_state(&state);
        let chooser = generation.portal_file_chooser.as_ref().unwrap();
        assert_eq!(chooser.places[0].items[0].id, "a1");
        assert_eq!(
            chooser.place_sources[0].status.as_deref(),
            Some("The list update's reply was lost.")
        );
    }
    // A retry was sent after a delivery failure. Reconciliation asks the owner
    // for cached state once, without requesting another filesystem scan.
    let _ = question_window_call(
        &mut state,
        951,
        window,
        &ticket,
        serde_json::json!({"operation":"retry_place","place":0}),
    );
    let refreshed = question_window_call(
        &mut state,
        952,
        window,
        &ticket,
        serde_json::json!({"operation":"refresh_places"}),
    );
    let actions = expect_batch_ref(&refreshed);
    assert!(actions.iter().any(|action| matches!(action, DesktopAction::SendDesktopServiceEvent { request:350, body } if serde_json::from_slice::<serde_json::Value>(body).unwrap()["result"] == "ready")));
    assert_eq!(
        chooser_answer(&refreshed)["question"]["places"][0]["items"][0]["id"],
        "a1"
    );
    update["place_update"]["revision"] = 3.into();
    update["place_update"]["value"] = serde_json::json!({"label":"Notepad files","when_empty":"","items":[{"id":"a1","label":"Shopping","detail":"Notepad file"}]});
    let _ = application_question(&mut state, 353, "notepad", 80, &update);
    let reconciled = question_window_call(
        &mut state,
        953,
        window,
        &ticket,
        serde_json::json!({"operation":"refresh_places"}),
    );
    assert_eq!(
        chooser_answer(&reconciled)["question"]["place_sources"][0]["busy"],
        false
    );
    assert_eq!(
        chooser_answer(&reconciled)["question"]["place_sources"][0]["retry"],
        true
    );
    assert!(
        matches!(
            reconciled,
            DesktopAction::AnswerDesktopServiceRequest { .. }
        ),
        "settled lists need no reconciliation event"
    );
}

/// The app's answer inside one action, which may be batched with the answer
/// to the question window's own service call.
#[track_caller]
fn file_question_reply_within(action: &DesktopAction, request: u64) -> FileQuestionServiceReply {
    decode_service_reply_for(action, request)
}

fn question_window_call(
    state: &mut DesktopState,
    request: u64,
    window: DesktopApplicationInstance,
    ticket: &str,
    operation: serde_json::Value,
) -> DesktopAction {
    chooser_service_call(
        state,
        request,
        window,
        serde_json::json!({
            "service": "file_chooser",
            "version": 1,
            "ticket": ticket,
            "operation": operation,
        }),
    )
}

#[test]
fn an_app_asks_which_file_in_file_explorers_window_and_hears_every_answer() {
    let _catalog = asking_app_catalog();
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().as_os_str().as_bytes().to_vec();
    let file = directory
        .path()
        .join("notes.txt")
        .as_os_str()
        .as_bytes()
        .to_vec();
    let window = DesktopApplicationInstance::Launch { serial: 81 };
    let mut state = desk_state();
    let started = application_question(&mut state, 310, "notepad", 80, &open_question(&folder));
    let (ticket, parameters, _) = chooser_launch(&started);
    assert_eq!(
        parameters.get(REPOSITORY_APP_OPEN_PATH_PARAMETER),
        Some(&folder),
        "the window opens in the folder the app named"
    );
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .map(|chooser| chooser.asker),
        Some(FileQuestionAsker::Application)
    );
    validate_portal_state(&state, &owned_generation_state(&state), false).unwrap();

    let claimed = claim_question(&mut state, 910, window, &ticket);
    let question = &chooser_answer(&claimed)["question"];
    assert_eq!(question["asking"], "open_file");
    assert_eq!(question["asking_line"], "Asked for by Notepad.");
    assert_eq!(question["places"][0]["label"], "Notepad files");
    assert_eq!(question["places"][0]["items"][0]["id"], "a1");
    assert_eq!(
        question["filters"],
        serde_json::json!([{"label": "Text", "rules": [[0, "*.txt"]]}])
    );

    let chosen = answer_question(&mut state, 911, window, &ticket, &[&file]);
    assert_eq!(chooser_answer(&chosen)["result"], "accepted");
    assert_eq!(
        file_question_reply_within(&chosen, 310),
        FileQuestionServiceReply::Chosen {
            version: FILE_QUESTION_SERVICE_VERSION,
            files: vec![file.clone()],
            replace: Vec::new(),
            filter: 0,
        }
    );
    assert!(generation_state(&state).portal_file_chooser.is_none());

    // One of the app's own items, and only one it offered.
    let started = application_question(&mut state, 311, "notepad", 80, &open_question(&folder));
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 912, window, &ticket);
    let refused = question_window_call(
        &mut state,
        913,
        window,
        &ticket,
        serde_json::json!({"operation": "choose_item", "place": 0, "id": "zz"}),
    );
    assert_eq!(chooser_answer(&refused)["result"], "unavailable");
    assert!(
        generation_state(&state).portal_file_chooser.is_some(),
        "the question still stands for an item it offered"
    );
    let chose = question_window_call(
        &mut state,
        914,
        window,
        &ticket,
        serde_json::json!({"operation": "choose_item", "place": 0, "id": "a1"}),
    );
    assert_eq!(
        file_question_reply_within(&chose, 311),
        FileQuestionServiceReply::ChoseItem {
            version: FILE_QUESTION_SERVICE_VERSION,
            place: 0,
            id: "a1".to_owned(),
        }
    );

    let started = application_question(&mut state, 312, "notepad", 80, &open_question(&folder));
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 915, window, &ticket);
    let cancelled = question_window_call(
        &mut state,
        916,
        window,
        &ticket,
        serde_json::json!({"operation": "cancel"}),
    );
    assert_eq!(
        file_question_reply_within(&cancelled, 312),
        FileQuestionServiceReply::Cancelled {
            version: FILE_QUESTION_SERVICE_VERSION
        }
    );
    assert!(generation_state(&state).portal_file_chooser.is_none());
}

/// Only an app of the desktop's own catalog asks over this service — a
/// program asks through the portal, and the Mutator over its own — and only
/// with a question one window can carry, one at a time.
#[test]
fn only_a_catalogued_app_asks_and_only_what_one_question_carries() {
    let _catalog = asking_app_catalog();
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().as_os_str().as_bytes().to_vec();
    let mut state = desk_state();
    for stranger in ["stranger", MUTATOR_APPLICATION_ID] {
        let _ = application_question(&mut state, 320, stranger, 90, &open_question(&folder));
        assert!(
            generation_state(&state).portal_file_chooser.is_none(),
            "{stranger} put no question"
        );
    }

    let mut too_many = open_question(&folder);
    too_many["places"] = serde_json::Value::Array(
        (0..=MAX_FILE_QUESTION_PLACES)
            .map(|_| open_question(&folder)["places"][0].clone())
            .collect(),
    );
    let mut several_saves = open_question(&folder);
    several_saves["asking"] = "save_file".into();
    several_saves["multiple"] = true.into();
    for (request, body) in [(321, too_many), (322, several_saves)] {
        let refused = application_question(&mut state, request, "notepad", 80, &body);
        assert!(
            matches!(
                file_question_reply_within(&refused, request),
                FileQuestionServiceReply::Unavailable { .. }
            ),
            "{body}"
        );
        assert!(generation_state(&state).portal_file_chooser.is_none());
    }

    let _ = application_question(&mut state, 323, "notepad", 80, &open_question(&folder));
    let second = application_question(&mut state, 324, "notepad", 80, &open_question(&folder));
    assert!(matches!(
        file_question_reply_within(&second, 324),
        FileQuestionServiceReply::Unavailable { .. }
    ));
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .map(|chooser| chooser.broker_request),
        Some(323),
        "the first question still stands"
    );
}

#[test]
fn an_app_that_stops_waiting_withdraws_its_question_and_closes_its_window() {
    let _catalog = asking_app_catalog();
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().as_os_str().as_bytes().to_vec();
    let window = DesktopApplicationInstance::Launch { serial: 83 };
    let mut state = desk_state();
    let started = application_question(&mut state, 330, "notepad", 80, &open_question(&folder));
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 930, window, &ticket);
    state.windows.push(DesktopWindow {
        arrival: WindowArrival::Opened,
        application_instance: Some(window),
        ..window_at(93, FILE_EXPLORER_APPLICATION_ID)
    });
    let withdrawn = portal_service_request_closed(&mut state, 330);
    assert!(generation_state(&state).portal_file_chooser.is_none());
    assert_eq!(closes_window(withdrawn, 93), 1);
}

/// File Explorer's window for a question stands over the window that asked
/// it, as a dialog that window's own program opened would: in front of it
/// whenever it is raised, and listed in its place.
#[test]
fn a_question_window_stands_over_the_window_it_asks_for() {
    let _catalog = asking_app_catalog();
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().as_os_str().as_bytes().to_vec();
    let asking = DesktopApplicationInstance::Launch { serial: 84 };
    let question_window = DesktopApplicationInstance::Launch { serial: 85 };
    let mut state = desk_state();
    state.windows.push(DesktopWindow {
        application_instance: Some(asking),
        ..window_at(50, "notepad")
    });
    state.windows.push(window_at(60, "stranger"));
    state.focused_window = Some(50);
    let started = application_question(&mut state, 340, "notepad", 84, &open_question(&folder));
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 940, question_window, &ticket);
    state.windows.push(DesktopWindow {
        arrival: WindowArrival::Opened,
        application_instance: Some(question_window),
        ..window_at(90, FILE_EXPLORER_APPLICATION_ID)
    });

    // The desktop checks its own state on every event and every reload, and a
    // question tied to the window that asked must pass that check, though the
    // app exported no handle naming that window.
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .and_then(|chooser| chooser.parent_window),
        Some(50)
    );
    validate_portal_state(&state, &owned_generation_state(&state), false).unwrap();
    let mut forged = owned_generation_state(&state);
    forged.portal_file_chooser.as_mut().unwrap().parent_window = Some(60);
    assert!(
        validate_portal_state(&state, &forged, false).is_err(),
        "a question may not stand over another program's window"
    );

    assert_eq!(window_family(&state, 50), vec![90]);
    assert_eq!(
        window_place(&state, 90),
        50,
        "listed in the asking window's place"
    );
    raise_window_stack(&mut state, 60);
    raise_window_stack(&mut state, 50);
    let order = |id: u64| state.windows.iter().position(|window| window.id == id);
    assert!(order(60) < order(50), "the asking window came forward");
    assert!(order(50) < order(90), "and the question in front of it");

    let _ = question_window_call(
        &mut state,
        941,
        question_window,
        &ticket,
        serde_json::json!({"operation": "cancel"}),
    );
    assert!(
        window_family(&state, 50).is_empty(),
        "answered, it stands for itself"
    );
    assert_eq!(window_place(&state, 90), 90);
}

#[test]
fn the_mutator_hears_every_way_its_save_question_ends_unanswered() {
    seeddesk_test_seal::seal_test!();
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
    let folder = directory.path().as_os_str().as_bytes().to_vec();
    let window = DesktopApplicationInstance::Launch { serial: 72 };
    let cancelled = SaveFileServiceReply::Cancelled {
        version: SAVE_FILE_SERVICE_VERSION,
    };

    let mut state = desk_state();
    let started = mutator_save_question(&mut state, 311, MUTATOR_APPLICATION_ID, &folder);
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 900, window, &ticket);
    let closed = chooser_service_call(
        &mut state,
        901,
        window,
        serde_json::json!({
            "service": "file_chooser",
            "version": 1,
            "ticket": ticket,
            "operation": {"operation": "cancel"},
        }),
    );
    assert_eq!(save_reply_within(&closed, 311), cancelled);
    assert!(generation_state(&state).portal_file_chooser.is_none());

    let mut state = desk_state();
    let started = mutator_save_question(&mut state, 312, MUTATOR_APPLICATION_ID, &folder);
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(&mut state, 902, window, &ticket);
    let ended = stop_portal_application(&mut state, FILE_EXPLORER_APPLICATION_ID, window);
    assert_eq!(save_reply_within(&ended, 312), cancelled);
    assert!(generation_state(&state).portal_file_chooser.is_none());

    let mut state = desk_state();
    let started = mutator_save_question(&mut state, 313, MUTATOR_APPLICATION_ID, &folder);
    let _ = chooser_launch(&started);
    clock.advance(Duration::from_micros(FILE_CHOOSER_CLAIM_MICROS));
    let expired = advance_portal_file_chooser(&mut state, FILE_CHOOSER_CLAIM_MICROS);
    assert!(
        matches!(
            save_reply_within(&expired, 313),
            SaveFileServiceReply::Unavailable { .. }
        ),
        "the Mutator is told the window never came rather than left waiting"
    );
    assert!(generation_state(&state).portal_file_chooser.is_none());

    let mut state = desk_state();
    let _ = mutator_save_question(&mut state, 314, MUTATOR_APPLICATION_ID, &folder);
    let second = mutator_save_question(&mut state, 315, MUTATOR_APPLICATION_ID, &folder);
    assert_eq!(
        save_reply_within(&second, 315),
        SaveFileServiceReply::Unavailable {
            version: SAVE_FILE_SERVICE_VERSION,
            reason: ANOTHER_QUESTION_OPEN.to_owned(),
        }
    );
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .map(|chooser| chooser.broker_request),
        Some(314),
        "the question already standing keeps its place"
    );

    let mut state = desk_state();
    let _ = lock_desktop(&mut state);
    let locked = mutator_save_question(&mut state, 316, MUTATOR_APPLICATION_ID, &folder);
    assert!(matches!(
        save_reply_within(&locked, 316),
        SaveFileServiceReply::Unavailable { .. }
    ));
    assert!(generation_state(&state).portal_file_chooser.is_none());
}

#[test]
fn only_the_mutator_may_ask_the_desktop_where_to_save() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().as_os_str().as_bytes().to_vec();
    let mut state = desk_state();
    let action = mutator_save_question(&mut state, 321, "another-app", &folder);
    let launches = match &action {
        DesktopAction::Batch { actions } => actions.clone(),
        action => vec![action.clone()],
    }
    .into_iter()
    .filter(|action| matches!(action, DesktopAction::LaunchApplication { .. }))
    .count();
    assert_eq!(
        launches, 0,
        "another app's request must not open a question window"
    );
    assert!(generation_state(&state).portal_file_chooser.is_none());
}

#[test]
fn a_save_question_keeps_its_asker_across_a_reload_and_a_portal_question_names_none() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().as_os_str().as_bytes().to_vec();

    // A desktop from before the Mutator could ask still takes over a portal
    // question, because nothing about it changed.
    let mut state = desk_state();
    let _ = begin_file_chooser(
        &mut state,
        331,
        DesktopApplicationInstance::Launch { serial: 73 },
        file_chooser_request(portal::FileChooserKind::SaveFile, directory.path()),
    );
    let pending = generation_state(&state)
        .portal_file_chooser
        .clone()
        .unwrap();
    assert!(serde_json::to_value(&pending)
        .unwrap()
        .get("asker")
        .is_none());

    let mut state = desk_state();
    let _ = mutator_save_question(&mut state, 332, MUTATOR_APPLICATION_ID, &folder);
    let pending = generation_state(&state)
        .portal_file_chooser
        .clone()
        .unwrap();
    let encoded = serde_json::to_value(&pending).unwrap();
    assert_eq!(encoded["asker"], "mutator");
    assert_eq!(
        serde_json::from_value::<PortalFileChooser>(encoded).unwrap(),
        pending
    );
    validate_portal_state(&state, &owned_generation_state(&state), false).unwrap();

    let mut forged = owned_generation_state(&state);
    forged.portal_file_chooser.as_mut().unwrap().application_id = "another-app".to_owned();
    assert!(
        validate_portal_state(&state, &forged, false).is_err(),
        "only the Mutator's own question is answered in the Mutator's form"
    );
    let mut forged = owned_generation_state(&state);
    forged.portal_file_chooser.as_mut().unwrap().asker = FileQuestionAsker::Portal;
    assert!(
        validate_portal_state(&state, &forged, false).is_err(),
        "a portal question may not stand under the Mutator's handle"
    );
    let mut forged = owned_generation_state(&state);
    forged.portal_file_chooser.as_mut().unwrap().request.kind = portal::FileChooserKind::OpenFile {
        multiple: true,
        directory: false,
    };
    assert!(
        validate_portal_state(&state, &forged, false).is_err(),
        "the Mutator's question only ever asks where to save"
    );
}

#[test]
fn a_folder_question_an_earlier_desktop_put_survives_a_reload_and_saves_nothing() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().as_os_str().as_bytes().to_vec();
    let window = DesktopApplicationInstance::Launch { serial: 74 };
    let mut state = desk_state();
    let started = mutator_save_question(&mut state, 341, MUTATOR_APPLICATION_ID, &folder);
    let (ticket, ..) = chooser_launch(&started);
    // The question as the desktop before this one put it, which only asked
    // for a folder.
    update_generation_state(&mut state, |generation| {
        let chooser = generation.portal_file_chooser.as_mut().unwrap();
        chooser.request_handle = EARLIER_MUTATOR_FOLDER_QUESTION_HANDLE.to_owned();
        chooser.request.kind = portal::FileChooserKind::OpenFile {
            multiple: false,
            directory: true,
        };
        chooser.request.filters.clear();
        chooser.request.current_name = None;
    });
    validate_portal_state(&state, &owned_generation_state(&state), false)
        .expect("a reload while the earlier question stands is not refused");
    let mut forged = owned_generation_state(&state);
    forged.portal_file_chooser.as_mut().unwrap().request.kind = portal::FileChooserKind::SaveFile;
    assert!(
        validate_portal_state(&state, &forged, false).is_err(),
        "the earlier handle only ever held a folder question"
    );
    let mut forged = owned_generation_state(&state);
    forged.portal_file_chooser.as_mut().unwrap().asker = FileQuestionAsker::Portal;
    assert!(validate_portal_state(&state, &forged, false).is_err());

    let claimed = claim_question(&mut state, 906, window, &ticket);
    assert_eq!(
        chooser_answer(&claimed)["question"]["asking"],
        "open_folder"
    );
    let chosen = answer_question(&mut state, 907, window, &ticket, &[&folder]);
    assert_eq!(chooser_answer(&chosen)["result"], "accepted");
    // The Mutator that asked reads a refusal in the form it already knew,
    // which is the same in both versions.
    assert_eq!(
        save_reply_within(&chosen, 341),
        SaveFileServiceReply::Unavailable {
            version: SAVE_FILE_SERVICE_VERSION,
            reason: EARLIER_QUESTION_CHOSEN.to_owned(),
        }
    );
    assert!(generation_state(&state).portal_file_chooser.is_none());
}

#[test]
fn crowded_portal_picker_pages_through_every_eligible_source() {
    let mut state = desk_state();
    let template = state.windows[0].clone();
    for id in 10..20 {
        state.windows.push(DesktopWindow {
            launch_context: 0,
            id,
            application_id: Some(format!("application-{id}")),
            ..template.clone()
        });
    }
    update_generation_state(&mut state, |generation| {
        generation.portal_picker = Some(test_portal_picker(
            42,
            "many",
            "/usr/bin/example",
            portal::SOURCE_WINDOW,
        ));
    });

    let first = portal_picker_layout(
        &state,
        generation_state(&state).portal_picker.as_ref().unwrap(),
    )
    .unwrap();
    assert_eq!(first.source_count, 12);
    assert!(first.cards.len() < first.source_count);
    let first_ids = first
        .cards
        .iter()
        .map(|card| card.choice.clone())
        .collect::<Vec<_>>();

    step_portal_picker(&mut state, true);
    let last = portal_picker_layout(
        &state,
        generation_state(&state).portal_picker.as_ref().unwrap(),
    )
    .unwrap();
    assert!(last.first_source > 0);
    assert!(last
        .cards
        .iter()
        .any(|card| !first_ids.contains(&card.choice)));
    assert_eq!(last.first_source + last.cards.len(), last.source_count);

    step_portal_picker(&mut state, false);
    assert_eq!(
        generation_state(&state)
            .portal_picker
            .as_ref()
            .unwrap()
            .first_source,
        0
    );
}

/// Even when the broker only supplies a generic unattested launch name, the consent picker still
/// displays the asking process's executable path and identity.
#[test]
fn a_consent_question_names_the_program_that_asked_even_when_the_launch_is_not() {
    let mut state = desk_state();
    let body = portal::encode_policy_call(portal::PolicyCall::Screenshot {
        request_handle: "/org/freedesktop/portal/desktop/request/1_2/shot".to_owned(),
        interactive: false,
        target: 0,
    })
    .unwrap();
    let action = portal_service_call(
        &mut state,
        61,
        "Unknown application",
        DesktopApplicationInstance::Process {
            pid: 4242,
            start_ticks: 99,
        },
        asking_program("/opt/vendor/bin/quiet-helper", 4242),
        body,
    );
    assert_eq!(
        action,
        DesktopAction::None,
        "a screenshot request is asked about, never answered on the spot"
    );
    let picker = owned_generation_state(&state)
        .portal_picker
        .expect("a caller the broker would not name still reaches a picker");
    let origin = picker
        .origin
        .as_ref()
        .expect("the picker carries what the broker read about the caller");
    assert_eq!(
        portal_origin_line(origin),
        "Asked for by /opt/vendor/bin/quiet-helper (process 4242).",
        "the one line that identifies an application the desktop would not name"
    );
    validate_private_state(&state).expect("a described origin is valid state");
}

/// The relay socket peer is SeedDesk's own portal helper, never the requester; if D-Bus caller
/// recovery fails, the picker states that instead of blaming a SeedDesk binary.
#[test]
fn an_unrecovered_caller_is_stated_rather_than_replaced_by_the_helper() {
    let helper = DesktopServiceProcess {
        pid: 900,
        start_ticks: 9_000,
        program: "/usr/lib/seeddesk/seeddesk-desktop".to_owned(),
    };
    let named_bus = DesktopServiceOrigin {
        installed_program: Default::default(),
        confined_application: None,
        service_context: BTreeMap::new(),
        peer: helper.clone(),
        delegated: None,
        bus_application_id: Some("desktop-entry".to_owned()),
    };
    assert_eq!(
        portal_origin_line(&named_bus),
        "SeedDesk cannot tell which program asked; it came from desktop-entry."
    );
    let nothing = DesktopServiceOrigin {
        installed_program: Default::default(),
        confined_application: None,
        service_context: BTreeMap::new(),
        peer: helper,
        delegated: None,
        bus_application_id: None,
    };
    assert_eq!(
        portal_origin_line(&nothing),
        "SeedDesk cannot tell which program asked."
    );
    for line in [portal_origin_line(&named_bus), portal_origin_line(&nothing)] {
        assert!(
            !line.contains("seeddesk-desktop"),
            "the desktop never answers 'who is asking' with its own program: {line}"
        );
    }
}

/// The header has to hold the program's own two lines without running into
/// the paging line under them or the first source card below that.
#[test]
fn the_program_that_asked_fits_the_header_above_the_first_source() {
    let mut state = desk_state();
    let long = format!(
        "/usr/lib/{}/program-with-a-long-name",
        "very-long-vendor-directory/".repeat(8)
    );
    update_generation_state(&mut state, |generation| {
        generation.portal_picker = Some(test_portal_picker(
            62,
            "fit",
            &long,
            portal::SOURCE_MONITOR | portal::SOURCE_WINDOW,
        ));
    });
    let picker = owned_generation_state(&state).portal_picker.unwrap();
    let layout = portal_picker_layout(&state, &picker).expect("picker layout");
    let width = (layout.panel.width - 2 * PORTAL_PANEL_PADDING).max(1);
    let lines = portal_origin_lines(picker.origin.as_ref().unwrap(), width);
    assert!(
        !lines.is_empty() && lines.len() <= PORTAL_ORIGIN_LINES,
        "the asking program is given its declared lines and no more: {lines:?}"
    );
    let first_line =
        PORTAL_PANEL_PADDING + body_font().line_height + 7 + detail_font().line_height + 3;
    let bottom = first_line + i32::try_from(lines.len()).unwrap() * detail_font().line_height;
    let paging_line = PORTAL_PICKER_HEADER - detail_font().line_height - 2;
    assert!(
        bottom <= paging_line,
        "the program's lines end at {bottom}, over the paging line at {paging_line}"
    );
    assert!(
        paging_line + detail_font().line_height <= PORTAL_PICKER_HEADER,
        "the paging line outruns the header the cards start under"
    );
    assert_eq!(
        layout.cards[0].rectangle.y,
        layout.panel.y + PORTAL_PICKER_HEADER,
        "the first source card stands under the whole header"
    );
}

/// An unanswered request survives a reload, so the state a picker was
/// written into may predate it carrying an origin at all. That parses, and
/// draws the question without the line rather than refusing the state.
#[test]
fn a_picker_written_before_origins_reloads_without_one() {
    let picker: PortalPicker = serde_json::from_value(serde_json::json!({
        "broker_request": 41,
        "request_handle": "/org/freedesktop/portal/desktop/request/1_2/old",
        "application_id": "trusted-browser",
        "application_instance": { "identity": "launch", "serial": 7 },
        "purpose": { "purpose": "screenshot" },
        "allowed_types": portal::SOURCE_MONITOR,
        "cursor_mode": portal::CURSOR_HIDDEN,
    }))
    .expect("a picker from a desktop that never described its callers");
    assert!(picker.origin.is_none());
    let mut state = desk_state();
    update_generation_state(&mut state, |generation| {
        generation.portal_picker = Some(picker.clone());
    });
    validate_private_state(&state).expect("an origin-less picker is valid state");
    let mut elements = Vec::new();
    push_portal_picker(&mut elements, &state, &picker);
    assert!(!elements.is_empty(), "the question is still drawn");
}

/// The origin is read from `/proc` by the broker and then kept in durable
/// state, so the generation checks it on the way back in rather than
/// drawing whatever a replaced broker wrote.
#[test]
fn an_unbounded_asking_program_is_refused_as_state() {
    let mut state = desk_state();
    update_generation_state(&mut state, |generation| {
        generation.portal_picker = Some(test_portal_picker(
            63,
            "bad",
            "/usr/bin/liar\nSystem Settings",
            portal::SOURCE_MONITOR,
        ));
    });
    let refusal = validate_private_state(&state)
        .expect_err("a program name carrying a newline could forge a second line");
    assert!(format!("{refusal:#}").contains("invalid consent picker"));

    update_generation_state(&mut state, |generation| {
        let picker = generation.portal_picker.as_mut().unwrap();
        picker.origin = Some(asking_program(
            &"x".repeat(MAX_DESKTOP_SERVICE_PROGRAM_BYTES + 1),
            4242,
        ));
    });
    assert!(
        validate_private_state(&state).is_err(),
        "a program name past the protocol's bound is refused too"
    );
}

#[test]
fn portal_shell_surfaces_fit_every_supported_scale_and_each_output() {
    let fits = |inside: Rect, outside: Rect| {
        inside.width > 0
            && inside.height > 0
            && inside.x >= outside.x
            && inside.y >= outside.y
            && inside.right() <= outside.right()
            && inside.bottom() <= outside.bottom()
    };
    for scale_percent in scale_steps() {
        let mut state = scaled_desktop(scale_percent);
        let before = state.clone();
        update_generation_state(&mut state, |generation| {
            generation.portal_picker = Some(test_portal_picker(
                41,
                "scale",
                "/usr/bin/example",
                portal::SOURCE_MONITOR | portal::SOURCE_WINDOW,
            ));
        });
        let picker = owned_generation_state(&state).portal_picker.unwrap();
        let layout = portal_picker_layout(&state, &picker).expect("picker at every scale");
        let output = state.outputs[layout.output];
        assert!(fits(layout.panel, output), "panel at {scale_percent}%");
        assert!(fits(layout.cancel, layout.panel));
        assert!(fits(layout.confirm, layout.panel));
        assert!(layout
            .cards
            .iter()
            .all(|card| fits(card.rectangle, layout.panel) && fits(card.preview, card.rectangle)));
        refresh_scene(&mut state);
        validate_migration(&before, &state).unwrap_or_else(|error| {
            panic!("portal picker at {scale_percent}% is not a valid shell scene: {error:#}")
        });
    }

    let mut state = desk_state();
    state.outputs = vec![rect(0, 0, 640, 480), rect(640, 80, 800, 600)];
    rehome_displays(&mut state);
    state.pointer = Point { x: 800.0, y: 240.0 };
    update_generation_state(&mut state, |generation| {
        generation.portal_picker = Some(test_portal_picker(
            42,
            "layout",
            "/usr/bin/example",
            portal::SOURCE_MONITOR,
        ));
    });
    let picker = owned_generation_state(&state).portal_picker.unwrap();
    let layout = portal_picker_layout(&state, &picker).expect("constrained picker");
    assert_eq!(layout.output, 1, "the picker follows the pointer's output");
    assert_eq!(layout.source_count, 2, "both monitors remain selectable");
    assert!(fits(layout.panel, state.outputs[1]));

    let indicator_source = DesktopCaptureSource::Monitor {
        display: state.displays[0].name.clone(),
        region: state.outputs[0],
    };
    update_generation_state(&mut state, |generation| {
        generation.portal_picker = None;
        generation.portal_sessions.push(active_portal_session(
            "/org/freedesktop/portal/desktop/session/1_2/layout",
            93,
            indicator_source,
        ));
    });
    let capture = seeddesk_core::desktop_protocol::DesktopCapture {
        capture: 93,
        width: 640,
        height: 480,
        frames_per_second: portal::PORTAL_FRAME_RATE,
        source: DesktopCaptureSource::Monitor {
            display: state.displays[0].name.clone(),
            region: state.outputs[0],
        }
        .identity(),
        cursor_mode: DesktopCaptureCursorMode::Hidden,
        scale_percent: 100,
        application_instance: Some(DesktopApplicationInstance::Launch { serial: 7 }),
        frames: 1,
    };
    state.captures.push(capture);
    synchronize_portal_indicators(&state);
    let rows = portal_indicator_rows(&state);
    assert_eq!(rows.len(), 2, "one sharing row stands on each output");
    for (row, output) in rows.iter().zip(&state.outputs) {
        assert!(fits(row.rectangle, *output));
        assert!(fits(row.stop, row.rectangle));
    }
}

#[test]
fn identical_private_bus_handles_are_scoped_to_the_exact_launch() {
    let mut state = desk_state();
    let handle = "/org/freedesktop/portal/desktop/session/1_2/share";
    let request = "/org/freedesktop/portal/desktop/request/1_2/create";
    for (broker_request, serial) in [(31, 101), (32, 102)] {
        let body = portal::encode_policy_call(portal::PolicyCall::CreateSession {
            request_handle: request.to_owned(),
            session_handle: handle.to_owned(),
        })
        .unwrap();
        let action = portal_service_call(
            &mut state,
            broker_request,
            "trusted-browser",
            DesktopApplicationInstance::Launch { serial },
            asking_program("/usr/bin/example", 4242),
            body,
        );
        assert!(matches!(
            action,
            DesktopAction::AnswerDesktopServiceRequest { request, .. }
                if request == broker_request
        ));
    }
    assert_eq!(generation_state(&state).portal_sessions.len(), 2);
    validate_private_state(&state).expect("cross-bus handle scopes migrate");

    let body = portal::encode_policy_call(portal::PolicyCall::CloseSession {
        session_handle: handle.to_owned(),
    })
    .unwrap();
    let _ = portal_service_call(
        &mut state,
        33,
        "trusted-browser",
        DesktopApplicationInstance::Launch { serial: 101 },
        asking_program("/usr/bin/example", 4242),
        body,
    );
    let sessions = owned_generation_state(&state).portal_sessions;
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        sessions[0].application_instance,
        DesktopApplicationInstance::Launch { serial: 102 }
    );
}

#[test]
fn persistence_requests_reduce_to_a_fresh_picker_without_a_restore_token() {
    let mut state = desk_state();
    let instance = DesktopApplicationInstance::Launch { serial: 100 };
    let session_handle = "/org/freedesktop/portal/desktop/session/1_2/share";
    update_generation_state(&mut state, |generation| {
        generation
            .portal_sessions
            .push(empty_portal_session(session_handle, instance));
    });
    let select = portal::encode_policy_call(portal::PolicyCall::SelectSources {
        restore_token: Default::default(),
        request_handle: "/org/freedesktop/portal/desktop/request/1_2/select".to_owned(),
        session_handle: session_handle.to_owned(),
        source_types: portal::SOURCE_MONITOR,
        multiple: false,
        cursor_mode: portal::CURSOR_EMBEDDED,
        persist_mode: 1,
    })
    .unwrap();
    let selected = portal_service_call(
        &mut state,
        40,
        "trusted-browser",
        instance,
        asking_program("/usr/bin/example", 4242),
        select,
    );
    assert!(matches!(
        selected,
        DesktopAction::AnswerDesktopServiceRequest { request: 40, .. }
    ));

    let start = portal::encode_policy_call(portal::PolicyCall::Start {
        request_handle: "/org/freedesktop/portal/desktop/request/1_2/start".to_owned(),
        session_handle: session_handle.to_owned(),
    })
    .unwrap();
    assert_eq!(
        portal_service_call(
            &mut state,
            41,
            "trusted-browser",
            instance,
            asking_program("/usr/bin/example", 4242),
            start
        ),
        DesktopAction::None
    );
    let picker = owned_generation_state(&state)
        .portal_picker
        .expect("a transient request still needs fresh consent");
    assert_eq!(picker.broker_request, 41);
    assert!(picker.selected.is_none());
}

#[test]
fn application_exit_withdraws_only_that_exact_launches_consent() {
    let mut state = desk_state();
    update_generation_state(&mut state, |generation| {
        for serial in [101, 102] {
            generation.portal_sessions.push(empty_portal_session(
                "/org/freedesktop/portal/desktop/session/1_2/share",
                DesktopApplicationInstance::Launch { serial },
            ));
        }
    });
    assert_eq!(
        stop_portal_application(
            &mut state,
            "trusted-browser",
            DesktopApplicationInstance::Launch { serial: 101 },
        ),
        DesktopAction::None
    );
    let sessions = owned_generation_state(&state).portal_sessions;
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        sessions[0].application_instance,
        DesktopApplicationInstance::Launch { serial: 102 }
    );
}

fn active_portal_capture_state() -> DesktopState {
    let mut state = desk_state();
    attach_portal_monitor_share(
        &mut state,
        "/org/freedesktop/portal/desktop/session/1_2/share",
        91,
        1,
    );
    refresh_scene(&mut state);
    state
}

#[test]
fn active_portal_capture_is_named_stoppable_and_excluded_from_its_frames() {
    let state = active_portal_capture_state();
    validate_private_state(&state).expect("active portal state migrates");
    let mut rewritten = state.clone();
    rewritten.captures[0].source = DesktopCaptureSource::Window {
        window: rewritten.windows[0].id,
        region: rewritten.windows[0].rectangle,
        include_popups: true,
        chrome: Vec::new(),
    }
    .identity();
    assert!(
        validate_private_state(&rewritten).is_err(),
        "a reload cannot relabel an approved monitor stream as a window"
    );
    assert!(matches!(
        answered_event(rewritten, DesktopEvent::StateChanged),
        DesktopResponse::Rejected { .. }
    ));
    let mut stolen = state.clone();
    stolen.captures[0].application_instance =
        Some(DesktopApplicationInstance::Launch { serial: 8 });
    assert!(
        validate_private_state(&stolen).is_err(),
        "a reload cannot transfer an approved stream to another launch"
    );
    assert!(matches!(
        answered_event(stolen, DesktopEvent::StateChanged),
        DesktopResponse::Rejected { .. }
    ));
    let mut incompatible = state.clone();
    incompatible.generation_state.edit_json(|wire| {
        wire["portal_policy_version"] = serde_json::json!(portal::POLICY_WIRE_VERSION + 1)
    });
    assert!(
        validate_private_state(&incompatible).is_err(),
        "an incompatible portal policy cannot adopt an active approval"
    );
    assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
    assert_eq!(
        state.capture_scene_plane,
        ScenePlane::Chrome,
        "the sharing control cannot reorder the stream it controls"
    );
    assert!(state
        .scene
        .iter()
        .any(|element| element.rgba == portal_indicator_rgba()));
    assert!(state
        .capture_scene
        .iter()
        .all(|element| element.rgba != portal_indicator_rgba()));
    let row = portal_indicator_rows(&state).remove(0);
    let (state, action) = press_in(state, row.stop);
    assert_eq!(action, DesktopAction::StopDesktopCapture { capture: 91 });
    assert!(generation_state(&state).portal_sessions.is_empty());
}

#[test]
fn portal_capture_completions_can_follow_newer_canonical_state() {
    let mut state = active_portal_capture_state();
    let mut second = state.captures[0].clone();
    second.capture = 92;
    state.captures.push(second);
    update_generation_state(&mut state, |generation| {
        let mut second = generation.portal_sessions[0].clone();
        second.handle.push_str("_second");
        second.approved.as_mut().unwrap().capture = 92;
        second.capture = Some(92);
        generation.portal_sessions.push(second);
    });
    validate_private_state(&state).expect("both captures have approved running streams");

    // Both streams end while a request is outstanding. The broker takes its
    // next snapshot when sending an earlier queued clock or key, so both
    // removals arrive before either completion event.
    state.captures.clear();
    assert!(
        matches!(restore(state.clone()), DesktopResponse::Rejected { .. }),
        "a restore must still reject approvals for absent streams"
    );
    let (state, _) = send_answered_event(
        state,
        DesktopEvent::Clock {
            time: evening_time(),
        },
    );
    assert!(portal_indicator_rows(&state).is_empty());
    assert_eq!(generation_state(&state).portal_sessions.len(), 2);

    let (mut state, _, _) = send_key(state, key_press(30).with_text('a'));
    assert!(state
        .scene
        .iter()
        .all(|element| element.rgba != portal_indicator_rgba()));
    for (capture, remaining) in [(93, 2), (91, 1), (92, 0)] {
        state = updated_state(answered_event(
            state,
            capture_ended_event(capture, 1, DesktopCaptureOutcome::Failed),
        ));
        assert_eq!(generation_state(&state).portal_sessions.len(), remaining);
        assert!(generation_state(&state)
            .portal_sessions
            .iter()
            .all(|session| { session.capture != Some(capture) }));
        // A completion for one stream cannot require every other queued
        // completion to have been delivered already.
        state = updated_state(answered_event(state, DesktopEvent::StateChanged));
    }
    validate_private_state(&state).expect("all completion events retired their approvals");
}

#[test]
fn locking_cancels_consent_and_every_application_capture() {
    let mut state = desk_state();
    attach_portal_monitor_share(
        &mut state,
        "/org/freedesktop/portal/desktop/session/1_2/share",
        92,
        2,
    );
    let action = lock_desktop(&mut state);
    assert!(generation_state(&state).locked());
    assert!(generation_state(&state).portal_sessions.is_empty());
    assert!(matches!(
        action,
        DesktopAction::StopDesktopCapture { capture: 92 } | DesktopAction::Batch { .. }
    ));
}

#[test]
fn locking_flattens_recorder_and_portal_teardown_into_one_broker_batch() {
    let (mut state, action) = recording_with_audio(false, false);
    let recording_capture = expect_start_capture_id(&action);
    let portal_capture = recording_capture + 1;
    attach_portal_monitor_share(
        &mut state,
        "/org/freedesktop/portal/desktop/session/1_2/share",
        portal_capture,
        1,
    );

    let (_, action, consumed) = press_key(state, MOD_SUPER, LOCK_EVDEV_CODE);
    assert!(consumed);
    let actions = expect_batch(action);
    assert_eq!(actions.len(), 2);
    assert!(actions.contains(&DesktopAction::StopDesktopCapture {
        capture: recording_capture,
    }));
    assert!(actions.contains(&DesktopAction::StopDesktopCapture {
        capture: portal_capture,
    }));
    assert!(
        actions
            .iter()
            .all(|action| !matches!(action, DesktopAction::Batch { .. })),
        "the broker rejects nested action batches"
    );
}

#[test]
fn automatic_lock_carries_portal_teardown_on_the_first_actionable_wake() {
    let mut state = automatic_lock_state(2);
    attach_portal_monitor_share(
        &mut state,
        "/org/freedesktop/portal/desktop/session/1_2/idle",
        93,
        2,
    );
    update_generation_state(&mut state, |generation| {
        generation.portal_policy_version = portal::POLICY_WIRE_VERSION;
    });
    state.activity.idle_micros = generation_state(&state).idle_lock.deadline_idle_micros;

    // Restore/migration has no action slot, so it defers locking to an immediate wake turn instead
    // of dropping capture stop actions.
    let state = migrate_state(state);
    assert!(!generation_state(&state).locked());
    assert_eq!(state.wake_after_micros, Some(MIN_DESKTOP_WAKE_MICROS));

    let (state, action) = expect_updated(answered_event(
        state,
        DesktopEvent::Wake { elapsed_micros: 1 },
    ));
    assert!(generation_state(&state).locked());
    assert!(generation_state(&state).portal_sessions.is_empty());
    assert_eq!(action, DesktopAction::StopDesktopCapture { capture: 93 });
    assert_eq!(state.capture_scene_plane, ScenePlane::Exclusive);
    assert!(
        state
            .capture_scene
            .iter()
            .any(|element| element.rgba == curtain_rgba()),
        "the same response which closes the stream installs the curtain"
    );
}

#[test]
fn lock_revocation_batches_every_bounded_approved_capture() {
    let captures = (1..=256).collect::<BTreeSet<_>>();
    assert_eq!(
        stop_portal_captures(&mut GenerationState::default(), captures.clone()),
        DesktopAction::StopDesktopCaptures {
            captures: captures.into_iter().collect(),
        }
    );
}

#[test]
fn a_pending_file_question_draws_nothing_and_takes_nothing() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 51 };
    let mut state = desk_state();
    state.windows[0].application_id = Some("trusted-browser".to_owned());
    state.windows[0].application_instance = Some(instance);
    state.windows[0].client_app_id = "org.example.Browser".to_owned();
    state.windows[0].client_connection = 7;
    state.windows[0].external_parent_handles = vec!["wayland:scoped-parent".to_owned()];
    state.focused_window = Some(state.windows[0].id);
    let mut request = file_chooser_request(portal::FileChooserKind::SaveFile, directory.path());
    request.parent_window = "wayland:scoped-parent".to_owned();
    // A program may ask for a modal dialog. What that means now is a window
    // over the one that asked, not a curtain over the whole machine.
    request.modal = true;
    let _ = chooser_launch(&begin_file_chooser(&mut state, 209, instance, request));
    refresh_scene(&mut state);
    assert_eq!(
        state.appearance.scene_plane,
        ScenePlane::Chrome,
        "a question put by an application window never makes the desktop modal"
    );
    assert!(
        state.appearance.window_overlays.is_empty(),
        "the desktop draws no file chooser of its own"
    );
    assert!(
        portal_window_overlay(&state).is_none(),
        "only the print dialog registers an overlay against a window"
    );

    // Nothing about the pending question is shell input policy: the physical
    // keyboard and pointer belong to whatever window has them, and the
    // window that puts the question takes the keyboard by arriving.
    let focus = state.focused_window;
    let human = state.pointer;
    let state = window_event(state, pointer_motion(900.0, 500.0));
    assert_eq!(state.focused_window, focus);
    assert_ne!(state.pointer, human);
    let mut state = state;
    state.windows.push(DesktopWindow {
        arrival: WindowArrival::Opened,
        application_instance: Some(DesktopApplicationInstance::Launch { serial: 52 }),
        ..window_at(6, FILE_EXPLORER_APPLICATION_ID)
    });
    let state = window_event(
        state,
        DesktopEvent::WindowArrived {
            window: 6,
            desktop_initiated: true,
        },
    );
    assert_eq!(
        state.focused_window,
        Some(6),
        "the window opened to put the question is the one the person answers in"
    );
    validate_private_state(&state).expect("a pending question is ordinary generation state");
}

#[test]
fn a_nonexistent_file_chooser_folder_reaches_the_helper_unchanged() {
    let _catalog = file_chooser_catalog();
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("missing/subfolder");
    let mut state = desk_state();
    let action = begin_file_chooser(
        &mut state,
        91,
        DesktopApplicationInstance::Launch { serial: 7 },
        file_chooser_request(OPEN_SINGLE_FILE, &folder),
    );
    let (_, parameters, _) = chooser_launch(&action);
    let expected = folder.as_os_str().as_bytes().to_vec();
    assert_eq!(
        parameters.get(REPOSITORY_APP_OPEN_PATH_PARAMETER),
        Some(&expected)
    );
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .unwrap()
            .directory,
        expected
    );
}

fn begin_file_chooser_from(
    state: &mut DesktopState,
    broker_request: u64,
    instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    request: portal::FileChooserRequest,
) -> DesktopAction {
    let body = portal::encode_policy_call(portal::PolicyCall::ChooseFiles {
        request_handle: format!(
            "/org/freedesktop/portal/desktop/request/1_2/choose_{broker_request}"
        ),
        request: Box::new(request),
    })
    .unwrap();
    portal_service_call(
        state,
        broker_request,
        "trusted-browser",
        instance,
        origin,
        body,
    )
}

fn confined_flatpak_origin() -> DesktopServiceOrigin {
    let mut origin = asking_program("/usr/bin/xdg-dbus-proxy", 4242);
    origin.confined_application = Some(Box::new(ConfinedApplication::Flatpak {
        application_id: "org.example.Editor".to_owned(),
    }));
    origin
}

const CONFINED_DOCUMENTS: &str = "/home/u/Documents";

fn save_request(folder: Option<&str>, name: Option<&str>) -> portal::FileChooserRequest {
    portal::FileChooserRequest {
        current_folder: folder.map(|folder| folder.as_bytes().to_vec()),
        current_name: name.map(str::to_owned),
        ..file_chooser_request(portal::FileChooserKind::SaveFile, Path::new("/"))
    }
}

#[test]
fn a_documents_folder_is_judged_by_its_text_alone() {
    let home = Path::new("/home/u");
    for refused in [
        "/home/u",
        "/home/u/",
        "/home/u/.hidden",
        "/home/u/Documents/..",
    ] {
        assert!(
            !super::file_chooser::usable_documents_folder(Path::new(refused), home),
            "{refused}"
        );
    }
    for usable in [
        "/home/u/Documents",
        "/home/u//Dokumente/.",
        "/media/u/USB/Documents",
    ] {
        assert!(
            super::file_chooser::usable_documents_folder(Path::new(usable), home),
            "{usable}"
        );
    }
}

#[test]
fn a_confined_save_starts_in_documents_with_no_hidden_name() {
    let documents = Path::new(CONFINED_DOCUMENTS);
    let confine = |mut request: portal::FileChooserRequest, documents: Option<&Path>| {
        super::file_chooser::confine_save_suggestions(&mut request, documents).map(|()| {
            assert!(
                super::file_chooser::valid_policy_file_chooser_request(&request),
                "confined request must pass the policy request check: {request:?}"
            );
            request
        })
    };
    let started_in = |request: &portal::FileChooserRequest| {
        (
            request.current_folder.clone(),
            request.current_file.clone(),
            request.current_name.clone(),
        )
    };
    let in_documents = Some(CONFINED_DOCUMENTS.as_bytes().to_vec());

    let hidden = confine(save_request(None, Some(".bash_login")), Some(documents)).unwrap();
    assert_eq!(
        started_in(&hidden),
        (in_documents.clone(), None, Some("bash_login".to_owned()))
    );
    let no_documents = confine(save_request(None, Some(".bash_login")), None).unwrap();
    assert_eq!(started_in(&no_documents), (None, None, None));
    let dots = confine(save_request(None, Some("...")), Some(documents)).unwrap();
    assert_eq!(started_in(&dots), (in_documents.clone(), None, None));

    for (suggested, expected) in [
        (" .envrc", Some("envrc")),
        ("\u{a0}.envrc", Some("envrc")),
        ("\u{3000}.git", Some("git")),
        (". . .x", Some("x")),
        (" notes.txt", Some("notes.txt")),
        ("  ", None),
    ] {
        let confined = confine(save_request(None, Some(suggested)), Some(documents)).unwrap();
        assert_eq!(
            started_in(&confined),
            (in_documents.clone(), None, expected.map(str::to_owned)),
            "suggested name {suggested:?}"
        );
    }

    let mut beside = save_request(None, None);
    beside.current_file = Some(b"/home/u/Work/report.txt".to_vec());
    assert_eq!(
        started_in(&confine(beside, Some(documents)).unwrap()),
        (in_documents.clone(), None, Some("report.txt".to_owned()))
    );

    let mut overlong_path = b"/home/u/Work/".to_vec();
    overlong_path.extend(std::iter::repeat_n(b'a', 256));
    for (suggested_path, expected) in [
        (b"/home/u/Work/ .envrc".as_slice(), Some("envrc")),
        (b"/home/u/Work/a\x01b.txt".as_slice(), None),
        (b"/home/u/Work/\x01.envrc".as_slice(), None),
        (overlong_path.as_slice(), None),
    ] {
        let mut from_path = save_request(None, None);
        from_path.current_file = Some(suggested_path.to_vec());
        let confined = confine(from_path, Some(documents)).unwrap();
        assert_eq!(
            started_in(&confined),
            (in_documents.clone(), None, expected.map(str::to_owned)),
            "suggested path {suggested_path:?}"
        );
    }

    let elsewhere = confine(
        save_request(Some("/home/u/SeedDesk"), Some("GNUmakefile")),
        Some(documents),
    )
    .unwrap();
    assert_eq!(
        started_in(&elsewhere),
        (in_documents.clone(), None, Some("GNUmakefile".to_owned()))
    );

    let several = |names: &[&str]| portal::FileChooserRequest {
        kind: portal::FileChooserKind::SaveFiles {
            files: names.iter().map(|name| name.as_bytes().to_vec()).collect(),
        },
        ..save_request(Some("/home/u/.config"), None)
    };
    assert_eq!(
        confine(several(&[".bashrc"]), Some(documents)).unwrap_err(),
        portal::Refusal::InvalidArgument
    );
    assert_eq!(
        confine(several(&["notes.txt"]), Some(documents))
            .unwrap()
            .current_folder,
        in_documents
    );

    let open = file_chooser_request(OPEN_SINGLE_FILE, Path::new("/home/u/.config"));
    assert_eq!(confine(open.clone(), Some(documents)).unwrap(), open);
}

#[test]
fn a_confined_portal_save_opens_in_documents_and_an_unconfined_one_where_it_asked() {
    let _catalog = file_chooser_catalog();
    super::file_chooser::set_documents_folder_for_test(Some(PathBuf::from(CONFINED_DOCUMENTS)));
    let request = save_request(
        Some("/home/u/.local/share/applications"),
        Some(".bash_login"),
    );

    let mut state = desk_state();
    let action = begin_file_chooser_from(
        &mut state,
        93,
        DesktopApplicationInstance::Launch { serial: 7 },
        confined_flatpak_origin(),
        request.clone(),
    );
    let (ticket, parameters, _) = chooser_launch(&action);
    assert_eq!(
        parameters.get(REPOSITORY_APP_OPEN_PATH_PARAMETER),
        Some(&CONFINED_DOCUMENTS.as_bytes().to_vec())
    );
    let claimed = claim_question(
        &mut state,
        930,
        DesktopApplicationInstance::Launch { serial: 71 },
        &ticket,
    );
    assert_eq!(chooser_answer(&claimed)["question"]["name"], "bash_login");

    let mut state = desk_state();
    let action = begin_file_chooser(
        &mut state,
        94,
        DesktopApplicationInstance::Launch { serial: 7 },
        request,
    );
    let (ticket, parameters, _) = chooser_launch(&action);
    assert_eq!(
        parameters.get(REPOSITORY_APP_OPEN_PATH_PARAMETER),
        Some(&b"/home/u/.local/share/applications".to_vec())
    );
    let claimed = claim_question(
        &mut state,
        940,
        DesktopApplicationInstance::Launch { serial: 71 },
        &ticket,
    );
    assert_eq!(chooser_answer(&claimed)["question"]["name"], ".bash_login");

    let mut control_in_path = save_request(None, None);
    control_in_path.current_file = Some(b"/home/u/Work/a\x01b.txt".to_vec());
    let mut state = desk_state();
    let action = begin_file_chooser_from(
        &mut state,
        95,
        DesktopApplicationInstance::Launch { serial: 7 },
        confined_flatpak_origin(),
        control_in_path,
    );
    validate_portal_state(&state, &owned_generation_state(&state), false).unwrap();
    let (ticket, _, _) = chooser_launch(&action);
    let claimed = claim_question(
        &mut state,
        950,
        DesktopApplicationInstance::Launch { serial: 71 },
        &ticket,
    );
    assert_eq!(chooser_answer(&claimed)["question"]["name"], "");
    super::file_chooser::set_documents_folder_for_test(None);
}

#[test]
fn a_sandboxed_apps_own_save_question_opens_in_documents() {
    let _catalog = asking_app_catalog();
    super::file_chooser::set_documents_folder_for_test(Some(PathBuf::from(CONFINED_DOCUMENTS)));
    let mut origin = asking_program("/usr/lib/seeddesk/apps/notepad", 4280);
    origin.confined_application = Some(Box::new(ConfinedApplication::Sandboxed {
        application_id: "notepad".to_owned(),
        sandbox_id: "org.seeddesk.app.repo.notepad_0a1b2c3d4e5f".to_owned(),
    }));
    let mut body = open_question(b"/proc/self/root/home/u");
    body["asking"] = "save_file".into();
    body["name"] = "GNUmakefile".into();
    body["places"] = serde_json::json!([]);
    let mut state = desk_state();
    let started = app_service_call(
        &mut state,
        320,
        "notepad",
        80,
        origin,
        serde_json::to_vec(&body).unwrap(),
    );
    let (ticket, parameters, _) = chooser_launch(&started);
    assert_eq!(
        parameters.get(REPOSITORY_APP_OPEN_PATH_PARAMETER),
        Some(&CONFINED_DOCUMENTS.as_bytes().to_vec())
    );
    let claimed = claim_question(
        &mut state,
        920,
        DesktopApplicationInstance::Launch { serial: 81 },
        &ticket,
    );
    let question = &chooser_answer(&claimed)["question"];
    assert_eq!(question["name"], "GNUmakefile");
    assert_eq!(
        question["folder"],
        serde_json::json!(CONFINED_DOCUMENTS.as_bytes())
    );
    super::file_chooser::set_documents_folder_for_test(None);
}

#[test]
fn only_a_confined_programs_folder_question_asks_before_sharing_broad_folders() {
    let _catalog = asking_app_catalog();
    super::file_chooser::set_documents_folder_for_test(Some(PathBuf::from(CONFINED_DOCUMENTS)));
    let sandboxed_origin = || {
        let mut origin = asking_program("/usr/lib/seeddesk/apps/notepad", 4280);
        origin.confined_application = Some(Box::new(ConfinedApplication::Sandboxed {
            application_id: "notepad".to_owned(),
            sandbox_id: "org.seeddesk.app.repo.notepad_0a1b2c3d4e5f".to_owned(),
        }));
        origin
    };

    let claim_portal = |origin: DesktopServiceOrigin, kind: portal::FileChooserKind| {
        let mut state = desk_state();
        let request = file_chooser_request(kind, Path::new("/home/u/Work"));
        let action = begin_file_chooser_from(
            &mut state,
            95,
            DesktopApplicationInstance::Launch { serial: 7 },
            origin,
            request,
        );
        let (ticket, _, _) = chooser_launch(&action);
        let claimed = claim_question(
            &mut state,
            950,
            DesktopApplicationInstance::Launch { serial: 71 },
            &ticket,
        );
        chooser_answer(&claimed)["question"].clone()
    };

    let claim_app = |origin: DesktopServiceOrigin, asking: &str| {
        let mut body = open_question(b"/home/u/Work");
        body["asking"] = asking.into();
        body["places"] = serde_json::json!([]);
        let mut state = desk_state();
        let started = app_service_call(
            &mut state,
            321,
            "notepad",
            80,
            origin,
            serde_json::to_vec(&body).unwrap(),
        );
        let (ticket, _, _) = chooser_launch(&started);
        let claimed = claim_question(
            &mut state,
            921,
            DesktopApplicationInstance::Launch { serial: 81 },
            &ticket,
        );
        chooser_answer(&claimed)["question"].clone()
    };

    let open_folder = portal::FileChooserKind::OpenFile {
        multiple: false,
        directory: true,
    };
    let open_file = portal::FileChooserKind::OpenFile {
        multiple: false,
        directory: false,
    };
    let save_files = portal::FileChooserKind::SaveFiles {
        files: vec![b"notes.txt".to_vec()],
    };

    let flatpak_folder = claim_portal(confined_flatpak_origin(), open_folder.clone());
    assert_eq!(flatpak_folder["confirm_broad_folder"], true);
    let sandboxed_folder = claim_app(sandboxed_origin(), "open_folder");
    assert_eq!(sandboxed_folder["confirm_broad_folder"], true);

    let native_portal_folder = claim_portal(asking_program("/usr/bin/app", 1001), open_folder);
    assert!(native_portal_folder.get("confirm_broad_folder").is_none());
    let native_app_folder = claim_app(asking_program("/usr/bin/notepad", 1002), "open_folder");
    assert!(native_app_folder.get("confirm_broad_folder").is_none());

    for kind in [open_file, portal::FileChooserKind::SaveFile, save_files] {
        let question = claim_portal(confined_flatpak_origin(), kind);
        assert!(question.get("confirm_broad_folder").is_none());
    }
    for asking in ["open_file", "save_file"] {
        let question = claim_app(sandboxed_origin(), asking);
        assert!(question.get("confirm_broad_folder").is_none());
    }

    super::file_chooser::set_documents_folder_for_test(None);
}

#[test]
fn the_documents_folder_is_the_real_one_and_never_the_home_folder_or_a_hidden_one() {
    let home = Path::new("/home/u");
    let documents_in = |text: &str, folders: &[(&str, &str)]| {
        let folders: BTreeMap<PathBuf, PathBuf> = folders
            .iter()
            .map(|(path, real)| (PathBuf::from(path), PathBuf::from(real)))
            .collect();
        super::file_chooser::documents_folder_in(home, text, |path| folders.get(path).cloned())
    };
    let dokumente = "XDG_DOCUMENTS_DIR=\"$HOME/Dokumente\"\n";
    assert_eq!(
        documents_in(dokumente, &[("/home/u/Dokumente", "/home/u/Dokumente")]),
        Some(PathBuf::from("/home/u/Dokumente"))
    );
    assert_eq!(
        documents_in("", &[("/home/u/Documents", "/home/u/Documents")]),
        Some(PathBuf::from("/home/u/Documents"))
    );
    assert_eq!(
        documents_in("XDG_DOCUMENTS_DIR=\"$HOME/\"\n", &[("/home/u", "/home/u")]),
        None
    );
    assert_eq!(
        documents_in(
            "XDG_DOCUMENTS_DIR=\"$HOME/.hidden\"\n",
            &[("/home/u/.hidden", "/home/u/.hidden")]
        ),
        None
    );
    assert_eq!(documents_in(dokumente, &[]), None);
    assert_eq!(
        documents_in("", &[("/home/u/Documents", "/media/u/Data/Documents")]),
        Some(PathBuf::from("/media/u/Data/Documents"))
    );
    assert_eq!(documents_in("", &[("/home/u/Documents", "/home/u")]), None);
    assert_eq!(
        documents_in("", &[("/home/u/Documents", "/home/u/.hidden")]),
        None
    );
    assert_eq!(
        documents_in(
            "",
            &[
                ("/home/u", "/data/home/u"),
                ("/home/u/Documents", "/data/home/u")
            ]
        ),
        None
    );
}

#[test]
fn portal_cards_hold_source_identity_during_hover_and_a_held_press() {
    for purpose in [
        PortalPickerPurpose::Screenshot,
        PortalPickerPurpose::ScreenCast {
            session_handle: "/org/freedesktop/portal/desktop/session/1_2/held".into(),
        },
    ] {
        reset_portal_cards();
        let mut state = desk_state();
        state.windows.clear();
        state = with_window(state, "candidate", 12);
        let a = state.windows[0].clone();
        for id in [13, 14] {
            let mut window = a.clone();
            window.id = id;
            state.windows.push(window);
        }
        update_generation_state(&mut state, |generation| {
            generation.portal_picker = Some(PortalPicker {
                remember: Default::default(),
                additional_selected: Vec::new(),
                broker_request: 77,
                request_handle: "/org/freedesktop/portal/desktop/request/1_2/held".into(),
                application_id: "requester".into(),
                application_instance: DesktopApplicationInstance::Launch { serial: 77 },
                origin: Some(asking_program("/usr/bin/example", 4242)),
                purpose,
                allowed_types: portal::SOURCE_WINDOW,
                cursor_mode: portal::CURSOR_HIDDEN,
                first_source: 0,
                selected: None,
            })
        });
        synchronize_portal_cards(&state);
        settle_portal_question_for_test(&state);
        let picker = generation_state(&state).portal_picker.clone().unwrap();
        let before = portal_picker_layout(&state, &picker).unwrap();
        let point = |rect: Rect| Point {
            x: f64::from(rect.x + rect.width / 2),
            y: f64::from(rect.y + rect.height / 2),
        };
        state.pointer = point(before.cards[1].rectangle);
        synchronize_portal_cards(&state);
        state.windows.retain(|window| window.id != 13);
        synchronize_portal_cards(&state);
        let held = portal_picker_layout(&state, &picker).unwrap();
        assert_eq!(
            held.cards[1].choice,
            PortalSourceChoice::Window { window: 13 }
        );
        assert!(!held.cards[1].available);
        assert!(held.cards[1].label.contains("unavailable"));
        assert_eq!(held.cards[2].rectangle, before.cards[2].rectangle);
        assert_eq!(held.cards[2].label, before.cards[2].label);
        let inspection = shell_widget_inspection(&state).unwrap();
        assert!(!inspection.nodes.last().unwrap().interactive);
        handle_portal_pointer_button(
            &mut state,
            PRIMARY_POINTER_BUTTON,
            DesktopPointerButtonState::Pressed,
        );
        assert!(generation_state(&state)
            .portal_picker
            .as_ref()
            .unwrap()
            .selected
            .is_none());
        // Leaving while down cannot repack the held card positions.
        state.pointer = Point { x: 0.0, y: 0.0 };
        synchronize_portal_cards(&state);
        assert_eq!(
            portal_picker_layout(&state, &picker).unwrap().cards.len(),
            3
        );
        handle_portal_pointer_button(
            &mut state,
            PRIMARY_POINTER_BUTTON,
            DesktopPointerButtonState::Released,
        );
        synchronize_portal_cards(&state);
        let after = portal_picker_layout(&state, &picker).unwrap();
        assert_eq!(after.cards.len(), 2);
        assert_eq!(
            after.cards[1].choice,
            PortalSourceChoice::Window { window: 14 }
        );
        // A new press immediately selects exactly the displayed identity.
        state.pointer = point(after.cards[1].rectangle);
        handle_portal_pointer_button(
            &mut state,
            PRIMARY_POINTER_BUTTON,
            DesktopPointerButtonState::Pressed,
        );
        assert_eq!(
            generation_state(&state)
                .portal_picker
                .as_ref()
                .unwrap()
                .selected,
            Some(PortalSourceChoice::Window { window: 14 })
        );
        reset_portal_cards();
    }
}

fn paged_chooser_fixture() -> (
    HeldCatalog,
    tempfile::TempDir,
    DesktopState,
    String,
    DesktopApplicationInstance,
    DesktopApplicationInstance,
) {
    super::file_chooser::forget_selection_staging();
    let catalog = file_chooser_catalog();
    let folder = tempfile::tempdir().unwrap();
    let mut state = desk_state();
    let asker = DesktopApplicationInstance::Launch { serial: 44 };
    let window = DesktopApplicationInstance::Launch { serial: 45 };
    let action = begin_file_chooser(
        &mut state,
        220,
        asker,
        file_chooser_request(
            portal::FileChooserKind::OpenFile {
                multiple: true,
                directory: false,
            },
            folder.path(),
        ),
    );
    let (ticket, _, _) = chooser_launch(&action);
    claim_question(&mut state, 900, window, &ticket);
    update_generation_state(&mut state, |g| {
        let c = g.portal_file_chooser.as_mut().unwrap();
        c.paged_selection = true;
        c.selection_waiter = true;
    });
    (catalog, folder, state, ticket, asker, window)
}
fn paged_window_call(
    state: &mut DesktopState,
    window: DesktopApplicationInstance,
    ticket: &str,
    operation: serde_json::Value,
) -> DesktopAction {
    chooser_service_call(
        state,
        901,
        window,
        serde_json::json!({"service":"file_chooser","version":1,"ticket":ticket,"operation":operation}),
    )
}
fn paged_policy_call(
    state: &mut DesktopState,
    asker: DesktopApplicationInstance,
    call: portal::PolicyCall,
) -> DesktopAction {
    portal_service_call(
        state,
        230,
        "trusted-browser",
        asker,
        asking_program("/usr/bin/example", 4242),
        portal::encode_policy_call(call).unwrap(),
    )
}
fn paged_handle(state: &DesktopState) -> String {
    generation_state(state)
        .portal_file_chooser
        .as_ref()
        .unwrap()
        .request_handle
        .clone()
}

/// Staged file selections live outside DesktopState: only persisted state writes prune unreferenced
/// transfers, whereas cloning state for a nested request or probe must not touch staging.
#[test]
fn a_written_state_keeps_exactly_the_file_selection_it_still_names() {
    let (_catalog, _folder, mut state, ticket, _asker, window) = paged_chooser_fixture();
    let begin = serde_json::json!({"operation":"begin","transfer":"one","choices":[],"filter":0});
    assert_eq!(
        chooser_answer(&paged_window_call(&mut state, window, &ticket, begin))["result"],
        "pending"
    );
    let append = serde_json::json!({"operation":"append","transfer":"one","sequence":0,"paths":[b"/folder/a".to_vec()],"replacing":[]});
    assert_eq!(
        chooser_answer(&paged_window_call(&mut state, window, &ticket, append))["result"],
        "acknowledged"
    );
    assert_eq!(
        super::file_chooser::staged_selection_transfer().as_deref(),
        Some("one")
    );
    update_generation_state(&mut state, |generation| generation.cursor_growth += 1);
    assert_eq!(
        super::file_chooser::staged_selection_transfer().as_deref(),
        Some("one"),
        "a write that still names the transfer keeps its pages"
    );
    let mut copy = state.clone();
    update_generation_state(&mut copy, |generation| generation.cursor_growth += 1);
    state = copy;
    assert_eq!(
        super::file_chooser::staged_selection_transfer().as_deref(),
        Some("one"),
        "replacing the desktop with a copy is no write of its own"
    );
    update_generation_state(&mut state, |generation| {
        generation
            .portal_file_chooser
            .as_mut()
            .expect("the chooser is open")
            .transfer = None;
    });
    assert_eq!(
        super::file_chooser::staged_selection_transfer(),
        None,
        "the first state that no longer names the transfer discards its pages"
    );
}

#[test]
fn paged_file_selection_is_ordered_replay_safe_and_pending_until_final_revalidation() {
    let (_catalog, _folder, mut state, ticket, asker, window) = paged_chooser_fixture();
    let handle = paged_handle(&state);
    let begin = serde_json::json!({"operation":"begin","transfer":"one","choices":[],"filter":0});
    assert_eq!(
        chooser_answer(&paged_window_call(
            &mut state,
            window,
            &ticket,
            begin.clone()
        ))["result"],
        "pending"
    );
    assert_eq!(
        chooser_answer(&paged_window_call(&mut state, window, &ticket, begin))["result"],
        "pending"
    );
    let paths: Vec<_> = (0..33)
        .map(|i| format!("/folder/{i:02}").into_bytes())
        .collect();
    for (sequence, page) in paths.chunks(11).enumerate() {
        let append = serde_json::json!({"operation":"append","transfer":"one","sequence":sequence,"paths":page,"replacing":[]});
        for _ in 0..2 {
            assert_eq!(
                chooser_answer(&paged_window_call(
                    &mut state,
                    window,
                    &ticket,
                    append.clone()
                ))["result"],
                "acknowledged"
            );
        }
    }
    let divergent = serde_json::json!({"operation":"append","transfer":"one","sequence":0,"paths":[b"/wrong".to_vec()],"replacing":[]});
    assert_eq!(
        chooser_answer(&paged_window_call(&mut state, window, &ticket, divergent))["result"],
        "unavailable"
    );
    let missing = serde_json::json!({"operation":"submit","transfer":"one","pages":4});
    assert_eq!(
        chooser_answer(&paged_window_call(&mut state, window, &ticket, missing))["result"],
        "unavailable"
    );
    let submitted = paged_window_call(
        &mut state,
        window,
        &ticket,
        serde_json::json!({"operation":"submit","transfer":"one","pages":3}),
    );
    assert_eq!(chooser_answer(&submitted)["result"], "pending");
    assert!(matches!(
        portal_reply_within(&submitted, 220),
        portal::PolicyReply::FileSelectionReady { .. }
    ));
    let repeated = paged_window_call(
        &mut state,
        window,
        &ticket,
        serde_json::json!({"operation":"submit","transfer":"one","pages":3}),
    );
    assert_eq!(chooser_answer(&repeated)["result"], "pending");
    let mut pulled = Vec::new();
    for page in 0..3 {
        let call = portal::PolicyCall::PullFileSelection {
            request_handle: handle.clone(),
            transfer: "one".into(),
            page,
            offset: 0,
        };
        let reply = portal_reply_from(paged_policy_call(&mut state, asker, call.clone()));
        assert_eq!(
            reply,
            portal_reply_from(paged_policy_call(&mut state, asker, call))
        );
        let portal::PolicyReply::FileSelectionPage { paths, done, .. } = reply else {
            panic!("page")
        };
        assert_eq!(done, page == 2);
        pulled.extend(paths);
    }
    assert_eq!(pulled, paths);
    let wrong = portal::PolicyCall::CompleteFileSelection {
        request_handle: handle.clone(),
        transfer: "old".into(),
    };
    assert!(matches!(
        portal_reply_from(paged_policy_call(&mut state, asker, wrong)),
        portal::PolicyReply::Refused { .. }
    ));
    assert_eq!(
        paged_window_call(
            &mut state,
            window,
            &ticket,
            serde_json::json!({"operation":"status","transfer":"one"})
        ),
        DesktopAction::None,
        "status waits on preparation instead of waking to poll"
    );
    let output_scope = |state: &mut DesktopState| {
        refresh_scene(state);
        shell_ui_inventory(state)
            .nodes
            .into_iter()
            .find(|node| node.role == "output")
            .and_then(|node| node.value)
            .expect("output scope")
    };
    assert!(
        matches!(
            output_scope(&mut state),
            WidgetValue::Scope {
                complete: false,
                modal: None,
                ..
            }
        ),
        "an active file chooser obscures idle shell-scope observations"
    );
    let right = portal::PolicyCall::CompleteFileSelection {
        request_handle: handle,
        transfer: "one".into(),
    };
    let completed = paged_policy_call(&mut state, asker, right);
    assert_eq!(
        portal_reply_within(&completed, 230),
        portal::PolicyReply::Accepted
    );
    assert_eq!(
        chooser_answer(&completed)["result"],
        "accepted",
        "completion wakes the exact status waiter"
    );
    assert!(
        generation_state(&state).portal_file_chooser.is_none(),
        "completed paged selection retires the active chooser immediately"
    );
    assert!(
        !generation_state(&state).has_portal_work(),
        "a retained acceptance receipt is not live portal work"
    );
    assert_eq!(
        generation_state(&state).portal_file_selection_receipts,
        vec![AcceptedFileSelection {
            ticket: ticket.clone(),
            window,
            transfer: "one".into(),
        }]
    );
    validate_private_state(&state).unwrap();
    assert!(
        matches!(
            output_scope(&mut state),
            WidgetValue::Scope {
                complete: true,
                modal: None,
                ..
            }
        ),
        "shell output scope reports idle immediately after CompleteFileSelection, before File Explorer exits"
    );
    let mut state = migrate_state(state);
    for operation in [
        serde_json::json!({"operation":"status","transfer":"one"}),
        serde_json::json!({"operation":"status","transfer":"one"}),
        serde_json::json!({"operation":"submit","transfer":"one","pages":3}),
    ] {
        assert_eq!(
            chooser_answer(&paged_window_call(&mut state, window, &ticket, operation))["result"],
            "accepted"
        );
    }
    assert_eq!(
        chooser_answer(&paged_window_call(
            &mut state,
            DesktopApplicationInstance::Launch { serial: 99 },
            &ticket,
            serde_json::json!({"operation":"status","transfer":"one"})
        ))["result"],
        "unavailable"
    );
    assert_eq!(
        chooser_answer(&paged_window_call(
            &mut state,
            window,
            &ticket,
            serde_json::json!({"operation":"status","transfer":"other"})
        ))["result"],
        "unavailable"
    );
    // A subsequent file question opens immediately even before the previous
    // File Explorer launch exits, while the prior launch's receipt stays valid.
    let second_asker = DesktopApplicationInstance::Launch { serial: 46 };
    let second_launch = begin_file_chooser(
        &mut state,
        240,
        second_asker,
        file_chooser_request(OPEN_SINGLE_FILE, _folder.path()),
    );
    let (second_ticket, _, _) = chooser_launch(&second_launch);
    assert_ne!(second_ticket, ticket);
    assert_eq!(
        chooser_answer(&paged_window_call(
            &mut state,
            window,
            &ticket,
            serde_json::json!({"operation":"status","transfer":"one"})
        ))["result"],
        "accepted"
    );
    let mut generation = owned_generation_state(&state);
    assert_eq!(
        portal_file_chooser_window_exited(&mut generation, FILE_EXPLORER_APPLICATION_ID, window),
        None,
        "exiting the completed chooser launch emits no cancellation and leaves a newer chooser intact"
    );
    assert!(generation.portal_file_selection_receipts.is_empty());
    assert!(generation.portal_file_chooser.is_some());
    write_generation_state(&mut state, generation);
    assert_eq!(
        chooser_answer(&paged_window_call(
            &mut state,
            window,
            &ticket,
            serde_json::json!({"operation":"status","transfer":"one"})
        ))["result"],
        "unavailable"
    );
}

#[test]
fn accepted_file_selection_receipts_validate_and_migrate_from_legacy_chooser() {
    let (_catalog, _folder, mut state, ticket, _asker, window) = paged_chooser_fixture();
    update_generation_state(&mut state, |g| {
        g.portal_file_chooser.as_mut().unwrap().transfer = Some(FileSelectionTransfer {
            id: "legacy-1".into(),
            phase: FileSelectionPhase::Accepted,
            status_request: None,
        });
    });
    validate_private_state(&state).unwrap();
    let mut migrated = migrate_state(state.clone());
    assert!(generation_state(&migrated).portal_file_chooser.is_none());
    assert_eq!(
        generation_state(&migrated).portal_file_selection_receipts,
        vec![AcceptedFileSelection {
            ticket: ticket.clone(),
            window,
            transfer: "legacy-1".into(),
        }]
    );
    refresh_scene(&mut migrated);
    let scope = shell_ui_inventory(&migrated)
        .nodes
        .into_iter()
        .find(|node| node.role == "output")
        .and_then(|node| node.value)
        .expect("output scope");
    assert!(matches!(
        scope,
        WidgetValue::Scope {
            complete: true,
            modal: None,
            ..
        }
    ));
    assert_eq!(
        chooser_answer(&paged_window_call(
            &mut migrated,
            window,
            &ticket,
            serde_json::json!({"operation":"status","transfer":"legacy-1"})
        ))["result"],
        "accepted"
    );

    let mut bounded = owned_generation_state(&migrated);
    for index in 0..=MAX_ACCEPTED_FILE_SELECTION_RECEIPTS {
        remember_accepted_file_selection(
            &mut bounded,
            ticket.clone(),
            DesktopApplicationInstance::Launch {
                serial: 100 + index as u64,
            },
            format!("transfer-{index}"),
        );
    }
    assert_eq!(
        bounded.portal_file_selection_receipts.len(),
        MAX_ACCEPTED_FILE_SELECTION_RECEIPTS
    );
    assert_eq!(
        bounded.portal_file_selection_receipts[0].transfer,
        "transfer-1"
    );
    validate_portal_state(&migrated, &bounded, false).unwrap();

    let mut over_bound = bounded.clone();
    over_bound
        .portal_file_selection_receipts
        .push(AcceptedFileSelection {
            ticket: ticket.clone(),
            window: DesktopApplicationInstance::Launch { serial: 999 },
            transfer: "extra".into(),
        });
    assert!(validate_portal_state(&migrated, &over_bound, false).is_err());

    let mut bad_ticket = owned_generation_state(&migrated);
    bad_ticket.portal_file_selection_receipts[0].ticket = "file-chooser:short".into();
    assert!(validate_portal_state(&migrated, &bad_ticket, false).is_err());

    let mut bad_transfer = owned_generation_state(&migrated);
    bad_transfer.portal_file_selection_receipts[0].transfer = "bad/transfer".into();
    assert!(validate_portal_state(&migrated, &bad_transfer, false).is_err());

    let mut bad_window = owned_generation_state(&migrated);
    bad_window.portal_file_selection_receipts[0].window =
        DesktopApplicationInstance::Launch { serial: 0 };
    assert!(validate_portal_state(&migrated, &bad_window, false).is_err());

    let mut duplicate = owned_generation_state(&migrated);
    let first = duplicate.portal_file_selection_receipts[0].clone();
    duplicate.portal_file_selection_receipts.push(first);
    assert!(validate_portal_state(&migrated, &duplicate, false).is_err());
}

#[test]
fn paged_file_selection_rejects_wrong_owners_and_reordered_pages_and_keeps_failed_preparation_for_retry(
) {
    let (_catalog, _folder, mut state, ticket, asker, window) = paged_chooser_fixture();
    let handle = paged_handle(&state);
    let begin = serde_json::json!({"operation":"begin","transfer":"one","choices":[],"filter":0});
    let foreign = DesktopApplicationInstance::Launch { serial: 46 };
    assert_eq!(
        chooser_answer(&paged_window_call(
            &mut state,
            foreign,
            &ticket,
            begin.clone()
        ))["result"],
        "unavailable"
    );
    assert_eq!(
        chooser_answer(&paged_window_call(
            &mut state,
            window,
            "file-chooser:wrong",
            begin.clone()
        ))["result"],
        "unavailable"
    );
    paged_window_call(&mut state, window, &ticket, begin);
    for paths in [vec![b"relative".to_vec()], vec![b"/valid".to_vec()]] {
        let sequence = usize::from(paths[0][0] == b'/');
        assert_eq!(
            chooser_answer(&paged_window_call(
                &mut state,
                window,
                &ticket,
                serde_json::json!({"operation":"append","transfer":"one","sequence":sequence,"paths":paths,"replacing":[]})
            ))["result"],
            "unavailable"
        );
    }
    paged_window_call(
        &mut state,
        window,
        &ticket,
        serde_json::json!({"operation":"append","transfer":"one","sequence":0,"paths":[b"/valid".to_vec()],"replacing":[]}),
    );
    paged_window_call(
        &mut state,
        window,
        &ticket,
        serde_json::json!({"operation":"submit","transfer":"one","pages":1}),
    );
    let fail = portal::PolicyCall::FailFileSelection {
        request_handle: handle.clone(),
        transfer: "one".into(),
        reason: portal::Refusal::InvalidArgument,
    };
    assert!(matches!(
        portal_reply_from(paged_policy_call(&mut state, foreign, fail.clone())),
        portal::PolicyReply::Refused { .. }
    ));
    assert_eq!(
        portal_reply_from(paged_policy_call(&mut state, asker, fail)),
        portal::PolicyReply::Accepted
    );
    let refused = chooser_answer(&paged_window_call(
        &mut state,
        window,
        &ticket,
        serde_json::json!({"operation":"status","transfer":"one"}),
    ));
    assert_eq!(refused["result"], "unavailable");
    assert!(refused["reason"]
        .as_str()
        .unwrap()
        .contains("confirm again"));
    assert_eq!(
        paged_policy_call(
            &mut state,
            asker,
            portal::PolicyCall::ResumeFileChooser {
                request_handle: handle.clone()
            }
        ),
        DesktopAction::None
    );
    assert_eq!(
        chooser_answer(&paged_window_call(
            &mut state,
            window,
            &ticket,
            serde_json::json!({"operation":"begin","transfer":"two","choices":[],"filter":0})
        ))["result"],
        "pending"
    );
    assert!(matches!(
        portal_reply_from(paged_policy_call(
            &mut state,
            asker,
            portal::PolicyCall::CompleteFileSelection {
                request_handle: handle,
                transfer: "one".into()
            }
        )),
        portal::PolicyReply::Refused { .. }
    ));
}

#[test]
fn paged_file_selection_keeps_legacy_shapes_and_refuses_a_lost_reload_payload() {
    let (_catalog, _folder, mut state, ticket, asker, window) = paged_chooser_fixture();
    update_generation_state(&mut state, |g| {
        g.portal_file_chooser.as_mut().unwrap().paged_selection = false
    });
    let capabilities = chooser_answer(&paged_window_call(
        &mut state,
        window,
        &ticket,
        serde_json::json!({"operation":"capabilities"}),
    ));
    assert_eq!(capabilities["paged_selection"], false);
    assert_eq!(
        chooser_answer(&paged_window_call(
            &mut state,
            window,
            &ticket,
            serde_json::json!({"operation":"begin","transfer":"one","choices":[],"filter":0})
        ))["result"],
        "unavailable"
    );
    update_generation_state(&mut state, |g| {
        g.portal_file_chooser.as_mut().unwrap().paged_selection = true
    });
    paged_window_call(
        &mut state,
        window,
        &ticket,
        serde_json::json!({"operation":"begin","transfer":"one","choices":[],"filter":0}),
    );
    paged_window_call(
        &mut state,
        window,
        &ticket,
        serde_json::json!({"operation":"append","transfer":"one","sequence":0,"paths":[b"/valid".to_vec()],"replacing":[]}),
    );
    paged_window_call(
        &mut state,
        window,
        &ticket,
        serde_json::json!({"operation":"submit","transfer":"one","pages":1}),
    );
    // A new generation receives the small identity, never a persisted payload.
    super::file_chooser::forget_selection_staging();
    let status = chooser_answer(&paged_window_call(
        &mut state,
        window,
        &ticket,
        serde_json::json!({"operation":"status","transfer":"one"}),
    ));
    assert_eq!(status["result"], "unavailable");
    assert_eq!(
        status["reason"],
        "SeedDesk could not take this selection. Confirm again."
    );
    let handle = paged_handle(&state);
    assert!(matches!(
        portal_reply_from(paged_policy_call(
            &mut state,
            asker,
            portal::PolicyCall::CompleteFileSelection {
                request_handle: handle,
                transfer: "one".into()
            }
        )),
        portal::PolicyReply::Refused { .. }
    ));
    assert!(generation_state(&state).portal_file_chooser.is_some());
}

#[test]
fn paged_file_selection_is_released_on_cancel_lock_asker_or_window_exit() {
    for boundary in 0..4 {
        let (_catalog, _folder, mut state, ticket, asker, window) = paged_chooser_fixture();
        paged_window_call(
            &mut state,
            window,
            &ticket,
            serde_json::json!({"operation":"begin","transfer":"one","choices":[],"filter":0}),
        );
        paged_window_call(
            &mut state,
            window,
            &ticket,
            serde_json::json!({"operation":"append","transfer":"one","sequence":0,"paths":[b"/valid".to_vec()],"replacing":[]}),
        );
        match boundary {
            0 => {
                paged_window_call(
                    &mut state,
                    window,
                    &ticket,
                    serde_json::json!({"operation":"cancel"}),
                );
            }
            1 => {
                stop_all_portal_work(&mut state, portal::Refusal::Locked);
            }
            2 => {
                stop_portal_application(&mut state, "trusted-browser", asker);
            }
            _ => {
                let mut g = owned_generation_state(&state);
                portal_file_chooser_window_exited(&mut g, FILE_EXPLORER_APPLICATION_ID, window);
                write_generation_state(&mut state, g);
            }
        }
        assert!(generation_state(&state).portal_file_chooser.is_none());
        assert_eq!(
            chooser_answer(&paged_window_call(
                &mut state,
                window,
                &ticket,
                serde_json::json!({"operation":"submit","transfer":"one","pages":1})
            ))["result"],
            "unavailable"
        );
    }
}

#[test]
fn both_paged_relay_hops_observe_actual_encoded_boundaries_and_preserve_non_utf8_paths() {
    let (_catalog, _folder, mut state, ticket, asker, window) = paged_chooser_fixture();
    let handle = paged_handle(&state);
    let mut paths: Vec<_> = (0..4)
        .map(|_| {
            let mut p = vec![255; 4096];
            p[0] = b'/';
            p
        })
        .collect();
    let body = |paths: &[Vec<u8>]| {
        serde_json::to_vec(&serde_json::json!({"service":"file_chooser","version":1,"ticket":ticket,"operation":{"operation":"append","transfer":"long","sequence":0,"paths":paths,"replacing":[]}})).unwrap()
    };
    while body(&paths).len() > 64 * 1024 + 3 {
        paths.last_mut().unwrap().pop();
    }
    let mut index = 1;
    while body(&paths).len() > 64 * 1024 {
        paths[0][index] = b'a';
        index += 1;
    }
    assert_eq!(body(&paths).len(), 64 * 1024);
    // One decimal byte gaining/losing a digit straddles the real envelope limit.
    let mut below = paths.clone();
    below[0][4095] = b'a';
    assert_eq!(body(&below).len(), 64 * 1024 - 1);
    let mut above = paths.clone();
    above.last_mut().unwrap().push(b'a');
    above[0][4095] = b'a';
    above[0][4094] = b'a';
    assert_eq!(body(&above).len(), 64 * 1024 + 1);
    paged_window_call(
        &mut state,
        window,
        &ticket,
        serde_json::json!({"operation":"begin","transfer":"long","choices":[],"filter":0}),
    );
    let appended =
        handle_file_chooser_service_request(&mut state, 901, window, body(&below), false);
    assert_eq!(chooser_answer(&appended)["result"], "acknowledged");
    let oversized =
        handle_file_chooser_service_request(&mut state, 901, window, body(&above), false);
    assert_eq!(chooser_answer(&oversized)["result"], "unavailable");
    assert!(generation_state(&state).portal_file_chooser.is_some());
    paged_window_call(
        &mut state,
        window,
        &ticket,
        serde_json::json!({"operation":"begin","transfer":"next","choices":[],"filter":0}),
    );
    let mut exact_body: serde_json::Value = serde_json::from_slice(&body(&paths)).unwrap();
    exact_body["operation"]["transfer"] = "next".into();
    let exact_body = serde_json::to_vec(&exact_body).unwrap();
    assert_eq!(exact_body.len(), 64 * 1024);
    let appended = handle_file_chooser_service_request(&mut state, 901, window, exact_body, false);
    assert_eq!(chooser_answer(&appended)["result"], "acknowledged");
    paged_window_call(
        &mut state,
        window,
        &ticket,
        serde_json::json!({"operation":"submit","transfer":"next","pages":1}),
    );
    let mut combined = Vec::new();
    let (mut page, mut offset) = (0, 0);
    loop {
        let reply = portal_reply_from(paged_policy_call(
            &mut state,
            asker,
            portal::PolicyCall::PullFileSelection {
                request_handle: handle.clone(),
                transfer: "next".into(),
                page,
                offset,
            },
        ));
        assert!(portal::encode_policy_reply(reply.clone()).unwrap().len() <= 64 * 1024);
        let portal::PolicyReply::FileSelectionPage {
            paths,
            next_page,
            next_offset,
            done,
            ..
        } = reply
        else {
            panic!("page")
        };
        combined.extend(paths);
        if done {
            break;
        }
        page = next_page;
        offset = next_offset;
    }
    assert_eq!(combined, paths);
}
#[test]
fn multiple_folder_questions_keep_every_selected_directory_path() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let mut state = desk_state();
    let _ = begin_file_chooser(
        &mut state,
        603,
        DesktopApplicationInstance::Launch { serial: 603 },
        file_chooser_request(
            portal::FileChooserKind::OpenFile {
                multiple: true,
                directory: true,
            },
            directory.path(),
        ),
    );
    let generation = generation_state(&state);
    let mut chooser = generation.portal_file_chooser.clone().unwrap();
    let paths = vec![b"/chosen/first".to_vec(), b"/chosen/second".to_vec()];
    assert_eq!(
        chosen_selection(&chooser, &paths, &[], 0, &[])
            .unwrap()
            .paths,
        paths
    );
    for kind in [
        portal::FileChooserKind::OpenFile {
            multiple: false,
            directory: true,
        },
        portal::FileChooserKind::SaveFile,
        portal::FileChooserKind::SaveFiles {
            files: vec![b"one.txt".to_vec()],
        },
    ] {
        chooser.request.kind = kind;
        assert!(chosen_selection(&chooser, &paths, &[], 0, &[]).is_none());
    }
}

#[test]
fn a_submitted_selection_returns_cancelled_between_pulls_and_finishes_status() {
    for boundary in 0..3 {
        for operation in 0..3 {
            let (_catalog, _folder, mut state, ticket, asker, window) = paged_chooser_fixture();
            let handle = paged_handle(&state);
            paged_window_call(
                &mut state,
                window,
                &ticket,
                serde_json::json!({"operation":"begin","transfer":"one","choices":[],"filter":0}),
            );
            for sequence in 0..2 {
                paged_window_call(
                    &mut state,
                    window,
                    &ticket,
                    serde_json::json!({"operation":"append","transfer":"one","sequence":sequence,"paths":[format!("/part-{sequence}").into_bytes()],"replacing":[]}),
                );
            }
            paged_window_call(
                &mut state,
                window,
                &ticket,
                serde_json::json!({"operation":"submit","transfer":"one","pages":2}),
            );
            let first = portal_reply_from(paged_policy_call(
                &mut state,
                asker,
                portal::PolicyCall::PullFileSelection {
                    request_handle: handle.clone(),
                    transfer: "one".into(),
                    page: 0,
                    offset: 0,
                },
            ));
            assert!(matches!(
                first,
                portal::PolicyReply::FileSelectionPage {
                    next_page: 1,
                    done: false,
                    ..
                }
            ));
            assert_eq!(
                chooser_service_call(
                    &mut state,
                    902,
                    window,
                    serde_json::json!({"service":"file_chooser","version":1,"ticket":ticket,"operation":{"operation":"status","transfer":"one"}})
                ),
                DesktopAction::None
            );
            let retired = match boundary {
                0 => paged_window_call(
                    &mut state,
                    window,
                    &ticket,
                    serde_json::json!({"operation":"cancel"}),
                ),
                1 => {
                    let mut generation = owned_generation_state(&state);
                    let action = portal_file_chooser_window_exited(
                        &mut generation,
                        FILE_EXPLORER_APPLICATION_ID,
                        window,
                    )
                    .unwrap();
                    write_generation_state(&mut state, generation);
                    action
                }
                _ => stop_portal_application(&mut state, "trusted-browser", asker),
            };
            assert!(
                matches!(file_question_reply_within(&retired, 902), FileQuestionServiceReply::Unavailable { reason, .. } if reason == "This file question was closed.")
            );
            assert!(generation_state(&state).portal_file_chooser.is_none());
            let call = match operation {
                0 => portal::PolicyCall::PullFileSelection {
                    request_handle: handle.clone(),
                    transfer: "one".into(),
                    page: 1,
                    offset: 0,
                },
                1 => portal::PolicyCall::FailFileSelection {
                    request_handle: handle.clone(),
                    transfer: "one".into(),
                    reason: portal::Refusal::Transport,
                },
                _ => portal::PolicyCall::CompleteFileSelection {
                    request_handle: handle.clone(),
                    transfer: "one".into(),
                },
            };
            // A different launch must neither obtain nor consume the receipt.
            assert!(matches!(
                portal_reply_from(paged_policy_call(
                    &mut state,
                    DesktopApplicationInstance::Launch { serial: 999 },
                    call.clone()
                )),
                portal::PolicyReply::Refused {
                    reason: portal::Refusal::InvalidState
                }
            ));
            assert_eq!(
                portal_reply_from(paged_policy_call(&mut state, asker, call)),
                portal::PolicyReply::Refused {
                    reason: portal::Refusal::Cancelled
                }
            );
        }
    }
}

#[test]
fn a_legacy_selection_reply_above_64_kib_keeps_its_question_pending() {
    let _catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let asker = DesktopApplicationInstance::Launch { serial: 44 };
    let window = DesktopApplicationInstance::Launch { serial: 45 };
    let filter = portal::FileChooserFilter {
        label: "Text".into(),
        rules: (0..24)
            .map(|_| portal::FileChooserFilterRule {
                kind: 0,
                pattern: "x".repeat(portal::MAX_FILE_CHOOSER_TEXT_BYTES),
            })
            .collect(),
    };
    let mut request = file_chooser_request(
        portal::FileChooserKind::OpenFile {
            multiple: true,
            directory: false,
        },
        directory.path(),
    );
    request.filters = vec![filter.clone()];
    request.current_filter = Some(filter);
    assert!(valid_policy_file_chooser_request(&request));
    let mut state = desk_state();
    let (ticket, _, _) = chooser_launch(&begin_file_chooser(&mut state, 220, asker, request));
    claim_question(&mut state, 900, window, &ticket);
    let paths: Vec<_> = (0..6)
        .map(|_| {
            let mut path = vec![255; 2500];
            path[0] = b'/';
            path
        })
        .collect();
    let generation = generation_state(&state);
    let chooser = generation.portal_file_chooser.as_ref().unwrap();
    let selection = chosen_selection(chooser, &paths, &[], 0, &[]).unwrap();
    assert!(
        portal::encode_policy_reply(portal::PolicyReply::FilesChosen { selection })
            .unwrap()
            .len()
            > 64 * 1024
    );
    let body = serde_json::to_vec(
        &serde_json::json!({"service":"file_chooser","version":1,"ticket":ticket,
        "operation":{"operation":"choose","paths":paths,"choices":[],"filter":0,"replacing":[]}}),
    )
    .unwrap();
    assert!(body.len() <= 64 * 1024);
    let reply = handle_file_chooser_service_request(&mut state, 901, window, body, false);
    assert_eq!(chooser_answer(&reply)["result"], "unavailable");
    let generation = generation_state(&state);
    let pending = generation.portal_file_chooser.as_ref().unwrap();
    assert_eq!(pending.ticket, ticket);
    assert_eq!(pending.window, Some(window));
    assert_eq!(pending.broker_request, 220);
}

fn indicator_shares(count: u64) -> DesktopState {
    reset_portal_indicators();
    let mut state = active_portal_capture_state();
    for capture in 92..91 + count {
        add_indicator_share(&mut state, capture);
    }
    refresh_scene(&mut state);
    state
}

fn add_indicator_share(state: &mut DesktopState, capture: u64) {
    let mut running = state.captures[0].clone();
    running.capture = capture;
    state.captures.push(running);
    update_generation_state(state, |generation| {
        let mut session = generation.portal_sessions[0].clone();
        session.handle = format!("/org/freedesktop/portal/desktop/session/1_2/share_{capture}");
        session.approved.as_mut().unwrap().capture = capture;
        session.capture = Some(capture);
        generation.portal_sessions.push(session);
    });
}

fn indicator_event(state: DesktopState, event: DesktopEvent) -> (DesktopState, DesktopAction) {
    let response = answered_event(state, event);
    let (state, action) = expect_updated(response);
    (state, action)
}

fn indicator_button(
    state: DesktopState,
    button_state: DesktopPointerButtonState,
) -> (DesktopState, DesktopAction) {
    let position = state.pointer;
    indicator_event(
        state,
        pointer_button_event(PRIMARY_POINTER_BUTTON, position, button_state),
    )
}

#[test]
fn portal_indicator_slots_keep_the_aimed_share_when_an_earlier_share_ends() {
    for consumer_close in [false, true] {
        let mut state = indicator_shares(3);
        let before = portal_indicator_rows(&state);
        state = move_pointer(state, centre_of(before[1].stop));
        if consumer_close {
            let session = generation_state(&state).portal_sessions[0].clone();
            let body = portal::encode_policy_call(portal::PolicyCall::CloseSession {
                session_handle: session.handle,
            })
            .unwrap();
            let _ = portal_service_call(
                &mut state,
                701,
                &session.application_id,
                session.application_instance,
                asking_program("/usr/bin/example", 4242),
                body,
            );
        } else {
            state.captures.retain(|capture| capture.capture != 91);
            // Canonical membership can arrive before the completion event.
            refresh_scene(&mut state);
            assert!(!portal_indicator_rows(&state)[0].available);
            state = indicator_event(
                state,
                capture_ended_event(91, 1, DesktopCaptureOutcome::Completed),
            )
            .0;
        }
        let held = portal_indicator_rows(&state);
        assert_eq!(
            held.iter()
                .map(|row| (row.capture, row.rectangle, row.stop))
                .collect::<Vec<_>>(),
            before
                .iter()
                .map(|row| (row.capture, row.rectangle, row.stop))
                .collect::<Vec<_>>()
        );
        assert!(!held[0].available);
        let (state, action) = indicator_button(state, DesktopPointerButtonState::Pressed);
        assert_eq!(action, DesktopAction::StopDesktopCapture { capture: 92 });
        assert!(generation_state(&state)
            .portal_sessions
            .iter()
            .any(|session| session.capture == Some(93)));
        let state = move_pointer(state, Point { x: 800.0, y: 400.0 });
        assert_eq!(
            portal_indicator_rows(&state).len(),
            3,
            "the held press survives departure"
        );
        let (state, action) = indicator_button(state, DesktopPointerButtonState::Released);
        assert_eq!(
            action,
            DesktopAction::None,
            "release never stops another share"
        );
        assert!(generation_state(&state).portal_pointer_buttons.is_empty());
        assert_eq!(
            portal_indicator_rows(&state)
                .iter()
                .map(|row| row.capture)
                .collect::<Vec<_>>(),
            [93]
        );
    }
}

#[test]
fn portal_indicator_slots_keep_an_ended_final_share_disabled_and_input_claiming() {
    let mut state = indicator_shares(1);
    let row = portal_indicator_rows(&state).remove(0);
    state = move_pointer(state, centre_of(row.stop));
    state.captures.clear();
    refresh_scene(&mut state);
    let ended = portal_indicator_rows(&state).remove(0);
    assert!(!ended.available);
    assert_eq!(ended.stop, row.stop);
    assert!(ended.label.contains("sharing ended"));
    let _ = shell_ui_inventory_within(&state, 256, false);
    assert_eq!(
        portal_indicator_rows(&state).len(),
        1,
        "inventory probes preserve real-pointer protection"
    );
    assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
    assert!(portal_indicator_claims(&state, state.pointer));
    assert!(state
        .capture_scene
        .iter()
        .all(|element| element.rgba != portal_indicator_rgba()));
    let (state, action) = indicator_button(state, DesktopPointerButtonState::Pressed);
    assert_eq!(action, DesktopAction::None);
    let mut state = move_pointer(state, Point { x: 800.0, y: 400.0 });
    // Session cancellation forgets the presentation but keeps the consumed
    // release from reaching a newly admitted owner.
    stop_all_portal_work(&mut state, portal::Refusal::Cancelled);
    assert!(portal_indicator_rows(&state).is_empty());
    let (state, action) = indicator_button(state, DesktopPointerButtonState::Released);
    assert_eq!(action, DesktopAction::None);
    assert!(generation_state(&state).portal_pointer_buttons.is_empty());
    assert!(portal_indicator_rows(&state).is_empty());
}

#[test]
fn portal_indicator_slots_hold_gaps_and_only_the_newest_pending_observation() {
    let mut state = indicator_shares(3);
    let before = portal_indicator_rows(&state);
    let gap = pt(
        f64::from(before[1].rectangle.x + 4),
        f64::from(before[1].rectangle.bottom() + 1),
    );
    state = move_pointer(state, gap);
    assert!(
        portal_indicator_claims(&state, gap),
        "gaps belong to the retained stack"
    );
    let (mut state, action) = indicator_button(state, DesktopPointerButtonState::Pressed);
    assert_eq!(action, DesktopAction::None);
    add_indicator_share(&mut state, 94);
    refresh_scene(&mut state);
    state.captures.retain(|capture| capture.capture != 94);
    portal_capture_ended(&mut state, 94);
    add_indicator_share(&mut state, 95);
    state.captures.retain(|capture| capture.capture != 91);
    portal_capture_ended(&mut state, 91);
    refresh_scene(&mut state);
    assert_eq!(
        portal_indicator_rows(&state)
            .iter()
            .map(|row| row.capture)
            .collect::<Vec<_>>(),
        [91, 92, 93]
    );
    let state = move_pointer(state, Point { x: 800.0, y: 400.0 });
    assert_eq!(portal_indicator_rows(&state).len(), 3);
    let (state, action) = indicator_button(state, DesktopPointerButtonState::Released);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        portal_indicator_rows(&state)
            .iter()
            .map(|row| row.capture)
            .collect::<Vec<_>>(),
        [92, 93, 95]
    );
}

#[test]
fn portal_indicator_slots_revoke_changed_outputs_and_reload_only_live_shares() {
    let mut state = indicator_shares(3);
    state.outputs.push(rect(1920, 0, 1280, 720));
    rehome_displays(&mut state);
    refresh_scene(&mut state);
    let before = portal_indicator_rows(&state);
    assert_eq!(before.len(), 6);
    state = move_pointer(state, centre_of(before[1].stop));
    state.captures.retain(|capture| capture.capture != 91);
    portal_capture_ended(&mut state, 91);
    state.outputs[1].height = 800;
    rehome_displays(&mut state);
    refresh_scene(&mut state);
    let held = portal_indicator_rows(&state);
    assert_eq!(
        held.len(),
        3,
        "the changed output loses its old regions immediately"
    );
    assert_eq!(
        held.iter().map(|row| row.rectangle).collect::<Vec<_>>(),
        before[..3]
            .iter()
            .map(|row| row.rectangle)
            .collect::<Vec<_>>()
    );
    state.outputs.pop();
    rehome_displays(&mut state);
    refresh_scene(&mut state);
    assert_eq!(portal_indicator_rows(&state).len(), 3);
    // Reload is an explicit replacement: no ended slot or captured gesture
    // travels with the serializable portal approval state.
    let (state, action) = indicator_button(state, DesktopPointerButtonState::Pressed);
    assert_eq!(action, DesktopAction::StopDesktopCapture { capture: 92 });
    let state = restore_state(state);
    assert!(generation_state(&state).portal_pointer_buttons.is_empty());
    assert_eq!(
        portal_indicator_rows(&state)
            .iter()
            .map(|row| row.capture)
            .collect::<Vec<_>>(),
        [93]
    );
    reset_portal_indicators();
}

fn remote_policy(
    state: &mut DesktopState,
    request: u64,
    instance: DesktopApplicationInstance,
    call: portal::PolicyCall,
    descriptor: bool,
) -> DesktopAction {
    handle_portal_service_request(
        state,
        request,
        "remote-client".to_owned(),
        instance,
        asking_program("/usr/bin/remote-client", 4242),
        portal::encode_policy_call(call).unwrap(),
        descriptor,
    )
}

#[test]
fn remote_desktop_input_only_requires_fresh_local_consent_and_exact_owner() {
    let mut state = desk_state();
    let owner = DesktopApplicationInstance::Launch { serial: 7 };
    let other = DesktopApplicationInstance::Launch { serial: 8 };
    let session = "/org/freedesktop/portal/desktop/session/1_2/remote".to_owned();
    let handle = |name: &str| format!("/org/freedesktop/portal/desktop/request/1_2/{name}");
    let created = remote_policy(
        &mut state,
        501,
        owner,
        portal::PolicyCall::CreateRemoteSession {
            request_handle: handle("create"),
            session_handle: session.clone(),
        },
        false,
    );
    assert_eq!(portal_reply_from(created), portal::PolicyReply::Accepted);
    let premature = remote_policy(
        &mut state,
        502,
        owner,
        portal::PolicyCall::Start {
            request_handle: handle("early"),
            session_handle: session.clone(),
        },
        false,
    );
    assert!(matches!(
        portal_reply_from(premature),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::InvalidState
        }
    ));
    let selected = remote_policy(
        &mut state,
        503,
        owner,
        portal::PolicyCall::SelectDevices {
            request_handle: handle("devices"),
            session_handle: session.clone(),
            devices: 7,
            persist_mode: 2,
            restore_token: None,
        },
        false,
    );
    assert_eq!(portal_reply_from(selected), portal::PolicyReply::Accepted);
    assert_eq!(
        generation_state(&state).portal_sessions[0]
            .remote
            .as_ref()
            .unwrap()
            .devices,
        Some(3)
    );
    let denied = remote_policy(
        &mut state,
        504,
        other,
        portal::PolicyCall::Start {
            request_handle: handle("foreign"),
            session_handle: session.clone(),
        },
        false,
    );
    assert!(matches!(
        portal_reply_from(denied),
        portal::PolicyReply::Refused { .. }
    ));
    assert_eq!(
        remote_policy(
            &mut state,
            505,
            owner,
            portal::PolicyCall::Start {
                request_handle: handle("start"),
                session_handle: session.clone()
            },
            false
        ),
        DesktopAction::None
    );
    refresh_scene(&mut state);
    assert!(state.input_access.local_only);
    let remote_key = key_press(RETURN_EVDEV_CODE).remote();
    assert_eq!(
        handle_key(&mut state, remote_key, None),
        (DesktopAction::None, true)
    );
    assert!(generation_state(&state).portal_sessions[0]
        .remote
        .as_ref()
        .unwrap()
        .input
        .is_none());
    let allowed = approve_portal_picker(&mut state);
    let portal::PolicyReply::RemoteApproved {
        input,
        devices,
        capture,
    } = portal_reply_from(allowed)
    else {
        panic!("fresh consent did not approve input");
    };
    assert_eq!(devices, 3);
    assert!(capture.is_none());
    refresh_scene(&mut state);
    assert!(!state.input_access.local_only);
    let foreign = remote_policy(
        &mut state,
        506,
        other,
        portal::PolicyCall::BeginInput {
            session_handle: session.clone(),
            input,
        },
        true,
    );
    assert!(matches!(
        portal_reply_from(foreign),
        portal::PolicyReply::Refused { .. }
    ));
    let attached = remote_policy(
        &mut state,
        507,
        owner,
        portal::PolicyCall::BeginInput {
            session_handle: session.clone(),
            input,
        },
        true,
    );
    assert!(matches!(
        attached,
        DesktopAction::StartInputStream {
            devices: 3,
            required_capture: None,
            ..
        }
    ));
    refresh_scene(&mut state);
    assert!(
        !portal_indicator_rows(&state).is_empty(),
        "input-only control has a Stop indicator"
    );
    let twice = remote_policy(
        &mut state,
        508,
        owner,
        portal::PolicyCall::BeginInput {
            session_handle: session,
            input,
        },
        true,
    );
    assert!(matches!(
        portal_reply_from(twice),
        portal::PolicyReply::Refused { .. }
    ));
    let stop = stop_all_portal_work(&mut state, portal::Refusal::Locked);
    assert!(flattened(stop).iter().any(
        |a| matches!(a, DesktopAction::StopInputStreams { inputs } if inputs == &vec![input])
    ));
    assert!(generation_state(&state).portal_sessions.is_empty());
    assert_eq!(
        stop_all_portal_work(&mut state, portal::Refusal::Locked),
        DesktopAction::None
    );
}

#[path = "confined_picks.rs"]
mod confined_picks;
#[path = "own_files.rs"]
mod own_files;
#[path = "file_question_receipts.rs"]
mod selection_receipts;
#[test]
fn a_named_share_stop_retains_exact_source_and_owner_authority() {
    let mut state = indicator_shares(2);
    let targets = portal_share_targets(&state);
    assert_eq!(targets.len(), 2);
    let chosen = targets[0].clone();
    let other = targets[1].capture;
    assert!(!chosen.application.is_empty());
    assert!(!chosen.kind.is_empty());
    let running = state
        .captures
        .iter_mut()
        .find(|capture| capture.capture == chosen.capture)
        .unwrap();
    let owner = running.application_instance;
    running.application_instance = Some(DesktopApplicationInstance::Launch { serial: 99999 });
    assert_eq!(
        stop_portal_share_target(&mut state, &chosen),
        DesktopAction::None
    );
    assert_eq!(state.captures.len(), 2);
    state
        .captures
        .iter_mut()
        .find(|capture| capture.capture == chosen.capture)
        .unwrap()
        .application_instance = owner;
    assert_eq!(
        stop_portal_share_target(&mut state, &chosen),
        DesktopAction::StopDesktopCapture {
            capture: chosen.capture
        }
    );
    assert!(generation_state(&state)
        .portal_sessions
        .iter()
        .any(|session| session.capture == Some(other)));
    assert_eq!(
        stop_portal_share_target(&mut state, &chosen),
        DesktopAction::None,
        "an ended semantic target never stops a different share"
    );
    assert_eq!(portal_share_targets(&state).len(), 1);
}

const SOURCE_SET_SESSION: &str = "/org/freedesktop/portal/desktop/session/1_2/source_set";

#[test]
fn the_sharing_reader_reports_every_selected_source_before_consent() {
    reset_portal_cards();
    let mut state = desk_state();
    state.windows.clear();
    for (id, application) in [(11, "first"), (12, "second"), (13, "third")] {
        state = with_window(state, application, id);
    }
    let request = |leaf: &str| format!("/org/freedesktop/portal/desktop/request/1_2/{leaf}");
    assert_eq!(
        portal_reply_from(source_set_policy(
            &mut state,
            700,
            portal::PolicyCall::CreateSession {
                request_handle: request("reader_create"),
                session_handle: SOURCE_SET_SESSION.to_owned(),
            },
            false
        )),
        portal::PolicyReply::Accepted
    );
    assert_eq!(
        portal_reply_from(source_set_policy(
            &mut state,
            701,
            portal::PolicyCall::SelectSources {
                restore_token: Default::default(),
                request_handle: request("reader_select"),
                session_handle: SOURCE_SET_SESSION.to_owned(),
                source_types: portal::SOURCE_WINDOW,
                multiple: true,
                cursor_mode: portal::CURSOR_HIDDEN,
                persist_mode: 0,
            },
            false
        )),
        portal::PolicyReply::Accepted
    );
    assert_eq!(
        source_set_policy(
            &mut state,
            702,
            portal::PolicyCall::Start {
                request_handle: request("reader_start"),
                session_handle: SOURCE_SET_SESSION.to_owned(),
            },
            false
        ),
        DesktopAction::None
    );
    refresh_scene(&mut state);
    settle_portal_question_for_test(&state);
    let picker = owned_generation_state(&state).portal_picker.unwrap();
    let layout = portal_picker_layout(&state, &picker).unwrap();
    assert!(layout.cards.len() >= 3);
    for card in &layout.cards[..2] {
        let point = centre_of(card.rectangle);
        let (next, action) = press_button_at(state, point.x, point.y, PRIMARY_POINTER_BUTTON);
        state = next;
        assert_eq!(action, DesktopAction::None);
    }
    let selected = |state: &DesktopState| {
        let mut labels = heard(state)
            .into_iter()
            .filter(|node| node.role == "list item" && node.selected)
            .map(|node| node.name)
            .collect::<Vec<_>>();
        labels.sort();
        labels
    };
    let mut expected = layout.cards[..2]
        .iter()
        .map(|card| card.label.clone())
        .collect::<Vec<_>>();
    expected.sort();
    assert_eq!(
        selected(&state),
        expected,
        "both primary and additional choices are read back"
    );
    if std::env::var_os("SEEDDESK_APP_FRAME_DIR").is_some() {
        style_gallery::keep_scene(&state, "sharing-two-chosen-sources");
    }
    let mut confirm_probe = state.clone();
    confirm_probe.pointer = centre_of(layout.confirm);
    let confirm = shell_widget_inspection(&confirm_probe)
        .unwrap()
        .nodes
        .pop()
        .unwrap();
    assert_eq!(confirm.label, "Share 2 sources");
    assert!(confirm.interactive);
    let point = centre_of(layout.cards[0].rectangle);
    let (mut state, action) = press_button_at(state, point.x, point.y, PRIMARY_POINTER_BUTTON);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        selected(&state),
        vec![layout.cards[1].label.clone()],
        "removing the primary retains the other chosen source"
    );
    assert!(
        owned_generation_state(&state).portal_sessions[0]
            .approved
            .is_none(),
        "reading and selecting never grant permission"
    );
    let gone = layout.cards[1].choice.clone();
    let PortalSourceChoice::Window { window } = gone else {
        panic!("window-only picker");
    };
    state.windows.retain(|candidate| candidate.id != window);
    reset_portal_cards();
    refresh_scene(&mut state);
    let picker = owned_generation_state(&state).portal_picker.unwrap();
    assert!(!portal_picker_confirm_armed(&state, &picker));
    let changed = portal_picker_layout(&state, &picker).unwrap();
    let retired = changed
        .cards
        .iter()
        .find(|card| card.choice == gone)
        .unwrap();
    assert!(
        !retired.available,
        "a closed chosen window remains explicitly unavailable"
    );
    let point = centre_of(retired.rectangle);
    state.pointer = point;
    assert!(
        shell_widget_inspection(&state)
            .unwrap()
            .nodes
            .last()
            .unwrap()
            .interactive,
        "a chosen unavailable source can still be removed"
    );
    let (state, action) = press_button_at(state, point.x, point.y, PRIMARY_POINTER_BUTTON);
    assert_eq!(action, DesktopAction::None);
    let picker = owned_generation_state(&state).portal_picker.unwrap();
    assert!(picker.selected.is_none() && picker.additional_selected.is_empty());
    assert!(owned_generation_state(&state).portal_sessions[0]
        .approved
        .is_none());
    reset_portal_cards();
}

fn source_set_policy(
    state: &mut DesktopState,
    request: u64,
    call: portal::PolicyCall,
    descriptor: bool,
) -> DesktopAction {
    handle_portal_service_request(
        state,
        request,
        "source-set-client".to_owned(),
        DesktopApplicationInstance::Launch { serial: 700 },
        asking_program("/usr/bin/example", 4242),
        portal::encode_policy_call(call).unwrap(),
        descriptor,
    )
}

fn approved_source_set() -> (DesktopState, Vec<portal::CaptureApproval>) {
    let mut state = desk_state();
    state.windows.clear();
    for id in 11..17 {
        state = with_window(state, "candidate", id);
    }
    let request = |leaf: &str| format!("/org/freedesktop/portal/desktop/request/1_2/{leaf}");
    let create = source_set_policy(
        &mut state,
        700,
        portal::PolicyCall::CreateSession {
            request_handle: request("source_create"),
            session_handle: SOURCE_SET_SESSION.to_owned(),
        },
        false,
    );
    assert_eq!(portal_reply_from(create), portal::PolicyReply::Accepted);
    let select = source_set_policy(
        &mut state,
        701,
        portal::PolicyCall::SelectSources {
            restore_token: Default::default(),
            request_handle: request("source_select"),
            session_handle: SOURCE_SET_SESSION.to_owned(),
            source_types: portal::SOURCE_WINDOW,
            multiple: true,
            cursor_mode: portal::CURSOR_HIDDEN,
            persist_mode: 0,
        },
        false,
    );
    assert_eq!(portal_reply_from(select), portal::PolicyReply::Accepted);
    assert_eq!(
        source_set_policy(
            &mut state,
            702,
            portal::PolicyCall::Start {
                request_handle: request("source_start"),
                session_handle: SOURCE_SET_SESSION.to_owned(),
            },
            false
        ),
        DesktopAction::None
    );
    for id in 11..17 {
        toggle_portal_source(&mut state, &PortalSourceChoice::Window { window: id });
    }
    // Removing the primary promotes the next choice; selecting it again adds
    // it at the end. Selection and pagination have still authorized nothing.
    toggle_portal_source(&mut state, &PortalSourceChoice::Window { window: 11 });
    toggle_portal_source(&mut state, &PortalSourceChoice::Window { window: 11 });
    let generation = owned_generation_state(&state);
    assert!(generation.portal_sessions[0].approved.is_none());
    assert_eq!(
        generation.portal_picker.as_ref().unwrap().selected,
        Some(PortalSourceChoice::Window { window: 12 })
    );
    assert_eq!(
        generation
            .portal_picker
            .as_ref()
            .unwrap()
            .additional_selected
            .len(),
        5
    );
    let reply = approve_portal_picker(&mut state);
    let portal::PolicyReply::CapturesApproved { streams } = portal_reply_from(reply) else {
        panic!("all six selected windows require six exact approvals");
    };
    assert_eq!(streams.len(), 6, "there is no four-source workload quota");
    (state, streams)
}

fn start_source_set_member(
    state: &mut DesktopState,
    approval: &portal::CaptureApproval,
    request: u64,
) {
    let action = source_set_policy(
        state,
        request,
        portal::PolicyCall::BeginStream {
            session_handle: SOURCE_SET_SESSION.to_owned(),
            capture: approval.capture,
        },
        true,
    );
    assert!(
        matches!(action, DesktopAction::StartCaptureStream { capture, ref source, .. }
        if capture == approval.capture && *source == approval.source)
    );
    let (width, height) = capture_device_size(approval.source.region(), approval.scale_percent);
    state
        .captures
        .push(seeddesk_core::desktop_protocol::DesktopCapture {
            capture: approval.capture,
            source: approval.source.identity(),
            cursor_mode: approval.cursor_mode,
            scale_percent: approval.scale_percent,
            frames_per_second: approval.frames_per_second,
            width: width as u32,
            height: height as u32,
            frames: 1,
            application_instance: Some(DesktopApplicationInstance::Launch { serial: 700 }),
        });
    assert_eq!(
        portal_reply_from(portal_capture_started(state, approval.capture)),
        portal::PolicyReply::StreamStarted {
            width: width as u32,
            height: height as u32
        }
    );
}

#[test]
fn multiple_source_consent_preserves_every_identity_and_validates_migration() {
    let (mut state, approvals) = approved_source_set();
    for index in 0..5 {
        let action = source_set_policy(
            &mut state,
            710 + index,
            portal::PolicyCall::CreateSession {
                request_handle: format!(
                    "/org/freedesktop/portal/desktop/request/1_2/extra_{index}"
                ),
                session_handle: format!(
                    "/org/freedesktop/portal/desktop/session/1_2/extra_{index}"
                ),
            },
            false,
        );
        assert_eq!(portal_reply_from(action), portal::PolicyReply::Accepted);
    }
    let generation = owned_generation_state(&state);
    assert_eq!(
        generation.portal_sessions.len(),
        6,
        "live sessions have no four-share workload quota"
    );
    let session = &generation.portal_sessions[0];
    assert_eq!(
        session
            .approvals()
            .map(|approval| approval.capture)
            .collect::<Vec<_>>(),
        approvals
            .iter()
            .map(|approval| approval.capture)
            .collect::<Vec<_>>()
    );
    assert!(validate_portal_state(&state, &generation, false).is_ok());
    let restored: GenerationState =
        serde_json::from_value(serde_json::to_value(&generation).unwrap()).unwrap();
    assert_eq!(restored.portal_sessions, generation.portal_sessions);
    let mut forged = restored;
    forged.portal_sessions[0].additional_approvals[0] =
        forged.portal_sessions[0].approved.clone().unwrap();
    assert!(
        validate_portal_state(&state, &forged, false).is_err(),
        "a second ID or source cannot borrow the primary approval"
    );
    forged.portal_sessions[0].additional_approvals[0].capture = 987_654;
    assert!(
        validate_portal_state(&state, &forged, false).is_err(),
        "a fresh capture ID still cannot duplicate a chosen window"
    );
    forged = generation.clone();
    forged.portal_sessions[0]
        .selection
        .as_mut()
        .unwrap()
        .multiple = false;
    assert!(validate_portal_state(&state, &forged, false).is_err());
}

#[test]
fn one_source_set_stop_retains_all_approvals_and_leaves_other_sessions_running() {
    let (mut state, approvals) = approved_source_set();
    start_source_set_member(&mut state, &approvals[0], 800);
    assert_eq!(
        portal_share_targets(&state).len(),
        1,
        "an exact Stop is available during partial setup"
    );
    for (index, approval) in approvals.iter().enumerate().skip(1) {
        start_source_set_member(&mut state, approval, 800 + index as u64);
    }
    let independent = active_portal_capture_state();
    state.captures.extend(independent.captures.clone());
    update_generation_state(&mut state, |generation| {
        generation
            .portal_sessions
            .extend(owned_generation_state(&independent).portal_sessions)
    });
    let targets = portal_share_targets(&state);
    let target = targets
        .iter()
        .find(|target| target.sources.len() == 6)
        .unwrap()
        .clone();
    assert!(target.kind.contains('6'));
    assert_eq!(
        target.sources,
        approvals
            .iter()
            .map(|approval| approval.source.clone())
            .collect::<Vec<_>>()
    );
    // Replacing a later approved source invalidates the retained whole-set
    // target just as changing its primary source does.
    let old = owned_generation_state(&state).portal_sessions[0].additional_approvals[0].clone();
    update_generation_state(&mut state, |generation| {
        generation.portal_sessions[0].additional_approvals[0].scale_percent += 1
    });
    assert_eq!(
        stop_portal_share_target(&mut state, &target),
        DesktopAction::None
    );
    update_generation_state(&mut state, |generation| {
        generation.portal_sessions[0].additional_approvals[0] = old
    });
    assert_eq!(
        stop_portal_share_target(&mut state, &target),
        DesktopAction::StopDesktopCaptures {
            captures: approvals.iter().map(|approval| approval.capture).collect(),
        }
    );
    assert_eq!(portal_share_targets(&state).len(), 1);
    assert_eq!(portal_share_targets(&state)[0].capture, 91);
    assert_eq!(
        stop_portal_share_target(&mut state, &target),
        DesktopAction::None
    );
}

#[test]
fn source_set_failure_closes_pending_members_once_and_preserves_other_sessions() {
    let (mut state, approvals) = approved_source_set();
    start_source_set_member(&mut state, &approvals[0], 900);
    let pending = source_set_policy(
        &mut state,
        901,
        portal::PolicyCall::BeginStream {
            session_handle: SOURCE_SET_SESSION.to_owned(),
            capture: approvals[1].capture,
        },
        true,
    );
    assert!(matches!(pending, DesktopAction::StartCaptureStream { .. }));
    let independent = active_portal_capture_state();
    state.captures.extend(independent.captures.clone());
    update_generation_state(&mut state, |generation| {
        generation
            .portal_sessions
            .extend(owned_generation_state(&independent).portal_sessions)
    });
    state
        .captures
        .retain(|capture| capture.capture != approvals[0].capture);
    let actions = flattened(portal_capture_ended(&mut state, approvals[0].capture));
    assert!(actions.iter().any(|action| matches!(
        action,
        DesktopAction::AnswerDesktopServiceRequest { request: 901, .. }
    )));
    assert!(actions.contains(&DesktopAction::StopDesktopCaptures {
        captures: approvals
            .iter()
            .skip(1)
            .map(|approval| approval.capture)
            .collect(),
    }));
    assert_eq!(generation_state(&state).portal_sessions.len(), 1);
    assert!(generation_state(&state).portal_pending.is_empty());
    assert_eq!(
        portal_capture_ended(&mut state, approvals[0].capture),
        DesktopAction::None
    );
    assert_eq!(portal_share_targets(&state)[0].capture, 91);
}

fn policy_reply_in(action: &DesktopAction, request: u64) -> portal::PolicyReply {
    let actions = match action {
        DesktopAction::Batch { actions } => actions.as_slice(),
        action => std::slice::from_ref(action),
    };
    actions
        .iter()
        .find_map(|action| match action {
            DesktopAction::AnswerDesktopServiceRequest {
                request: answered,
                body,
            } if *answered == request => Some(portal::decode_policy_reply(body).unwrap()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("request {request} is answered: {action:?}"))
}

fn saves(action: &DesktopAction) -> bool {
    match action {
        DesktopAction::Batch { actions } => actions.iter().any(saves),
        action => matches!(action, DesktopAction::SavePersistentState { .. }),
    }
}

fn remembered_share_start(
    state: &mut DesktopState,
    serial: u64,
    origin: &DesktopServiceOrigin,
    token: Option<&str>,
) -> DesktopAction {
    let instance = DesktopApplicationInstance::Launch { serial };
    let session_handle = format!("/org/freedesktop/portal/desktop/session/1_{serial}/share");
    let create = portal::encode_policy_call(portal::PolicyCall::CreateSession {
        request_handle: format!("/org/freedesktop/portal/desktop/request/1_{serial}/create"),
        session_handle: session_handle.clone(),
    })
    .unwrap();
    portal_service_call(
        state,
        serial * 10,
        "streaming-server",
        instance,
        origin.clone(),
        create,
    );
    let select = portal::encode_policy_call(portal::PolicyCall::SelectSources {
        request_handle: format!("/org/freedesktop/portal/desktop/request/1_{serial}/select"),
        session_handle: session_handle.clone(),
        source_types: portal::SOURCE_MONITOR,
        multiple: true,
        cursor_mode: portal::CURSOR_EMBEDDED,
        persist_mode: portal::PERSIST_UNTIL_REVOKED,
        restore_token: token.map(str::to_owned),
    })
    .unwrap();
    portal_service_call(
        state,
        serial * 10 + 1,
        "streaming-server",
        instance,
        origin.clone(),
        select,
    );
    let start = portal::encode_policy_call(portal::PolicyCall::Start {
        request_handle: format!("/org/freedesktop/portal/desktop/request/1_{serial}/start"),
        session_handle,
    })
    .unwrap();
    portal_service_call(
        state,
        serial * 10 + 2,
        "streaming-server",
        instance,
        origin.clone(),
        start,
    )
}

fn screen_sharing_settings(
    state: &mut DesktopState,
    operation: serde_json::Value,
) -> DesktopAction {
    let mut body = serde_json::json!({"service": "screen_sharing_preferences", "version": 1});
    body.as_object_mut()
        .unwrap()
        .extend(operation.as_object().unwrap().clone());
    app_service_call(
        state,
        77,
        SETTINGS_APPLICATION_ID,
        9,
        asking_program("/usr/lib/seeddesk/settings", 77),
        serde_json::to_vec(&body).unwrap(),
    )
}

#[track_caller]
fn sharing_snapshot(action: &DesktopAction) -> serde_json::Value {
    flatten_actions(action.clone())
        .into_iter()
        .find_map(|action| match action {
            DesktopAction::AnswerDesktopServiceRequest { body, .. } => {
                Some(serde_json::from_slice(&body).unwrap())
            }
            _ => None,
        })
        .expect("the settings request is answered")
}

#[test]
fn a_remembered_share_needs_the_setting_an_installed_program_and_a_press() {
    let mut state = desk_state();
    let display = state.displays[0].name.clone();
    let mut installed = asking_program("/usr/bin/sunshine", 5150);
    installed.installed_program = Some("/usr/bin/sunshine".to_owned());

    remembered_share_start(&mut state, 200, &installed, None);
    let picker = owned_generation_state(&state).portal_picker.unwrap();
    assert_eq!(picker.remember, None);
    assert_eq!(portal_picker_confirm_label(&picker), "Share");
    cancel_portal_picker(&mut state);

    let snapshot = sharing_snapshot(&screen_sharing_settings(
        &mut state,
        serde_json::json!({"operation": "set_remember", "remember": true}),
    ));
    assert_eq!(snapshot["remember"], true, "{snapshot}");

    // A program the broker could not attest is never remembered.
    remembered_share_start(
        &mut state,
        201,
        &asking_program("/home/me/sunshine", 5151),
        None,
    );
    assert_eq!(
        owned_generation_state(&state)
            .portal_picker
            .unwrap()
            .remember,
        None
    );
    cancel_portal_picker(&mut state);

    let started = remembered_share_start(&mut state, 202, &installed, None);
    assert_eq!(
        started,
        DesktopAction::None,
        "nobody has pressed anything yet"
    );
    let picker = owned_generation_state(&state).portal_picker.unwrap();
    assert_eq!(picker.remember.as_deref(), Some("/usr/bin/sunshine"));
    assert_eq!(portal_picker_confirm_label(&picker), "Share and remember");
    update_generation_state(&mut state, |generation| {
        generation.portal_picker.as_mut().unwrap().selected = Some(PortalSourceChoice::Monitor {
            display: display.clone(),
        });
    });
    let approved = approve_portal_picker(&mut state);
    assert!(saves(&approved));
    let portal::PolicyReply::Remembered {
        restore_token: first,
        approval,
    } = policy_reply_in(&approved, 2022)
    else {
        panic!("the approval is remembered: {approved:?}");
    };
    assert!(portal::valid_restore_token(&first));
    assert!(matches!(
        *approval,
        portal::PolicyReply::CaptureApproved { .. }
    ));
    let stored = serde_json::to_string(&persistent_state(&state).screen_sharing).unwrap();
    assert!(!stored.contains(&first), "only the key's digest is kept");

    let restored = remembered_share_start(&mut state, 203, &installed, Some(&first));
    assert!(owned_generation_state(&state).portal_picker.is_none());
    let portal::PolicyReply::Remembered {
        restore_token: second,
        approval,
    } = policy_reply_in(&restored, 2032)
    else {
        panic!("the session restores: {restored:?}");
    };
    assert_ne!(second, first);
    let portal::PolicyReply::CaptureApproved { source, .. } = *approval else {
        panic!("one remembered display is shared");
    };
    assert!(
        matches!(source, DesktopCaptureSource::Monitor { display: ref shared, .. } if *shared == display)
    );

    // A picture being taken holds nothing back that asks nothing.
    open_snip(&mut state);
    let during = remembered_share_start(&mut state, 207, &installed, Some(&second));
    let portal::PolicyReply::Remembered {
        restore_token: second,
        ..
    } = policy_reply_in(&during, 2072)
    else {
        panic!("the session restores while the snipping tool stands: {during:?}");
    };
    assert!(owned_generation_state(&state).portal_questions.is_empty());
    close_snip(&mut state);

    // A used key is spent, and another program cannot use a valid one.
    remembered_share_start(&mut state, 204, &installed, Some(&first));
    assert!(owned_generation_state(&state).portal_picker.is_some());
    cancel_portal_picker(&mut state);
    let mut other = asking_program("/usr/bin/obs", 5152);
    other.installed_program = Some("/usr/bin/obs".to_owned());
    remembered_share_start(&mut state, 205, &other, Some(&second));
    assert!(owned_generation_state(&state).portal_picker.is_some());
    cancel_portal_picker(&mut state);

    let snapshot = sharing_snapshot(&screen_sharing_settings(
        &mut state,
        serde_json::json!({"operation": "query"}),
    ));
    assert_eq!(snapshot["programs"][0]["program"], "/usr/bin/sunshine");
    assert_eq!(snapshot["programs"][0]["displays"][0], display.as_str());
    sharing_snapshot(&screen_sharing_settings(
        &mut state,
        serde_json::json!({"operation": "set_remember", "remember": false}),
    ));
    assert!(persistent_state(&state).screen_sharing.programs.is_empty());
    remembered_share_start(&mut state, 206, &installed, Some(&second));
    let picker = owned_generation_state(&state).portal_picker.unwrap();
    assert_eq!(picker.remember, None, "off forgets and stops offering");
}

/// Remembered tokens key by broker-verified identity rather than executable path so Flatpaks
/// sharing xdg-dbus-proxy stay isolated and sandboxed apps never bind to their host binary.
#[test]
fn confined_applications_are_remembered_by_their_verified_identity() {
    let mut state = desk_state();
    let display = state.displays[0].name.clone();
    sharing_snapshot(&screen_sharing_settings(
        &mut state,
        serde_json::json!({"operation": "set_remember", "remember": true}),
    ));
    let flatpak = |application_id: &str, pid| {
        let mut origin = asking_program("/usr/bin/xdg-dbus-proxy", pid);
        origin.confined_application = Some(Box::new(ConfinedApplication::Flatpak {
            application_id: application_id.to_owned(),
        }));
        origin
    };
    let mut sandboxed = asking_program("/usr/bin/python3", 6103);
    sandboxed.installed_program = Some("/usr/bin/python3".to_owned());
    sandboxed.confined_application = Some(Box::new(ConfinedApplication::Sandboxed {
        application_id: "notes".to_owned(),
        sandbox_id: "org.seeddesk.app.repo.notes_0a1b2c3d4e5f".to_owned(),
    }));
    let remember = |state: &mut DesktopState, serial: u64, origin: &DesktopServiceOrigin| {
        remembered_share_start(state, serial, origin, None);
        let remembered = owned_generation_state(state)
            .portal_picker
            .unwrap()
            .remember
            .unwrap();
        update_generation_state(state, |generation| {
            generation.portal_picker.as_mut().unwrap().selected =
                Some(PortalSourceChoice::Monitor {
                    display: display.clone(),
                });
        });
        let approved = approve_portal_picker(state);
        let portal::PolicyReply::Remembered { restore_token, .. } =
            policy_reply_in(&approved, serial * 10 + 2)
        else {
            panic!("the approval is remembered: {approved:?}");
        };
        (remembered, restore_token)
    };
    let (first, first_token) = remember(&mut state, 210, &flatpak("org.example.One", 6101));
    let (second, _) = remember(&mut state, 211, &flatpak("org.example.Two", 6102));
    let (notes, _) = remember(&mut state, 212, &sandboxed);
    assert_eq!(first, "flatpak:org.example.One");
    assert_eq!(second, "flatpak:org.example.Two");
    assert_eq!(
        notes,
        "seeddesk-app:notes:org.seeddesk.app.repo.notes_0a1b2c3d4e5f"
    );

    remembered_share_start(
        &mut state,
        213,
        &flatpak("org.example.Two", 6104),
        Some(&first_token),
    );
    assert!(owned_generation_state(&state).portal_picker.is_some());
    cancel_portal_picker(&mut state);

    let snapshot = sharing_snapshot(&screen_sharing_settings(
        &mut state,
        serde_json::json!({"operation": "query"}),
    ));
    let rows = snapshot["programs"].as_array().unwrap();
    let named = rows
        .iter()
        .map(|row| (row["program"].as_str().unwrap(), row["name"].as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        named,
        [
            ("flatpak:org.example.One", Some("org.example.One")),
            ("flatpak:org.example.Two", Some("org.example.Two")),
            (
                "seeddesk-app:notes:org.seeddesk.app.repo.notes_0a1b2c3d4e5f",
                Some("notes")
            ),
        ]
    );
    assert!(
        !serde_json::to_string(&persistent_state(&state).screen_sharing)
            .unwrap()
            .contains("/usr/bin/"),
        "no confined application is remembered as a host file"
    );
}

#[test]
fn only_settings_may_read_or_change_remembered_screen_sharing() {
    let mut state = desk_state();
    let action = app_service_call(
        &mut state,
        78,
        "streaming-server",
        10,
        asking_program("/usr/bin/sunshine", 5150),
        serde_json::to_vec(&serde_json::json!({
            "service": "screen_sharing_preferences",
            "version": 1,
            "operation": "set_remember",
            "remember": true
        }))
        .unwrap(),
    );
    let snapshot = sharing_snapshot(&action);
    assert_eq!(snapshot["remember"], false);
    assert!(snapshot["error"].is_string());
    assert!(!persistent_state(&state).screen_sharing.remember);
}

fn sunshine_call(
    state: &mut DesktopState,
    request: u64,
    instance: DesktopApplicationInstance,
    origin: &DesktopServiceOrigin,
    call: portal::PolicyCall,
) -> DesktopAction {
    portal_service_call(
        state,
        request,
        "streaming-server",
        instance,
        origin.clone(),
        portal::encode_policy_call(call).unwrap(),
    )
}

/// Replays Sunshine's src/platform/linux/portalgrab.cpp sequence: RemoteDesktop
/// (keyboard/pointer/touch, persist until revoked, embedded-cursor monitor with multiple), falling
/// back to ScreenCast on refusal; returns (start_request, action, remote_kept).
fn sunshine_start(
    state: &mut DesktopState,
    serial: u64,
    origin: &DesktopServiceOrigin,
    token: Option<&str>,
) -> (u64, DesktopAction, bool) {
    let instance = DesktopApplicationInstance::Launch { serial };
    let base = serial * 100;
    let remote = format!("/org/freedesktop/portal/desktop/session/1_{serial}/remote");
    let request = |name: &str| format!("/org/freedesktop/portal/desktop/request/1_{serial}/{name}");
    sunshine_call(
        state,
        base,
        instance,
        origin,
        portal::PolicyCall::CreateRemoteSession {
            request_handle: request("create_remote"),
            session_handle: remote.clone(),
        },
    );
    sunshine_call(
        state,
        base + 1,
        instance,
        origin,
        portal::PolicyCall::SelectDevices {
            request_handle: request("devices"),
            session_handle: remote.clone(),
            devices: 7,
            persist_mode: portal::PERSIST_UNTIL_REVOKED,
            restore_token: token.map(str::to_owned),
        },
    );
    let sources = sunshine_call(
        state,
        base + 2,
        instance,
        origin,
        portal::PolicyCall::SelectSources {
            request_handle: request("sources_remote"),
            session_handle: remote.clone(),
            source_types: portal::SOURCE_MONITOR,
            multiple: true,
            cursor_mode: portal::CURSOR_EMBEDDED,
            persist_mode: portal::PERSIST_NONE,
            restore_token: None,
        },
    );
    let remote_kept = matches!(
        policy_reply_in(&sources, base + 2),
        portal::PolicyReply::Accepted
    );
    let session = if remote_kept {
        remote
    } else {
        let cast = format!("/org/freedesktop/portal/desktop/session/1_{serial}/cast");
        sunshine_call(
            state,
            base + 3,
            instance,
            origin,
            portal::PolicyCall::CreateSession {
                request_handle: request("create_cast"),
                session_handle: cast.clone(),
            },
        );
        sunshine_call(
            state,
            base + 4,
            instance,
            origin,
            portal::PolicyCall::SelectSources {
                request_handle: request("sources_cast"),
                session_handle: cast.clone(),
                source_types: portal::SOURCE_MONITOR,
                multiple: true,
                cursor_mode: portal::CURSOR_EMBEDDED,
                persist_mode: portal::PERSIST_UNTIL_REVOKED,
                restore_token: token.map(str::to_owned),
            },
        );
        cast
    };
    let started = sunshine_call(
        state,
        base + 5,
        instance,
        origin,
        portal::PolicyCall::Start {
            request_handle: request("start"),
            session_handle: session,
        },
    );
    (base + 5, started, remote_kept)
}

/// The video a remembered reply shares, which never carries input.
fn remembered_video(reply: portal::PolicyReply) -> (String, DesktopCaptureSource) {
    let portal::PolicyReply::Remembered {
        restore_token,
        approval,
    } = reply
    else {
        panic!("the approval is remembered: {reply:?}");
    };
    let portal::PolicyReply::CaptureApproved { source, .. } = *approval else {
        panic!("one display's video and no input: {approval:?}");
    };
    (restore_token, source)
}

#[test]
fn sunshine_is_remembered_once_and_then_streams_unattended_without_input() {
    let mut state = desk_state();
    let display = state.displays[0].name.clone();
    let mut sunshine = asking_program("/usr/bin/sunshine", 6160);
    sunshine.installed_program = Some("/usr/bin/sunshine".to_owned());
    sharing_snapshot(&screen_sharing_settings(
        &mut state,
        serde_json::json!({"operation": "set_remember", "remember": true}),
    ));

    let (request, started, remote_kept) = sunshine_start(&mut state, 300, &sunshine, None);
    // Paired multiple-source RemoteDesktop is currently refused so Sunshine falls back to
    // ScreenCast; if later accepted, assert the RemoteDesktop branch instead (covered by
    // a_remembered_remote_desktop_session_shares_one_display_and_never_control).
    assert!(
        !remote_kept,
        "this replay covers Sunshine's ScreenCast fallback"
    );
    assert_eq!(
        started,
        DesktopAction::None,
        "the first time asks the person"
    );
    let picker = owned_generation_state(&state).portal_picker.unwrap();
    assert_eq!(portal_picker_confirm_label(&picker), "Share and remember");
    update_generation_state(&mut state, |generation| {
        generation.portal_picker.as_mut().unwrap().selected = Some(PortalSourceChoice::Monitor {
            display: display.clone(),
        });
    });
    let (mut token, source) =
        remembered_video(policy_reply_in(&approve_portal_picker(&mut state), request));
    assert!(
        matches!(source, DesktopCaptureSource::Monitor { display: ref shared, .. } if *shared == display)
    );

    for serial in 301..304 {
        let (request, started, _) = sunshine_start(&mut state, serial, &sunshine, Some(&token));
        assert!(
            owned_generation_state(&state).portal_picker.is_none(),
            "a remembered key starts without a question"
        );
        let (next, _) = remembered_video(policy_reply_in(&started, request));
        assert_ne!(next, token);
        token = next;
    }
    assert!(
        owned_generation_state(&state)
            .portal_sessions
            .iter()
            .filter_map(|session| session.remote.as_ref())
            .all(|remote| remote.input.is_none()),
        "no remembered session holds input"
    );
}

#[test]
fn a_remembered_remote_desktop_session_shares_one_display_and_never_control() {
    let mut state = desk_state();
    let display = state.displays[0].name.clone();
    let mut installed = asking_program("/usr/bin/streamer", 6170);
    installed.installed_program = Some("/usr/bin/streamer".to_owned());
    sharing_snapshot(&screen_sharing_settings(
        &mut state,
        serde_json::json!({"operation": "set_remember", "remember": true}),
    ));
    let start = |state: &mut DesktopState, serial: u64, token: Option<&str>| {
        let instance = DesktopApplicationInstance::Launch { serial };
        let session = format!("/org/freedesktop/portal/desktop/session/1_{serial}/remote");
        let request =
            |name: &str| format!("/org/freedesktop/portal/desktop/request/1_{serial}/{name}");
        sunshine_call(
            state,
            serial * 10,
            instance,
            &installed,
            portal::PolicyCall::CreateRemoteSession {
                request_handle: request("create"),
                session_handle: session.clone(),
            },
        );
        sunshine_call(
            state,
            serial * 10 + 1,
            instance,
            &installed,
            portal::PolicyCall::SelectDevices {
                request_handle: request("devices"),
                session_handle: session.clone(),
                devices: 3,
                persist_mode: portal::PERSIST_UNTIL_REVOKED,
                restore_token: token.map(str::to_owned),
            },
        );
        sunshine_call(
            state,
            serial * 10 + 2,
            instance,
            &installed,
            portal::PolicyCall::SelectSources {
                request_handle: request("sources"),
                session_handle: session.clone(),
                source_types: portal::SOURCE_MONITOR,
                multiple: false,
                cursor_mode: portal::CURSOR_EMBEDDED,
                persist_mode: portal::PERSIST_NONE,
                restore_token: None,
            },
        );
        sunshine_call(
            state,
            serial * 10 + 3,
            instance,
            &installed,
            portal::PolicyCall::Start {
                request_handle: request("start"),
                session_handle: session,
            },
        )
    };

    start(&mut state, 400, None);
    let picker = owned_generation_state(&state).portal_picker.unwrap();
    assert!(matches!(
        picker.purpose,
        PortalPickerPurpose::RemoteDesktop { .. }
    ));
    assert_eq!(portal_picker_confirm_label(&picker), "Share and remember");
    update_generation_state(&mut state, |generation| {
        generation.portal_picker.as_mut().unwrap().selected = Some(PortalSourceChoice::Monitor {
            display: display.clone(),
        });
    });
    let (token, _) = remembered_video(policy_reply_in(&approve_portal_picker(&mut state), 4003));

    let restored = start(&mut state, 401, Some(&token));
    remembered_video(policy_reply_in(&restored, 4013));
    let remote = owned_generation_state(&state)
        .portal_sessions
        .into_iter()
        .filter_map(|session| session.remote)
        .collect::<Vec<_>>();
    assert_eq!(remote.len(), 2);
    assert!(remote
        .iter()
        .all(|remote| remote.input.is_none() && !remote.connected));

    // With the setting off the same request is ordinary remote assistance,
    // answered with control only by a fresh Allow control.
    sharing_snapshot(&screen_sharing_settings(
        &mut state,
        serde_json::json!({"operation": "set_remember", "remember": false}),
    ));
    start(&mut state, 402, Some(&token));
    let picker = owned_generation_state(&state).portal_picker.unwrap();
    assert_eq!(picker.remember, None);
    assert_eq!(portal_picker_confirm_label(&picker), "Allow control");
}
