//! Confined chooser picks are walked via a test worker completed manually and collected on its
//! nudge event, keeping tests deterministic without depending on thread timing.

use super::*;
use DesktopPointerButtonState as Button;

const ASKER: DesktopApplicationInstance = DesktopApplicationInstance::Launch { serial: 7 };
const WINDOW: DesktopApplicationInstance = DesktopApplicationInstance::Launch { serial: 71 };
const APP: DesktopApplicationInstance = DesktopApplicationInstance::Launch { serial: 80 };
const APP_WINDOW: DesktopApplicationInstance = DesktopApplicationInstance::Launch { serial: 81 };

fn fresh(catalog: &HeldCatalog) -> DesktopState {
    reset_walks_for_test();
    super::super::file_chooser::forget_selection_staging();
    super::super::file_chooser::set_documents_folder_for_test(Some(PathBuf::from(
        CONFINED_DOCUMENTS,
    )));
    reset_camera_consent_press();
    reset_direct_input();
    request_began(None, None);
    let mut state = desk_state();
    // The nudge's event selects the catalog the state names.
    state.repository_catalog_id.clone_from(&catalog.identity);
    state
}

fn confined_question(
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

fn open_request(multiple: bool) -> portal::FileChooserRequest {
    file_chooser_request(
        portal::FileChooserKind::OpenFile {
            multiple,
            directory: false,
        },
        Path::new("/srv"),
    )
}

fn choose(
    state: &mut DesktopState,
    request: u64,
    ticket: &str,
    paths: &[&str],
    replacing: &[&str],
) -> DesktopAction {
    question_window_call(
        state,
        request,
        WINDOW,
        ticket,
        serde_json::json!({
            "operation": "choose",
            "paths": paths.iter().map(|path| path.as_bytes()).collect::<Vec<_>>(),
            "choices": Vec::<(String, String)>::new(),
            "filter": 0,
            "replacing": replacing.iter().map(|path| path.as_bytes()).collect::<Vec<_>>(),
        }),
    )
}

fn find_service_reply_bytes_opt(action: &DesktopAction, request: u64) -> Option<Vec<u8>> {
    flattened(action.clone())
        .into_iter()
        .find_map(|action| match action {
            DesktopAction::AnswerDesktopServiceRequest {
                request: answered,
                body,
            } if answered == request => Some(body),
            _ => None,
        })
}

fn latest_walk() -> (u64, Vec<Vec<u8>>) {
    test_walks().last().cloned().expect("a walk was started")
}

/// Completes the latest walk, each place walking to itself unless `walked`
/// names its real place and whether a link the person made leads there.
fn complete_latest(walked: &[(&str, &str, bool)]) -> u64 {
    let (walk, places) = latest_walk();
    complete_test_walk(walk, test_walk_outcome(&places, walked));
    walk
}

fn nudge(state: DesktopState) -> (DesktopState, DesktopAction) {
    expect_updated(answer_with_reader(
        BrokerRequest::Event {
            state,
            event: DesktopEvent::DesktopServiceRequest {
                request: 99_001,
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

fn files_chosen(action: &DesktopAction, broker_request: u64) -> portal::FileChooserSelection {
    match portal_reply_within(action, broker_request) {
        portal::PolicyReply::FilesChosen { selection } => selection,
        reply => panic!("expected chosen files, got {reply:?}"),
    }
}

fn refused(action: &DesktopAction, broker_request: u64) -> portal::Refusal {
    match portal_reply_within(action, broker_request) {
        portal::PolicyReply::Refused { reason } => reason,
        reply => panic!("expected a refusal, got {reply:?}"),
    }
}

fn link_cards(state: &DesktopState) -> Vec<ChooserLinksQuestion> {
    consent_views(state)
        .into_iter()
        .filter_map(|view| match view {
            ConsentView::ChooserLinks(question) => Some(question),
            _ => None,
        })
        .collect()
}

fn press_card(
    state: &mut DesktopState,
    choice: seeddesk_core::camera_portal::CameraConsentChoice,
) -> DesktopAction {
    settle_consent_for_test(state);
    let target = camera_consent_layout(state)
        .expect("the card is shown")
        .buttons
        .iter()
        .find(|button| button.choice == choice)
        .expect("the card offers the answer")
        .rectangle;
    state.pointer = super::super::portal_test_support::rect_center(target);
    handle_portal_pointer_button(state, PRIMARY_POINTER_BUTTON, Button::Pressed);
    handle_portal_pointer_button(state, PRIMARY_POINTER_BUTTON, Button::Released)
        .expect("the card takes the press")
}

/// The desktop reloads: its state crosses as it is written, and no walk
/// thread or staged page crosses.
fn reload(state: &mut DesktopState) {
    let encoded = serde_json::to_value(&*generation_state(state)).unwrap();
    let decoded: GenerationState = serde_json::from_value(encoded).unwrap();
    validate_portal_state(state, &decoded, false).expect("the new desktop accepts the state");
    reset_walks_for_test();
    super::super::file_chooser::forget_selection_staging();
    write_generation_state(state, decoded);
    restart_chooser_walks(state);
}

fn held_phases(state: &DesktopState) -> Vec<HeldPhase> {
    generation_state(state)
        .portal_questions
        .iter()
        .filter_map(|question| question.held().map(|held| held.phase.clone()))
        .collect()
}

#[test]
fn a_confined_pick_through_a_root_placed_link_answers_its_real_path_without_a_card() {
    let catalog = file_chooser_catalog();
    let mut state = fresh(&catalog);
    let ticket = confined_question(&mut state, 220, open_request(false));
    let chosen = choose(&mut state, 9101, &ticket, &["/srv/link/report.txt"], &[]);
    assert_eq!(chooser_answer(&chosen)["result"], "accepted");
    assert!(
        generation_state(&state).portal_file_chooser.is_none(),
        "the window is answered at once and the question slot is free"
    );
    assert_eq!(
        state.wake_after_micros, None,
        "nothing wakes while it walks"
    );
    assert_eq!(latest_walk().1, [b"/srv/link/report.txt".to_vec()]);
    complete_latest(&[("/srv/link/report.txt", "/data/srv/report.txt", false)]);
    let (state, action) = nudge(state);
    assert_eq!(
        files_chosen(&action, 220).paths,
        [b"/data/srv/report.txt".to_vec()]
    );
    assert!(link_cards(&state).is_empty());
    assert!(generation_state(&state).portal_questions.is_empty());
    assert_eq!(generation_state(&state).portal_file_completions.len(), 1);
}

#[test]
fn a_pick_through_a_link_the_person_made_asks_on_one_card() {
    use seeddesk_core::camera_portal::CameraConsentChoice as Choice;
    let catalog = file_chooser_catalog();
    for allow in [true, false] {
        let mut state = fresh(&catalog);
        let ticket = confined_question(&mut state, 220, open_request(true));
        choose(
            &mut state,
            9101,
            &ticket,
            &["/home/u/linked/a.txt", "/home/u/plain.txt"],
            &[],
        );
        complete_latest(&[("/home/u/linked/a.txt", "/media/u/Data/a.txt", true)]);
        let (mut state, action) = nudge(state);
        assert!(
            find_service_reply_bytes_opt(&action, 220).is_none(),
            "nothing is handed on before the person answers"
        );
        let cards = link_cards(&state);
        assert_eq!(cards.len(), 1);
        assert_eq!(
            cards[0].links,
            [ChosenLink {
                chosen: b"/home/u/linked/a.txt".to_vec(),
                target: b"/media/u/Data/a.txt".to_vec(),
                link: true,
                own_files: None,
            }]
        );
        assert_eq!(cards[0].program, "org.example.Editor");
        let action = press_card(
            &mut state,
            if allow {
                Choice::AllowForRun
            } else {
                Choice::Deny
            },
        );
        if allow {
            assert_eq!(
                files_chosen(&action, 220).paths,
                [
                    b"/media/u/Data/a.txt".to_vec(),
                    b"/home/u/plain.txt".to_vec()
                ]
            );
        } else {
            assert_eq!(refused(&action, 220), portal::Refusal::Cancelled);
        }
        assert!(link_cards(&state).is_empty());
        assert!(generation_state(&state).portal_questions.is_empty());
    }
}

#[test]
fn a_pick_through_more_links_than_one_card_shows_is_refused() {
    let catalog = file_chooser_catalog();
    let mut state = fresh(&catalog);
    let ticket = confined_question(&mut state, 220, open_request(true));
    let chosen: Vec<String> = (0..9).map(|index| format!("/home/u/l{index}/f")).collect();
    let chosen_refs: Vec<&str> = chosen.iter().map(String::as_str).collect();
    choose(&mut state, 9101, &ticket, &chosen_refs, &[]);
    let targets: Vec<String> = (0..9).map(|index| format!("/media/u/{index}/f")).collect();
    let walked: Vec<(&str, &str, bool)> = chosen
        .iter()
        .zip(&targets)
        .map(|(from, to)| (from.as_str(), to.as_str(), true))
        .collect();
    complete_latest(&walked);
    let (state, action) = nudge(state);
    assert_eq!(refused(&action, 220), portal::Refusal::InvalidState);
    assert!(link_cards(&state).is_empty());
    assert!(generation_state(&state).portal_questions.is_empty());
}

#[test]
fn an_overwrite_approval_follows_its_real_path() {
    let catalog = file_chooser_catalog();
    let mut state = fresh(&catalog);
    let ticket = confined_question(
        &mut state,
        220,
        save_request(Some("/srv/link"), Some("a.txt")),
    );
    choose(
        &mut state,
        9101,
        &ticket,
        &["/srv/link/a.txt"],
        &["/srv/link/a.txt"],
    );
    assert_eq!(
        latest_walk().1,
        [b"/srv/link".to_vec()],
        "a save walks its folder"
    );
    complete_latest(&[("/srv/link", "/data/srv", false)]);
    let (_, action) = nudge(state);
    let selection = files_chosen(&action, 220);
    assert_eq!(selection.paths, [b"/data/srv/a.txt".to_vec()]);
    assert_eq!(selection.overwrite_approved, [b"/data/srv/a.txt".to_vec()]);
}

#[test]
fn an_unconfined_pick_is_answered_at_once_as_before() {
    let catalog = file_chooser_catalog();
    let mut state = fresh(&catalog);
    let started = begin_file_chooser(&mut state, 220, ASKER, open_request(false));
    let (ticket, ..) = chooser_launch(&started);
    claim_question(&mut state, 3100, WINDOW, &ticket);
    let action = choose(&mut state, 9101, &ticket, &["/home/u/link/a.txt"], &[]);
    assert_eq!(
        files_chosen(&action, 220).paths,
        [b"/home/u/link/a.txt".to_vec()]
    );
    assert!(test_walks().is_empty(), "nothing is walked");
}

#[test]
fn a_walk_result_after_its_answer_ended_is_dropped() {
    let catalog = file_chooser_catalog();
    // Cancelled by the request's own close, then by locking.
    for lock in [false, true] {
        let mut state = fresh(&catalog);
        let ticket = confined_question(&mut state, 220, open_request(false));
        choose(&mut state, 9101, &ticket, &["/home/u/a.txt"], &[]);
        let ended = if lock {
            lock_desktop(&mut state)
        } else {
            portal_service_call(
                &mut state,
                230,
                "trusted-browser",
                ASKER,
                asking_program("/usr/bin/example", 4242),
                portal::encode_policy_call(portal::PolicyCall::CancelRequest {
                    request_handle: "/org/freedesktop/portal/desktop/request/1_2/choose_220"
                        .to_owned(),
                })
                .unwrap(),
            )
        };
        assert!(matches!(
            refused(&ended, 220),
            portal::Refusal::Cancelled | portal::Refusal::Locked
        ));
        assert!(generation_state(&state).portal_questions.is_empty());
        complete_latest(&[]);
        let (_, action) = nudge(state);
        assert!(find_service_reply_bytes_opt(&action, 220).is_none());
    }
}

#[test]
fn a_ninth_check_is_refused_in_its_window_and_so_is_a_walk_that_cannot_start() {
    let catalog = file_chooser_catalog();
    let mut state = fresh(&catalog);
    for index in 0..8_u64 {
        let ticket = confined_question(&mut state, 220 + index, open_request(false));
        choose(&mut state, 9101 + index, &ticket, &["/home/u/a.txt"], &[]);
    }
    assert_eq!(chooser_checks_standing(&generation_state(&state)), 8);
    validate_portal_state(&state, &generation_state(&state), false).unwrap();
    let ticket = confined_question(&mut state, 240, open_request(false));
    let ninth = choose(&mut state, 9200, &ticket, &["/home/u/a.txt"], &[]);
    assert_eq!(chooser_answer(&ninth)["result"], "unavailable");
    assert_eq!(chooser_answer(&ninth)["reason"], CHECKS_FULL);
    assert!(
        generation_state(&state).portal_file_chooser.is_some(),
        "the window stays open with its question"
    );

    let mut state = fresh(&catalog);
    let ticket = confined_question(&mut state, 220, open_request(false));
    refuse_walk_starts_for_test(true);
    let refused_start = choose(&mut state, 9101, &ticket, &["/home/u/a.txt"], &[]);
    refuse_walk_starts_for_test(false);
    assert_eq!(chooser_answer(&refused_start)["reason"], CHECKS_FULL);
    assert!(generation_state(&state).portal_file_chooser.is_some());
}

#[test]
fn the_bound_of_eight_checks_crosses_a_reload() {
    let catalog = asking_app_catalog();
    let mut state = fresh(&catalog);
    // Seven held answers walking, one waiting with its card's rows.
    for index in 0..8_u64 {
        let ticket = confined_question(&mut state, 220 + index, open_request(false));
        choose(&mut state, 9101 + index, &ticket, &["/home/u/l/a.txt"], &[]);
    }
    let (first, _) = test_walks()[0].clone();
    complete_test_walk(
        first,
        test_walk_outcome(
            &[b"/home/u/l/a.txt".to_vec()],
            &[("/home/u/l/a.txt", "/media/a.txt", true)],
        ),
    );
    // A chooser question stands open, so the card waits behind it.
    let started = begin_file_chooser_from(
        &mut state,
        300,
        DesktopApplicationInstance::Launch { serial: 8 },
        confined_flatpak_origin(),
        open_request(false),
    );
    let (ticket, ..) = chooser_launch(&started);
    claim_question(&mut state, 3100, WINDOW, &ticket);
    let (mut state, _) = nudge(state);
    assert_eq!(
        held_phases(&state)
            .iter()
            .filter(|phase| matches!(phase, HeldPhase::Waiting { .. }))
            .count(),
        1
    );
    reload(&mut state);
    assert_eq!(test_walks().len(), 7, "the walking answers walk again");
    let ninth = choose(&mut state, 9300, &ticket, &["/home/u/a.txt"], &[]);
    assert_eq!(chooser_answer(&ninth)["reason"], CHECKS_FULL);

    let (walk, places) = test_walks()[0].clone();
    complete_test_walk(walk, test_walk_outcome(&places, &[]));
    let (mut state, action) = nudge(state);
    assert!(matches!(
        portal_reply_within(&action, 221),
        portal::PolicyReply::FilesChosen { .. }
    ));
    let accepted = choose(&mut state, 9301, &ticket, &["/home/u/a.txt"], &[]);
    assert_eq!(chooser_answer(&accepted)["result"], "accepted");
}

#[test]
fn a_stuck_walks_place_is_freed_when_its_app_ends() {
    let catalog = file_chooser_catalog();
    let mut state = fresh(&catalog);
    for index in 0..8_u64 {
        let started = begin_file_chooser_from(
            &mut state,
            220 + index,
            DesktopApplicationInstance::Launch { serial: 30 + index },
            confined_flatpak_origin(),
            open_request(false),
        );
        let (ticket, ..) = chooser_launch(&started);
        claim_question(&mut state, 3100 + index, WINDOW, &ticket);
        choose(&mut state, 9101 + index, &ticket, &["/home/u/a.txt"], &[]);
    }
    let stuck = test_walks()[0].0;
    let ended = stop_portal_application(
        &mut state,
        "trusted-browser",
        DesktopApplicationInstance::Launch { serial: 30 },
    );
    assert_eq!(refused(&ended, 220), portal::Refusal::Cancelled);
    assert_eq!(chooser_checks_standing(&generation_state(&state)), 7);
    let ticket = confined_question(&mut state, 400, open_request(false));
    let accepted = choose(&mut state, 9400, &ticket, &["/home/u/a.txt"], &[]);
    assert_eq!(chooser_answer(&accepted)["result"], "accepted");
    complete_test_walk(stuck, test_walk_outcome(&[b"/home/u/a.txt".to_vec()], &[]));
    let (_, action) = nudge(state);
    assert!(find_service_reply_bytes_opt(&action, 220).is_none());
}

fn sandboxed_question(state: &mut DesktopState, request: u64, asking: &str) -> String {
    let mut origin = asking_program("/usr/lib/seeddesk/apps/notepad", 4280);
    origin.confined_application = Some(Box::new(ConfinedApplication::Sandboxed {
        application_id: "notepad".to_owned(),
        sandbox_id: "org.seeddesk.app.repo.notepad_0a1b2c3d4e5f".to_owned(),
    }));
    let mut body = open_question(b"/home/u");
    body["asking"] = asking.into();
    body["name"] = "notes.txt".into();
    body["places"] = serde_json::json!([]);
    let started = app_service_call(
        state,
        request,
        "notepad",
        80,
        origin,
        serde_json::to_vec(&body).unwrap(),
    );
    let (ticket, ..) = chooser_launch(&started);
    claim_question(state, request + 1, APP_WINDOW, &ticket);
    ticket
}

fn app_choose(state: &mut DesktopState, request: u64, ticket: &str, path: &str) -> DesktopAction {
    question_window_call(
        state,
        request,
        APP_WINDOW,
        ticket,
        serde_json::json!({
            "operation": "choose",
            "paths": [path.as_bytes()],
            "choices": Vec::<(String, String)>::new(),
            "filter": 0,
            "replacing": Vec::<Vec<u8>>::new(),
        }),
    )
}

#[test]
fn a_sandboxed_apps_save_frees_the_slot_at_once_and_walks_its_folder() {
    use seeddesk_core::camera_portal::CameraConsentChoice as Choice;
    let catalog = asking_app_catalog();
    // Through a root-placed link: the walked path, no card.
    let mut state = fresh(&catalog);
    let ticket = sandboxed_question(&mut state, 500, "save_file");
    let accepted = app_choose(&mut state, 9500, &ticket, "/home/u/Documents/notes.txt");
    assert_eq!(chooser_answer(&accepted)["result"], "accepted");
    assert!(generation_state(&state).portal_file_chooser.is_none());
    // Another app's question while the walk runs is shown at once.
    let started = begin_file_chooser(&mut state, 600, ASKER, open_request(false));
    assert!(matches!(
        started,
        DesktopAction::LaunchApplication { .. } | DesktopAction::Batch { .. }
    ));
    assert!(generation_state(&state).portal_file_chooser.is_some());
    complete_latest(&[("/home/u/Documents", "/data/u/Documents", false)]);
    let (_, action) = nudge(state);
    let FileQuestionServiceReply::Chosen { files, .. } = file_question_reply_within(&action, 500)
    else {
        panic!("the app hears its real path");
    };
    assert_eq!(files, [b"/data/u/Documents/notes.txt".to_vec()]);

    // Through a link the person made: the card waits behind a question on
    // screen and shows when that one ends.
    for allow in [true, false] {
        let mut state = fresh(&catalog);
        let ticket = sandboxed_question(&mut state, 500, "save_file");
        app_choose(&mut state, 9500, &ticket, "/home/u/Documents/notes.txt");
        let started = begin_file_chooser(&mut state, 600, ASKER, open_request(false));
        let (other, ..) = chooser_launch(&started);
        claim_question(&mut state, 6100, WINDOW, &other);
        complete_latest(&[("/home/u/Documents", "/media/u/Data/Documents", true)]);
        let (mut state, _) = nudge(state);
        assert!(link_cards(&state).is_empty(), "the card waits its turn");
        let cancelled = question_window_call(
            &mut state,
            6101,
            WINDOW,
            &other,
            serde_json::json!({"operation": "cancel"}),
        );
        assert_eq!(refused(&cancelled, 600), portal::Refusal::Cancelled);
        let (mut state, _) = nudge(state);
        assert_eq!(
            link_cards(&state).len(),
            1,
            "the card shows once the slot is free"
        );
        let action = press_card(
            &mut state,
            if allow {
                Choice::AllowForRun
            } else {
                Choice::Deny
            },
        );
        match file_question_reply_within(&action, 500) {
            FileQuestionServiceReply::Chosen { files, .. } if allow => {
                assert_eq!(files, [b"/media/u/Data/Documents/notes.txt".to_vec()]);
            }
            FileQuestionServiceReply::Cancelled { .. } if !allow => {}
            reply => panic!("unexpected answer {reply:?}"),
        }
    }

    let mut state = fresh(&catalog);
    let ticket = sandboxed_question(&mut state, 500, "save_file");
    app_choose(&mut state, 9500, &ticket, "/home/u/Documents/notes.txt");
    let (walk, _) = latest_walk();
    complete_test_walk(walk, Err(()));
    let (_, action) = nudge(state);
    let FileQuestionServiceReply::Unavailable { reason, .. } =
        file_question_reply_within(&action, 500)
    else {
        panic!("the app hears why");
    };
    assert_eq!(reason, WALK_FAILED);
}

#[test]
fn a_sandboxed_apps_open_without_receipts_is_held_likewise() {
    let catalog = asking_app_catalog();
    let mut state = fresh(&catalog);
    let ticket = sandboxed_question(&mut state, 500, "open_file");
    let accepted = app_choose(&mut state, 9500, &ticket, "/home/u/link/notes.txt");
    assert_eq!(chooser_answer(&accepted)["result"], "accepted");
    assert_eq!(latest_walk().1, [b"/home/u/link/notes.txt".to_vec()]);
    complete_latest(&[("/home/u/link/notes.txt", "/data/notes.txt", false)]);
    let (_, action) = nudge(state);
    let FileQuestionServiceReply::Chosen { files, .. } = file_question_reply_within(&action, 500)
    else {
        panic!("the app hears its real path");
    };
    assert_eq!(files, [b"/data/notes.txt".to_vec()]);
}

#[test]
fn a_held_answer_is_retired_as_refuse_answers_it() {
    let catalog = asking_app_catalog();
    for (phase, ending) in [
        (false, 0),
        (true, 0),
        (false, 1),
        (true, 1),
        (false, 2),
        (true, 2),
    ] {
        let mut state = fresh(&catalog);
        let ticket = sandboxed_question(&mut state, 500, "save_file");
        app_choose(&mut state, 9500, &ticket, "/home/u/Documents/notes.txt");
        if phase {
            complete_latest(&[("/home/u/Documents", "/media/Documents", true)]);
            state = nudge(state).0;
            assert!(!held_phases(&state).is_empty());
            assert_ne!(held_phases(&state)[0], HeldPhase::Walking);
        }
        let action = match ending {
            0 => portal_service_request_closed(&mut state, 500),
            1 => stop_portal_application(&mut state, "notepad", APP),
            _ => lock_desktop(&mut state),
        };
        assert!(generation_state(&state).portal_questions.is_empty());
        if ending != 0 {
            assert!(matches!(
                file_question_reply_within(&action, 500),
                FileQuestionServiceReply::Cancelled { .. }
                    | FileQuestionServiceReply::Unavailable { .. }
            ));
        }
    }
}

#[test]
fn the_receipts_route_waits_for_the_walk_and_crosses_a_reload() {
    let catalog = asking_app_catalog();
    let mut state = fresh(&catalog);
    let mut origin = asking_program("/usr/lib/seeddesk/apps/notepad", 4280);
    origin.confined_application = Some(Box::new(ConfinedApplication::Sandboxed {
        application_id: "notepad".to_owned(),
        sandbox_id: "org.seeddesk.app.repo.notepad_0a1b2c3d4e5f".to_owned(),
    }));
    let mut question = open_question(b"/home/u");
    question["selection_receipts"] = true.into();
    question["key"] = "q-receipts".into();
    let started = app_service_call(
        &mut state,
        5000,
        "notepad",
        80,
        origin,
        serde_json::to_vec(&question).unwrap(),
    );
    let (ticket, ..) = chooser_launch(&started);
    claim_question(&mut state, 5001, APP_WINDOW, &ticket);
    let receipt = |device: u64, inode: u64| serde_json::json!([{"path": b"/home/u/l/a.txt", "device": device, "inode": inode, "kind": "file"}]);
    let choose_receipts = |state: &mut DesktopState, request: u64, receipts: serde_json::Value| {
        question_window_call(
            state,
            request,
            APP_WINDOW,
            &ticket,
            serde_json::json!({"operation":"choose","paths":[b"/home/u/l/a.txt"],"choices":[],"filter":0,"replacing":[],"receipts":receipts}),
        )
    };
    let waiting = choose_receipts(&mut state, 5010, receipt(1, 2));
    assert_eq!(
        waiting,
        DesktopAction::None,
        "the window waits for the walk"
    );
    let again = choose_receipts(&mut state, 5011, receipt(1, 1));
    assert_eq!(chooser_answer(&again)["result"], "unavailable");
    reload(&mut state);
    assert_eq!(
        test_walks().len(),
        1,
        "the check walks again after the reload"
    );

    // A receipt for another object than the one walked is refused: the test
    // outcome gives the first place device 1, inode 1.
    complete_latest(&[("/home/u/l/a.txt", "/data/a.txt", false)]);
    let (_, places) = latest_walk();
    assert_eq!(places, [b"/home/u/l/a.txt".to_vec()]);
    let (mut state, action) = nudge(state);
    let body = find_service_reply_bytes_opt(&action, 5010).expect("the window hears the refusal");
    let answer: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(answer["reason"], CHOICE_CHANGED);

    choose_receipts(&mut state, 5020, receipt(1, 1));
    complete_latest(&[("/home/u/l/a.txt", "/data/a.txt", false)]);
    let (state, action) = nudge(state);
    let body = flattened(action)
        .into_iter()
        .find_map(|action| match action {
            DesktopAction::SendDesktopServiceEvent {
                request: 5000,
                body,
            } => Some(body),
            _ => None,
        })
        .expect("the selection is handed on");
    let FileQuestionServiceReply::Selected {
        files, receipts, ..
    } = serde_json::from_slice(&body).unwrap()
    else {
        panic!("selected objects");
    };
    assert_eq!(files, [b"/data/a.txt".to_vec()]);
    assert_eq!(receipts[0].path, b"/data/a.txt".to_vec());
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .unwrap()
            .acquiring,
        Some(5020)
    );
}

#[test]
fn the_paged_route_waits_for_the_walk_and_a_reload_ends_its_transfer() {
    let (catalog, _folder, mut state, ticket, _asker, window) = paged_chooser_fixture();
    reset_walks_for_test();
    state.repository_catalog_id.clone_from(&catalog.identity);
    update_generation_state(&mut state, |generation| {
        generation.portal_file_chooser.as_mut().unwrap().origin = confined_flatpak_origin();
    });
    for operation in [
        serde_json::json!({"operation":"begin","transfer":"one","choices":[],"filter":0}),
        serde_json::json!({"operation":"append","transfer":"one","sequence":0,"paths":[b"/home/u/l/a".to_vec(), b"/home/u/b".to_vec()],"replacing":[]}),
    ] {
        paged_window_call(&mut state, window, &ticket, operation);
    }
    let submitted = paged_window_call(
        &mut state,
        window,
        &ticket,
        serde_json::json!({"operation":"submit","transfer":"one","pages":1}),
    );
    assert_eq!(chooser_answer(&submitted)["result"], "pending");
    assert!(
        find_service_reply_bytes_opt(&submitted, 220).is_none(),
        "the helper waits for the walk"
    );
    assert_eq!(
        paged_window_call(
            &mut state,
            window,
            &ticket,
            serde_json::json!({"operation":"status","transfer":"one"})
        ),
        DesktopAction::None
    );
    complete_latest(&[("/home/u/l/a", "/data/a", false)]);
    let (mut state, action) = nudge(state);
    let portal::PolicyReply::FileSelectionReady { .. } = portal_reply_within(&action, 220) else {
        panic!("the selection is ready after the walk");
    };
    let handle = paged_handle(&state);
    let page = portal_reply_from(paged_policy_call(
        &mut state,
        DesktopApplicationInstance::Launch { serial: 44 },
        portal::PolicyCall::PullFileSelection {
            request_handle: handle,
            transfer: "one".into(),
            page: 0,
            offset: 0,
        },
    ));
    let portal::PolicyReply::FileSelectionPage { paths, .. } = page else {
        panic!("a page");
    };
    assert_eq!(paths, [b"/data/a".to_vec(), b"/home/u/b".to_vec()]);

    // Across a reload, the staged pages are gone and the transfer ends with
    // today's refusal.
    let (catalog, _folder, mut state, ticket, _asker, window) = paged_chooser_fixture();
    reset_walks_for_test();
    state.repository_catalog_id.clone_from(&catalog.identity);
    update_generation_state(&mut state, |generation| {
        generation.portal_file_chooser.as_mut().unwrap().origin = confined_flatpak_origin();
    });
    for operation in [
        serde_json::json!({"operation":"begin","transfer":"one","choices":[],"filter":0}),
        serde_json::json!({"operation":"append","transfer":"one","sequence":0,"paths":[b"/home/u/a".to_vec()],"replacing":[]}),
        serde_json::json!({"operation":"submit","transfer":"one","pages":1}),
    ] {
        paged_window_call(&mut state, window, &ticket, operation);
    }
    reload(&mut state);
    assert!(test_walks().is_empty());
    let status = chooser_answer(&paged_window_call(
        &mut state,
        window,
        &ticket,
        serde_json::json!({"operation":"status","transfer":"one"}),
    ));
    assert_eq!(
        status["reason"],
        "SeedDesk could not take this selection. Confirm again."
    );
}
