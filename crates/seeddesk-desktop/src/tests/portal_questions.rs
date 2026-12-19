struct QuestionInputTestScope;
impl QuestionInputTestScope {
    fn new() -> Self {
        reset_question_input_for_test();
        Self
    }
}
impl Drop for QuestionInputTestScope {
    fn drop(&mut self) {
        reset_question_input_for_test();
    }
}

fn queued_question_handle(request: u64) -> String {
    format!("/org/freedesktop/portal/desktop/request/1_2/queued_{request}")
}

fn queued_question_policy(
    state: &mut DesktopState,
    request: u64,
    serial: u64,
    call: portal::PolicyCall,
) -> DesktopAction {
    portal_service_call(
        state,
        request,
        "trusted-browser",
        DesktopApplicationInstance::Launch { serial },
        asking_program("/usr/bin/example", 4242),
        portal::encode_policy_call(call).unwrap(),
    )
}

fn queued_screenshot(state: &mut DesktopState, request: u64, serial: u64) -> DesktopAction {
    queued_question_policy(
        state,
        request,
        serial,
        portal::PolicyCall::Screenshot {
            request_handle: queued_question_handle(request),
            interactive: true,
            target: 0,
        },
    )
}

fn queued_print(state: &mut DesktopState, request: u64, serial: u64) -> DesktopAction {
    queued_question_policy(
        state,
        request,
        serial,
        portal::PolicyCall::ChoosePrint {
            request_handle: queued_question_handle(request),
            request: Box::new(printing_request()),
        },
    )
}

#[test]
fn portal_questions_advance_fifo_only_after_the_visible_request_ends() {
    let _input = QuestionInputTestScope::new();
    let mut state = desk_state();
    assert_eq!(queued_screenshot(&mut state, 801, 1), DesktopAction::None);
    assert_eq!(queued_print(&mut state, 802, 2), DesktopAction::None);
    assert_eq!(queued_screenshot(&mut state, 803, 3), DesktopAction::None);
    assert_eq!(generation_state(&state).portal_questions.len(), 2);
    assert_eq!(
        generation_state(&state)
            .portal_picker
            .as_ref()
            .unwrap()
            .broker_request,
        801
    );
    let unchanged = state.generation_state.encode();
    assert_eq!(advance_portal_questions(&mut state), None);
    assert_eq!(
        state.generation_state, unchanged,
        "a waiting queue writes nothing while blocked"
    );

    settle_portal_question_for_test(&state);
    let (state_after, _, consumed) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert!(
        consumed,
        "ordinary decline closes this card and advances the queue"
    );
    state = state_after;
    let generation = generation_state(&state);
    let print = generation.portal_print.as_ref().unwrap();
    assert_eq!(print.broker_request, 802);
    assert_eq!(
        print.wait_micros, 500_000,
        "waiting time spends none of the visible consent wait"
    );
    assert!(
        portal_question_settle_wait(&state).is_some(),
        "the promoted print dialog settles as it arrives"
    );
    assert_eq!(generation.portal_questions[0].broker_request, 803);
    drop(generation);

    let (state, _) = pointer_event(
        state,
        DesktopEvent::DesktopServiceRequestClosed { request: 802 },
    );
    assert_eq!(
        generation_state(&state)
            .portal_picker
            .as_ref()
            .unwrap()
            .broker_request,
        803
    );
    assert!(generation_state(&state).portal_questions.is_empty());
    validate_private_state(&state).unwrap();
}

/// The share picker has the whole screen, so one asked for while a still of
/// the desktop is held waits for it, and comes up by itself once it is let go.
/// No notice names an open question: there is none.
#[test]
fn a_share_picker_asked_for_during_a_capture_waits_until_it_ends() {
    let _input = QuestionInputTestScope::new();
    let mut state = desk_state();
    open_snip(&mut state);
    assert_eq!(
        queued_screenshot(&mut state, 890, 1),
        DesktopAction::None,
        "the app waits for its answer"
    );
    refresh_scene(&mut state);
    assert!(generation_state(&state).portal_picker.is_none());
    assert!(advance_portal_questions(&mut state).is_none());
    assert_eq!(state.appearance.scene_plane, ScenePlane::Inspection);
    assert!(state.appearance.held_desktop_frame.is_some());
    assert!(waiting_notice(&state).is_none());

    close_snip(&mut state);
    assert!(advance_portal_questions(&mut state).is_some());
    refresh_scene(&mut state);
    assert!(generation_state(&state).portal_picker.is_some());
    assert_eq!(state.appearance.held_desktop_frame, None);
    assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
    assert!(
        portal_question_settle_wait(&state).is_some(),
        "a press meant for the tool does not answer the picker"
    );
    open_snip(&mut state);
    assert!(
        snip_state(&state).is_none(),
        "the tool does not open over the picker"
    );
}

#[test]
fn portal_questions_share_the_existing_bound_and_reject_descriptors_and_duplicate_handles() {
    let _input = QuestionInputTestScope::new();
    let mut state = desk_state();
    queued_screenshot(&mut state, 810, 1);
    for request in 811..818 {
        assert_eq!(
            queued_screenshot(&mut state, request, request),
            DesktopAction::None
        );
    }
    assert_eq!(
        generation_state(&state).portal_questions.len(),
        portal::MAX_PORTAL_REQUESTS - 1
    );
    assert_eq!(
        portal_reply_from(queued_screenshot(&mut state, 818, 818)),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::Limit
        }
    );
    assert_eq!(
        portal_reply_from(queued_screenshot(&mut state, 811, 811)),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::InvalidArgument
        }
    );
    let with_descriptor = handle_portal_service_request(
        &mut state,
        819,
        "trusted-browser".into(),
        DesktopApplicationInstance::Launch { serial: 819 },
        asking_program("/usr/bin/example", 4242),
        portal::encode_policy_call(portal::PolicyCall::Screenshot {
            request_handle: queued_question_handle(819),
            interactive: true,
            target: 0,
        })
        .unwrap(),
        true,
    );
    assert_eq!(
        portal_reply_from(with_descriptor),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::InvalidArgument
        }
    );
    let reserved = queued_question_policy(
        &mut state,
        820,
        820,
        portal::PolicyCall::ChooseFiles {
            request_handle: APPLICATION_QUESTION_HANDLE.into(),
            request: Box::new(file_chooser_request(
                portal::FileChooserKind::OpenFile {
                    multiple: false,
                    directory: false,
                },
                Path::new("/"),
            )),
        },
    );
    assert_eq!(
        portal_reply_from(reserved),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::InvalidArgument
        }
    );
    validate_private_state(&state).unwrap();
}

#[test]
fn waiting_file_and_capture_questions_prepare_nothing_and_reserve_the_exact_session() {
    let _input = QuestionInputTestScope::new();
    let catalog = file_chooser_catalog();
    let directory = tempfile::tempdir().unwrap();
    let instance = DesktopApplicationInstance::Launch { serial: 22 };
    let session_handle = "/org/freedesktop/portal/desktop/session/1_2/queued";
    let mut state = desk_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    queued_question_policy(
        &mut state,
        820,
        22,
        portal::PolicyCall::CreateSession {
            request_handle: queued_question_handle(820),
            session_handle: session_handle.into(),
        },
    );
    queued_question_policy(
        &mut state,
        821,
        22,
        portal::PolicyCall::SelectSources {
            restore_token: Default::default(),
            request_handle: queued_question_handle(821),
            session_handle: session_handle.into(),
            source_types: portal::SOURCE_MONITOR,
            multiple: false,
            cursor_mode: portal::CURSOR_HIDDEN,
            persist_mode: 0,
        },
    );
    queued_print(&mut state, 822, 1);
    let next_capture = generation_state(&state).next_capture;
    assert_eq!(
        begin_file_chooser(
            &mut state,
            823,
            instance,
            file_chooser_request(
                portal::FileChooserKind::OpenFile {
                    multiple: false,
                    directory: false
                },
                directory.path(),
            )
        ),
        DesktopAction::None
    );
    assert_eq!(
        queued_question_policy(
            &mut state,
            824,
            22,
            portal::PolicyCall::Start {
                request_handle: queued_question_handle(824),
                session_handle: session_handle.into(),
            }
        ),
        DesktopAction::None
    );
    let generation = generation_state(&state);
    assert!(
        generation.portal_file_chooser.is_none(),
        "a waiting file request has no ticket or launched chooser"
    );
    assert!(generation.portal_picker.is_none());
    assert!(generation.portal_pending.is_empty());
    assert!(generation.portal_screenshots.is_empty());
    assert_eq!(generation.next_capture, next_capture);
    let session = &generation.portal_sessions[0];
    assert!(!session.start_attempted);
    assert!(session.approved.is_none() && session.capture.is_none());
    drop(generation);
    assert_eq!(
        portal_reply_from(queued_question_policy(
            &mut state,
            825,
            22,
            portal::PolicyCall::Start {
                request_handle: queued_question_handle(825),
                session_handle: session_handle.into(),
            }
        )),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::InvalidState
        }
    );

    let mut closed_session = state.clone();
    queued_question_policy(
        &mut closed_session,
        826,
        22,
        portal::PolicyCall::CloseSession {
            session_handle: session_handle.into(),
        },
    );
    assert!(generation_state(&closed_session).portal_sessions.is_empty());
    assert_eq!(generation_state(&closed_session).portal_questions.len(), 1);
    assert_eq!(
        generation_state(&closed_session).portal_questions[0].broker_request,
        823
    );

    let (state, action) = pointer_event(
        state,
        DesktopEvent::DesktopServiceRequestClosed { request: 822 },
    );
    let _ = chooser_launch(&action);
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .unwrap()
            .broker_request,
        823
    );
    assert!(!generation_state(&state).portal_sessions[0].start_attempted);
    assert_eq!(
        generation_state(&state).portal_questions[0].broker_request,
        824
    );
}

#[test]
fn waiting_questions_are_removed_by_exact_request_instance_session_and_lock() {
    let _input = QuestionInputTestScope::new();
    let mut state = desk_state();
    queued_screenshot(&mut state, 830, 1);
    queued_print(&mut state, 831, 2);
    queued_screenshot(&mut state, 832, 3);
    queued_question_policy(
        &mut state,
        833,
        3,
        portal::PolicyCall::CancelRequest {
            request_handle: queued_question_handle(831),
        },
    );
    assert_eq!(
        generation_state(&state).portal_questions.len(),
        2,
        "another launch cannot cancel a waiting request"
    );
    // The broker may lose the original friendly name while preserving the exact instance.
    let cancelled = portal_service_call(
        &mut state,
        834,
        "application",
        DesktopApplicationInstance::Launch { serial: 2 },
        asking_program("/usr/bin/example", 4242),
        portal::encode_policy_call(portal::PolicyCall::CancelRequest {
            request_handle: queued_question_handle(831),
        })
        .unwrap(),
    );
    assert!(matches!(cancelled, DesktopAction::Batch { .. }));
    assert_eq!(
        generation_state(&state).portal_questions[0].broker_request,
        832
    );
    portal_service_request_closed(&mut state, 831);
    assert_eq!(generation_state(&state).portal_questions.len(), 1);
    portal_service_request_closed(&mut state, 832);
    assert!(generation_state(&state).portal_questions.is_empty());
    queued_print(&mut state, 835, 2);
    update_generation_state(&mut state, |generation| {
        let _ = remove_portal_application(
            generation,
            "trusted-browser",
            DesktopApplicationInstance::Launch { serial: 9 },
        );
    });
    assert_eq!(generation_state(&state).portal_questions.len(), 1);
    update_generation_state(&mut state, |generation| {
        let _ = remove_portal_application(
            generation,
            "trusted-browser",
            DesktopApplicationInstance::Launch { serial: 2 },
        );
    });
    assert!(generation_state(&state).portal_questions.is_empty());
    queued_print(&mut state, 836, 2);
    let _ = lock_desktop(&mut state);
    assert!(generation_state(&state).locked());
    assert!(generation_state(&state).portal_questions.is_empty());
    assert!(generation_state(&state).portal_picker.is_none());
    assert_eq!(advance_portal_questions(&mut state), None);
}

#[test]
fn waiting_questions_restore_metadata_and_refuse_a_vanished_or_rebound_parent() {
    let _input = QuestionInputTestScope::new();
    let mut state = desk_state();
    let instance = DesktopApplicationInstance::Launch { serial: 2 };
    state.windows[0].application_id = Some("trusted-browser".into());
    state.windows[0].application_instance = Some(instance);
    state.windows[0].external_parent_handles = vec!["wayland:queued-parent".into()];
    queued_screenshot(&mut state, 840, 1);
    let mut request = printing_request();
    request.parent_window = "wayland:queued-parent".into();
    queued_question_policy(
        &mut state,
        841,
        2,
        portal::PolicyCall::ChoosePrint {
            request_handle: queued_question_handle(841),
            request: Box::new(request),
        },
    );
    let expected = generation_state(&state).portal_questions.clone();
    let mut restored = restore_state(state);
    assert_eq!(generation_state(&restored).portal_questions, expected);
    assert!(generation_state(&restored).portal_print.is_none());
    let parent = expected[0].parent.unwrap();
    restored.windows.retain(|window| window.id != parent);
    validate_private_state(&restored)
        .expect("ordinary parent loss must not reject the whole generation");
    portal_service_request_closed(&mut restored, 840);
    assert_eq!(
        portal_reply_from(advance_portal_questions(&mut restored).unwrap()),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::SourceGone
        }
    );
    assert!(generation_state(&restored).portal_print.is_none());

    let mut invalid = owned_generation_state(&restored);
    invalid.portal_questions = expected;
    invalid.portal_questions[0].kind = WaitingQuestionKind::Portal {
        call: portal::PolicyCall::BeginStream {
            session_handle: "/org/freedesktop/portal/desktop/session/1_2/unsupported".into(),
            capture: 7,
        },
    };
    write_generation_state(&mut restored, invalid);
    assert!(
        validate_private_state(&restored).is_err(),
        "a restore cannot turn metadata into descriptor or capture work"
    );
}

#[test]
fn promoted_questions_fence_old_keys_and_retain_pointer_releases() {
    let _input = QuestionInputTestScope::new();
    let mut state = desk_state();
    queued_screenshot(&mut state, 850, 1);
    queued_screenshot(&mut state, 851, 2);
    let mut key = key_press(ESCAPE_EVDEV_CODE).with_serial(850);
    settle_portal_question_for_test(&state);
    let now = fixed_keyboard_clock();
    assert!(!question_shield_key(&state, &key));
    portal_service_request_closed(&mut state, 850);
    advance_portal_questions(&mut state).unwrap();
    assert_eq!(
        handle_portal_pointer_button(
            &mut state,
            PRIMARY_POINTER_BUTTON,
            DesktopPointerButtonState::Pressed
        ),
        Some(DesktopAction::None)
    );
    fix_keyboard_clock(now + BAR_SETTLE + Duration::from_millis(1));
    assert!(
        question_shield_key(&state, &key),
        "a key held from the old question stays fenced after the arrival wait"
    );
    key.state = ShortcutKeyState::Released;
    assert!(question_shield_key(&state, &key));
    key.state = ShortcutKeyState::Pressed;
    key.press_serial += 1;
    assert!(
        !question_shield_key(&state, &key),
        "only a fresh stroke reaches the new question"
    );
    assert_eq!(
        handle_portal_pointer_button(
            &mut state,
            PRIMARY_POINTER_BUTTON,
            DesktopPointerButtonState::Released
        ),
        Some(DesktopAction::None)
    );
    assert_eq!(
        generation_state(&state)
            .portal_picker
            .as_ref()
            .unwrap()
            .broker_request,
        851
    );
    assert!(generation_state(&state).portal_screenshots.is_empty());
    // A replacement generation has no old monotonic arrival reading. The
    // retained marker makes its first local stroke start a fresh fence.
    reset_question_input_for_test();
    assert!(question_shield_key(&state, &key));
    let mut lock = key;
    lock.evdev_code = LOCK_EVDEV_CODE;
    lock.modifiers.logo = true;
    assert!(
        !question_shield_key(&state, &lock),
        "locking remains available during arrival"
    );
}

/// An app's colour pick is an open dialog a portal question waits behind:
/// the screenshot is not refused, it comes up when the pick ends.
#[test]
fn a_share_picker_asked_for_during_a_colour_pick_waits_until_it_ends() {
    let _input = QuestionInputTestScope::new();
    let mut state = color_selecting();
    assert_eq!(
        queued_screenshot(&mut state, 890, 1),
        DesktopAction::None,
        "the app waits for its answer"
    );
    refresh_scene(&mut state);
    assert!(generation_state(&state).portal_picker.is_none());
    assert_ne!(state.appearance.scene_plane, ScenePlane::Exclusive);
    assert!(state.appearance.held_desktop_frame.is_some());

    let _ = cancel_color(&mut state);
    assert!(advance_portal_questions(&mut state).is_some());
    refresh_scene(&mut state);
    assert_eq!(
        generation_state(&state)
            .portal_picker
            .as_ref()
            .map(|picker| picker.broker_request),
        Some(890)
    );
    assert_eq!(state.appearance.held_desktop_frame, None);
    assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
}

type PickPhase = fn() -> DesktopState;

/// A file question asked during an app's colour pick, in any of its phases,
/// waits in the queue and opens its chooser when the pick ends: the desktop
/// never stands a chooser beside a pick.
#[test]
fn a_file_question_asked_during_a_colour_pick_waits_until_the_pick_ends() {
    let _input = QuestionInputTestScope::new();
    let catalog = asking_app_catalog();
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path().as_os_str().as_bytes();
    let phases: [(&str, PickPhase); 3] = [
        ("question", color_fixture),
        ("selecting", color_selecting),
        ("approved", || color_approved().0),
    ];
    for (phase, pick) in phases {
        for mutator in [false, true] {
            let mut state = pick();
            state.repository_catalog_id.clone_from(&catalog.identity);
            let picking = generation_state(&state)
                .portal_color
                .as_ref()
                .unwrap()
                .phase;
            let (request, action) = if mutator {
                (
                    862,
                    mutator_save_question(&mut state, 862, MUTATOR_APPLICATION_ID, dir),
                )
            } else {
                (
                    861,
                    application_question(&mut state, 861, "notepad", 10, &open_question(dir)),
                )
            };
            assert_eq!(action, DesktopAction::None, "{phase}, mutator {mutator}");
            let generation = generation_state(&state);
            assert!(generation.portal_file_chooser.is_none(), "{phase}");
            assert_eq!(generation.portal_questions.len(), 1, "{phase}");
            assert_eq!(
                generation.portal_color.as_ref().map(|color| color.phase),
                Some(picking)
            );
            validate_color_state(&state, &generation, true).unwrap();
            validate_waiting_questions(&state, &generation).unwrap();
            assert!(advance_portal_questions(&mut state).is_none(), "{phase}");

            let _ = cancel_color(&mut state);
            assert!(advance_portal_questions(&mut state).is_some(), "{phase}");
            let generation = generation_state(&state);
            assert_eq!(
                generation
                    .portal_file_chooser
                    .as_ref()
                    .map(|chooser| chooser.broker_request),
                Some(request),
                "{phase}, mutator {mutator}"
            );
            assert!(generation.portal_questions.is_empty());
        }
    }
}

#[test]
fn native_file_questions_wait_without_launching_or_subscribing_to_places() {
    let _input = QuestionInputTestScope::new();
    let catalog = asking_app_catalog();
    let directory = tempfile::tempdir().unwrap();
    let mut state = desk_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    queued_screenshot(&mut state, 860, 1);
    let mut call = open_question(directory.path().as_os_str().as_bytes());
    call["key"] = "queued-native".into();
    call["selection_receipts"] = true.into();
    call["place_sources"] =
        serde_json::json!([{"place":0,"revision":1,"status":null,"retry":false,"busy":false}]);
    assert_eq!(
        application_question(&mut state, 861, "notepad", 10, &call),
        DesktopAction::None
    );
    assert!(generation_state(&state).portal_file_chooser.is_none());
    assert_eq!(generation_state(&state).portal_questions.len(), 1);
    let queued = (*generation_state(&state)).clone();
    assert!(matches!(&queued.portal_questions[0].kind,
        WaitingQuestionKind::File { question } if question.selection_receipts));
    validate_waiting_questions(&state, &queued).unwrap();
    let (state, action) = pointer_event(
        state,
        DesktopEvent::DesktopServiceRequestClosed { request: 860 },
    );
    assert!(matches!(action, DesktopAction::Batch { .. }));
    let chooser = generation_state(&state)
        .portal_file_chooser
        .as_ref()
        .unwrap()
        .clone();
    assert_eq!(chooser.broker_request, 861);
    assert_eq!(chooser.place_source_key, "queued-native");
    assert!(chooser.selection_receipts);
    assert!(chooser.acquiring.is_none() && chooser.confirming.is_none());
    assert_eq!(chooser.place_sources.len(), 1);
    assert!(chooser.places_watcher.is_none());

    // A restored waiting request cannot alias a capture or either stage of
    // another chooser's selected-object exchange.
    let request = queued.portal_questions[0].clone();
    let mut with_capture = queued.clone();
    with_capture.portal_pending.push(PortalPending {
        broker_request: request.broker_request,
        request_handle: queued_question_handle(request.broker_request),
        application_id: request.application_id.clone(),
        application_instance: request.application_instance,
        kind: PortalPendingKind::WriteScreenshot { capture: 1 },
    });
    assert!(validate_waiting_questions(&state, &with_capture).is_err());
    for confirming in [false, true] {
        let mut with_exchange = queued.clone();
        let mut other = chooser.clone();
        other.broker_request = 862;
        if confirming {
            other.confirming = Some(request.broker_request);
        } else {
            other.acquiring = Some(request.broker_request);
        }
        with_exchange.portal_file_chooser = Some(other);
        assert!(validate_waiting_questions(&state, &with_exchange).is_err());
    }

    let mut malformed = queued.clone();
    let WaitingQuestionKind::File { question } = &mut malformed.portal_questions[0].kind else {
        panic!("expected queued native file question");
    };
    question.place_source_key.clear();
    question.place_sources.clear();
    assert!(validate_waiting_questions(&state, &malformed).is_err());
    let mut wrong_kind = queued;
    let WaitingQuestionKind::File { question } = &mut wrong_kind.portal_questions[0].kind else {
        panic!("expected queued native file question");
    };
    question.request.kind = portal::FileChooserKind::SaveFile;
    assert!(validate_waiting_questions(&state, &wrong_kind).is_err());
}

fn waiting_notice(state: &DesktopState) -> Option<(String, String)> {
    let generation = generation_state(state);
    let notice = generation.feedback.as_ref()?;
    let FeedbackKind::QuestionWaiting { application } = &notice.kind else {
        return None;
    };
    Some((application.clone(), feedback_notice_label(&notice.kind)))
}

/// An app queued behind another file question takes no input of its own; the UI shows the blocking
/// question and re-notifies which app is waiting both when it asks and on any press or key into it.
#[test]
fn an_app_left_waiting_behind_another_question_is_explained_and_the_question_shown() {
    let _input = QuestionInputTestScope::new();
    let catalog = asking_app_catalog();
    let directory = tempfile::tempdir().unwrap();
    let mut state = desk_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    let standing = begin_file_chooser(
        &mut state,
        870,
        DesktopApplicationInstance::Launch { serial: 7 },
        file_chooser_request(
            portal::FileChooserKind::OpenFile {
                multiple: false,
                directory: false,
            },
            directory.path(),
        ),
    );
    let (ticket, ..) = chooser_launch(&standing);
    let explorer = DesktopApplicationInstance::Launch { serial: 13 };
    let notepad = DesktopApplicationInstance::Launch { serial: 80 };
    state.windows.push(DesktopWindow {
        arrival: WindowArrival::Opened,
        application_instance: Some(explorer),
        ..window_at(70, FILE_EXPLORER_APPLICATION_ID)
    });
    let (mut state, _) = event(
        state,
        DesktopEvent::WindowArrived {
            window: 70,
            desktop_initiated: true,
        },
    );
    let _ = claim_question(&mut state, 900, explorer, &ticket);
    state.windows.push(DesktopWindow {
        arrival: WindowArrival::Opened,
        application_instance: Some(notepad),
        rectangle: rect(200, 150, 400, 300),
        ..window_at(71, "notepad")
    });
    let (state, _) = event(
        state,
        DesktopEvent::WindowArrived {
            window: 71,
            desktop_initiated: true,
        },
    );
    // Where each window stands is the broker's fact; keep the two apart so
    // a press on Notepad is on nothing else.
    let mut state = state;
    for (id, x) in [(70, 0), (71, 1000)] {
        let window = state
            .windows
            .iter_mut()
            .find(|window| window.id == id)
            .unwrap();
        window.rectangle = rect(x, 100, 600, 400);
    }
    let press = |state: DesktopState, window: u64| {
        let rectangle = state
            .windows
            .iter()
            .find(|candidate| candidate.id == window)
            .unwrap()
            .rectangle;
        let at = pt(
            f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0,
            f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0,
        );
        pointer_event(
            state,
            pointer_button_on(
                PRIMARY_POINTER_BUTTON,
                at,
                DesktopPointerButtonState::Pressed,
                Some(window),
            ),
        )
        .0
    };
    let mut state = press(state, 71);
    assert_eq!(
        state.focused_window,
        Some(71),
        "{:?}",
        state
            .windows
            .iter()
            .map(|window| (window.id, window.rectangle, window.presentation.shown))
            .collect::<Vec<_>>()
    );
    assert_eq!(state.windows.last().map(|window| window.id), Some(71));
    assert_eq!(waiting_notice(&state), None);

    let asked = application_question(
        &mut state,
        871,
        "notepad",
        80,
        &open_question(directory.path().as_os_str().as_bytes()),
    );
    assert_eq!(asked, DesktopAction::None, "the question waits its turn");
    assert_eq!(generation_state(&state).portal_questions.len(), 1);
    assert_eq!(
        state.focused_window,
        Some(70),
        "the question to answer first takes the keyboard"
    );
    assert_eq!(
        state.windows.last().map(|window| window.id),
        Some(70),
        "the question to answer first stands in front of the waiting app"
    );
    assert_eq!(
        waiting_notice(&state),
        Some((
            "notepad".to_owned(),
            "Notepad is waiting until you answer the open question".to_owned()
        )),
        "the desktop says which app waits and why"
    );
    validate_private_state(&state).unwrap();

    advance_feedback_notice(&mut state, QUESTION_WAITING_NOTICE_MICROS);
    assert_eq!(waiting_notice(&state), None);
    let mut state = press(state, 71);
    assert_eq!(state.focused_window, Some(70));
    assert_eq!(state.windows.last().map(|window| window.id), Some(70));
    assert_eq!(
        waiting_notice(&state).map(|(application, _)| application),
        Some("notepad".to_owned())
    );

    advance_feedback_notice(&mut state, QUESTION_WAITING_NOTICE_MICROS);
    state.focused_window = Some(71);
    let (mut state, _, consumed) = press_key(state, MOD_NONE, 30);
    assert!(!consumed, "the key still goes to the app");
    assert_eq!(state.focused_window, Some(71));
    assert_eq!(
        waiting_notice(&state).map(|(application, _)| application),
        Some("notepad".to_owned())
    );

    advance_feedback_notice(&mut state, QUESTION_WAITING_NOTICE_MICROS);
    let (state, _) = pointer_event(
        state,
        DesktopEvent::DesktopServiceRequestClosed { request: 870 },
    );
    assert!(generation_state(&state).portal_questions.is_empty());
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .map(|chooser| chooser.broker_request),
        Some(871)
    );
    let state = press(state, 71);
    assert_eq!(waiting_notice(&state), None);
}

#[test]
fn a_waiting_app_without_a_name_is_called_an_app() {
    assert_eq!(
        question_waiting_label("org.example.Unlisted"),
        "An app is waiting until you answer the open question"
    );
}

fn press_swallowed_now(state: &mut DesktopState) -> (bool, bool) {
    let key = question_shield_key(state, &key_press(ESCAPE_EVDEV_CODE));
    let _ = question_shield_key(state, &key_press(ESCAPE_EVDEV_CODE).released());
    let click = question_shield_pointer(
        state,
        PRIMARY_POINTER_BUTTON,
        DesktopPointerButtonState::Pressed,
    );
    if click {
        handle_portal_pointer_button(
            state,
            PRIMARY_POINTER_BUTTON,
            DesktopPointerButtonState::Released,
        );
    }
    (key, click)
}

fn remote_input_card(state: &mut DesktopState) {
    let owner = DesktopApplicationInstance::Launch { serial: 7 };
    let session = "/org/freedesktop/portal/desktop/session/1_2/settle".to_owned();
    let handle = |name: &str| format!("/org/freedesktop/portal/desktop/request/1_2/{name}");
    for (request, call) in [
        (
            721,
            portal::PolicyCall::CreateRemoteSession {
                request_handle: handle("create"),
                session_handle: session.clone(),
            },
        ),
        (
            722,
            portal::PolicyCall::SelectDevices {
                request_handle: handle("devices"),
                session_handle: session.clone(),
                devices: 7,
                persist_mode: 0,
                restore_token: None,
            },
        ),
    ] {
        assert_eq!(
            portal_reply_from(remote_policy(state, request, owner, call, false)),
            portal::PolicyReply::Accepted
        );
    }
    assert_eq!(
        remote_policy(
            state,
            723,
            owner,
            portal::PolicyCall::Start {
                request_handle: handle("start"),
                session_handle: session,
            },
            false
        ),
        DesktopAction::None
    );
    refresh_scene(state);
    assert!(generation_state(state).portal_picker.is_some());
}

/// Because a program controls when its question appears, directly started share pickers, print
/// dialogs, and remote cards must settle like promoted ones: pre-settle keys/clicks are swallowed
/// and desktop-drawn controls stay inactive.
#[test]
fn directly_started_questions_settle_before_a_key_or_click() {
    for question in ["share", "print", "remote"] {
        let _input = QuestionInputTestScope::new();
        let mut state = desk_state();
        match question {
            "share" => assert_eq!(queued_screenshot(&mut state, 700, 1), DesktopAction::None),
            "print" => {
                queued_print(&mut state, 700, 1);
                advance_print_dialog(&mut state, 500_000);
            }
            _ => remote_input_card(&mut state),
        }
        refresh_scene(&mut state);
        assert!(portal_question_settle_wait(&state).is_some(), "{question}");
        assert_eq!(press_swallowed_now(&mut state), (true, true), "{question}");
        if let Some(picker) = generation_state(&state).portal_picker.clone() {
            assert!(!portal_picker_confirm_armed(&state, &picker), "{question}");
        }
        if generation_state(&state).portal_print.is_some() {
            assert!(
                print_widget_nodes(&state)
                    .unwrap()
                    .iter()
                    .skip(1)
                    .all(|node| !node.interactive),
                "print reports its controls disabled while it settles"
            );
        }
        settle_portal_question_for_test(&state);
        assert_eq!(
            press_swallowed_now(&mut state),
            (false, false),
            "{question}"
        );
        if let Some(picker) = generation_state(&state).portal_picker.clone() {
            assert_eq!(
                portal_picker_confirm_armed(&state, &picker),
                question == "remote",
                "{question}: only the input-only card's Allow is lit at once"
            );
        }
    }
}

/// A keyboard event can be waiting behind the very answer that enables
/// the picker. Exercise both sides of that boundary with the same clock
/// reading, for each of the public capture questions.
#[test]
fn only_escape_received_after_the_capture_picker_was_enabled_cancels_it() {
    for screencast in [false, true] {
        let _input = QuestionInputTestScope::new();
        let mut state = desk_state();
        request_began(None, None);
        let opened = if screencast {
            remembered_share_start(
                &mut state,
                7,
                &asking_program("/usr/bin/example", 4242),
                None,
            )
        } else {
            queued_screenshot(&mut state, 700, 7)
        };
        assert_eq!(opened, DesktopAction::None);
        refresh_scene(&mut state);
        let request = generation_state(&state)
            .portal_picker
            .as_ref()
            .unwrap()
            .broker_request;
        assert!(portal_question_settle_wait(&state).is_some());
        request_began(Some(3), None);
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        refresh_scene(&mut state);
        assert!(portal_question_settle_wait(&state).is_none());

        // The broker had already received press 4 when it adopted that frame.
        let early = physical_key(ESCAPE_EVDEV_CODE).with_serial(4);
        request_began(Some(4), Some(4));
        let (state, _, consumed) = send_key(state, early);
        assert!(consumed);
        request_began(Some(4), None);
        let (state, _, consumed) = send_key(state, early.released());
        assert!(consumed);
        assert_eq!(
            generation_state(&state)
                .portal_picker
                .as_ref()
                .unwrap()
                .broker_request,
            request
        );

        let fresh = physical_key(ESCAPE_EVDEV_CODE).with_serial(5);
        request_began(Some(4), Some(5));
        let (state, action, consumed) = send_key(state, fresh);
        assert!(consumed);
        assert_eq!(
            portal_reply_within(&action, request),
            portal::PolicyReply::Refused {
                reason: portal::Refusal::Cancelled
            }
        );
        assert!(generation_state(&state).portal_picker.is_none());
        assert!(state.captures.is_empty());
        request_began(Some(5), None);
        let _ = send_key(state, fresh.released());
    }
}

/// A local Return no longer grants remote control: the grant is a click on
/// Allow or Enter held on the focus ring, as on every permission card.
#[test]
fn a_local_return_does_not_grant_remote_control() {
    let _input = QuestionInputTestScope::new();
    let mut state = desk_state();
    remote_input_card(&mut state);
    settle_portal_question_for_test(&state);
    let (action, consumed) = handle_key(&mut state, key_press(RETURN_EVDEV_CODE), None);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    assert!(generation_state(&state).portal_picker.is_some());
    assert!(generation_state(&state).portal_sessions[0]
        .remote
        .as_ref()
        .unwrap()
        .input
        .is_none());
}

/// A question covered by a card counts as not shown: keys go to the card in
/// front, and the question settles again when the card goes.
#[test]
fn covered_questions_settle_again_when_uncovered() {
    let _input = QuestionInputTestScope::new();
    let mut state = shutdown_confirmation(click_focus_state());
    let confirmation = owned_generation_state(&state).shutdown;
    assert!(confirmation.is_some());
    reset_question_input_for_test();
    update_generation_state(&mut state, |generation| generation.shutdown = None);
    queued_screenshot(&mut state, 710, 1);
    refresh_scene(&mut state);
    settle_portal_question_for_test(&state);
    update_generation_state(&mut state, |generation| {
        generation.shutdown.clone_from(&confirmation);
    });
    refresh_scene(&mut state);
    assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
    assert!(!state.appearance.lock_screen);
    assert!(portal_question_settle_wait(&state).is_none());
    assert!(
        !question_shield_key(&state, &key_press(TAB_EVDEV_CODE)),
        "a key meant for the confirmation reaches it"
    );
    let _ = question_shield_key(&state, &key_press(TAB_EVDEV_CODE).released());
    update_generation_state(&mut state, |generation| generation.shutdown = None);
    refresh_scene(&mut state);
    assert!(
        portal_question_settle_wait(&state).is_some(),
        "the picker settles again when the confirmation goes"
    );

    let _input = QuestionInputTestScope::new();
    let mut state = desk_state();
    queued_print(&mut state, 711, 1);
    advance_print_dialog(&mut state, 500_000);
    refresh_scene(&mut state);
    settle_portal_question_for_test(&state);
    state
        .desktop_tools
        .requests
        .push(seeddesk_core::desktop_protocol::DesktopToolRequest {
            id: 5,
            tool: seeddesk_core::desktop_protocol::DesktopTool::WindowList,
            owner: seeddesk_core::desktop_protocol::DesktopToolOwner {
                application_id: "fixture".into(),
                instance: DesktopApplicationInstance::Launch { serial: 9 },
                launch_context: 0,
            },
        });
    assert!(portal_question_settle_wait(&state).is_none());
    assert!(!question_shield_key(&state, &key_press(TAB_EVDEV_CODE)));
    let _ = question_shield_key(&state, &key_press(TAB_EVDEV_CODE).released());
    state.desktop_tools.requests.clear();
    assert!(
        portal_question_settle_wait(&state).is_some(),
        "the print dialog settles again when the card goes"
    );

    let _input = QuestionInputTestScope::new();
    let mut state = desk_state();
    queued_screenshot(&mut state, 712, 1);
    refresh_scene(&mut state);
    settle_portal_question_for_test(&state);
    let (mut state, _) = pointer_event(state, DesktopEvent::WidgetPickRequested { picker: 77 });
    assert!(generation_state(&state).widget_picker.is_some());
    assert!(portal_question_settle_wait(&state).is_none());
    update_generation_state(&mut state, |generation| generation.widget_picker = None);
    assert!(portal_question_settle_wait(&state).is_some());
}

/// A typing run under way when a question arms keeps being dropped: every
/// key it swallows starts the settle over, until a pause of a full settle.
#[test]
fn a_typing_run_keeps_a_question_settling_until_a_pause() {
    let _input = QuestionInputTestScope::new();
    let mut state = desk_state();
    let started = fixed_keyboard_clock();
    assert!(!question_shield_key(&state, &physical_key(30)));
    let _ = question_shield_key(&state, &physical_key(30).released());
    fix_keyboard_clock(started + Duration::from_millis(100));
    queued_screenshot(&mut state, 730, 1);
    refresh_scene(&mut state);
    for step in 1..=4 {
        fix_keyboard_clock(started + Duration::from_millis(100 + 400 * step));
        assert!(
            question_shield_key(&state, &physical_key(31)),
            "key {step} of the run is dropped"
        );
        let _ = question_shield_key(&state, &physical_key(31).released());
    }
    fix_keyboard_clock(started + Duration::from_millis(100 + 1_600 + 499));
    assert!(portal_question_settle_wait(&state).is_some());
    fix_keyboard_clock(started + Duration::from_millis(100 + 1_600 + 500));
    assert!(
        portal_question_settle_wait(&state).is_none(),
        "the pause ends the run"
    );
    assert!(!question_shield_key(&state, &physical_key(31)));
}

/// A desktop-drawn share picker opened after a click still settles: only a
/// file dialog the person opened takes input at once.
#[test]
fn a_share_picker_opened_after_a_click_still_settles() {
    let _input = QuestionInputTestScope::new();
    let mut state = desk_state();
    let asker = state.windows[0].id;
    note_physical_pointer_press(&state, PRIMARY_POINTER_BUTTON, Some(asker));
    queued_screenshot(&mut state, 740, 1);
    refresh_scene(&mut state);
    assert!(portal_question_settle_wait(&state).is_some());
}

const ASKER: DesktopApplicationInstance = DesktopApplicationInstance::Launch { serial: 10 };
const DIALOG: DesktopApplicationInstance = DesktopApplicationInstance::Launch { serial: 80 };
const DIALOG_WINDOW: u64 = 950;

/// Notepad asking which file to open, its question claimed by File
/// Explorer's launch, whose window has not arrived yet.
struct FileDialog {
    state: DesktopState,
    asker: u64,
    _catalog: HeldCatalog,
    _folder: tempfile::TempDir,
}

fn file_dialog() -> FileDialog {
    let catalog = asking_app_catalog();
    let folder = tempfile::tempdir().unwrap();
    let mut state = desk_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    let asker = state.windows[0].id;
    state.windows[0].application_id = Some("notepad".into());
    state.windows[0].application_instance = Some(ASKER);
    state.focused_window = Some(asker);
    let _ = application_question(
        &mut state,
        861,
        "notepad",
        10,
        &open_question(folder.path().as_os_str().as_bytes()),
    );
    update_generation_state(&mut state, |generation| {
        let chooser = generation.portal_file_chooser.as_mut().unwrap();
        chooser.window = Some(DIALOG);
        chooser.claim_wait_micros = 0;
    });
    FileDialog {
        state,
        asker,
        _catalog: catalog,
        _folder: folder,
    }
}

fn dialog_window_arrives(state: &mut DesktopState, mapped: bool) {
    let mut window = test_window(DIALOG_WINDOW, rect(100, 100, 300, 200))
        .with_app(FILE_EXPLORER_APPLICATION_ID)
        .with_instance(DIALOG);
    window.mapped = mapped;
    state.windows.push(window);
    state.focused_window = Some(DIALOG_WINDOW);
    refresh_scene(state);
}

fn map_dialog_window(state: &mut DesktopState) {
    let window = state
        .windows
        .iter_mut()
        .find(|window| window.id == DIALOG_WINDOW)
        .unwrap();
    window.mapped = true;
    refresh_scene(state);
}

fn dialog_shaded(state: &DesktopState) -> bool {
    state
        .scene
        .iter()
        .any(|element| element.rgba == settling_veil_rgba())
}

fn dialog_pointer(state: &DesktopState) -> WindowPointerInput {
    state
        .windows
        .iter()
        .find(|window| window.id == DIALOG_WINDOW)
        .unwrap()
        .presentation
        .pointer_input
}

fn physical_key(code: u32) -> KeyPress {
    key_press(code).with_physical_modifiers(MOD_NONE)
}

fn letter_swallowed(state: &DesktopState) -> bool {
    let swallowed = question_shield_key(state, &physical_key(30));
    let _ = question_shield_key(state, &physical_key(30).released());
    swallowed
}

/// A file question swallows keys only while its windows hold the keyboard,
/// every key while its focused window is not yet on screen, and settles
/// whenever its window appears or gets the keyboard back.
#[test]
fn a_file_dialog_settles_whenever_it_appears_or_gets_the_keyboard() {
    let _input = QuestionInputTestScope::new();
    let FileDialog {
        mut state, asker, ..
    } = file_dialog();
    dialog_window_arrives(&mut state, false);
    assert!(
        letter_swallowed(&state),
        "a key to the focused dialog not yet on screen is dropped"
    );
    fix_keyboard_clock(fixed_keyboard_clock() + Duration::from_secs(2));
    assert!(letter_swallowed(&state), "however long it takes to appear");
    map_dialog_window(&mut state);
    assert!(portal_question_settle_wait(&state).is_some());
    assert!(dialog_shaded(&state));
    assert_eq!(dialog_pointer(&state), WindowPointerInput::Desktop);
    assert!(
        state.wake_after_micros.is_some(),
        "the settle asks for its end"
    );
    assert!(letter_swallowed(&state));
    settle_portal_question_for_test(&state);
    refresh_scene(&mut state);
    assert!(!dialog_shaded(&state));
    assert_eq!(dialog_pointer(&state), WindowPointerInput::Application);
    assert!(!letter_swallowed(&state));

    state.focused_window = Some(asker);
    refresh_scene(&mut state);
    assert!(!letter_swallowed(&state));
    state.focused_window = Some(DIALOG_WINDOW);
    refresh_scene(&mut state);
    assert!(letter_swallowed(&state));
    settle_portal_question_for_test(&state);

    // A covering card handing the keyboard back without moving focus too.
    state
        .desktop_tools
        .requests
        .push(seeddesk_core::desktop_protocol::DesktopToolRequest {
            id: 6,
            tool: seeddesk_core::desktop_protocol::DesktopTool::WindowList,
            owner: seeddesk_core::desktop_protocol::DesktopToolOwner {
                application_id: "fixture".into(),
                instance: DesktopApplicationInstance::Launch { serial: 9 },
                launch_context: 0,
            },
        });
    refresh_scene(&mut state);
    assert!(
        !letter_swallowed(&state),
        "the card in front takes the keys, the dialog drops none"
    );
    state.desktop_tools.requests.clear();
    refresh_scene(&mut state);
    assert!(
        letter_swallowed(&state),
        "the card handed the keyboard back"
    );
    settle_portal_question_for_test(&state);

    state.focused_window = Some(asker);
    refresh_scene(&mut state);
    assert_eq!(queued_screenshot(&mut state, 870, 3), DesktopAction::None);
    assert_eq!(state.focused_window, Some(DIALOG_WINDOW));
    assert!(letter_swallowed(&state));
}

/// While the dialog settles, a press over its window changes no focus and
/// its release is swallowed; after the settle the person's own click into it
/// gives it the keyboard without settling again.
#[test]
fn a_settling_file_dialog_holds_its_pointer_and_the_persons_click_does_not_rearm_it() {
    let _input = QuestionInputTestScope::new();
    let FileDialog {
        mut state, asker, ..
    } = file_dialog();
    dialog_window_arrives(&mut state, true);
    state.focused_window = Some(asker);
    refresh_scene(&mut state);
    assert!(portal_question_settle_wait(&state).is_some());
    let inside = pt(150.0, 150.0);
    let (state_after, action) = pointer_event(
        state,
        pointer_button_on(
            PRIMARY_POINTER_BUTTON,
            inside,
            DesktopPointerButtonState::Pressed,
            Some(DIALOG_WINDOW),
        ),
    );
    state = state_after;
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        state.focused_window,
        Some(asker),
        "the press moved no focus"
    );
    let (state_after, action) = pointer_event(
        state,
        pointer_button_on(
            PRIMARY_POINTER_BUTTON,
            inside,
            DesktopPointerButtonState::Released,
            Some(DIALOG_WINDOW),
        ),
    );
    state = state_after;
    assert_eq!(action, DesktopAction::None);
    assert!(generation_state(&state).portal_pointer_buttons.is_empty());

    settle_portal_question_for_test(&state);
    let (state_after, _) = pointer_event(
        state,
        pointer_button_on(
            PRIMARY_POINTER_BUTTON,
            inside,
            DesktopPointerButtonState::Pressed,
            Some(DIALOG_WINDOW),
        ),
    );
    state = state_after;
    assert_eq!(state.focused_window, Some(DIALOG_WINDOW));
    assert!(
        portal_question_settle_wait(&state).is_none(),
        "the person's own click into the dialog does not settle it again"
    );
    assert!(!letter_swallowed(&state));
}

/// The composition that ends the settle releases the hold, drops the shade
/// and asks for no further wake, all from one reading.
#[test]
fn a_file_dialog_s_hold_shade_and_wake_end_together() {
    let _input = QuestionInputTestScope::new();
    let FileDialog { mut state, .. } = file_dialog();
    let arrived = fixed_keyboard_clock();
    dialog_window_arrives(&mut state, true);
    fix_keyboard_clock(arrived + BAR_SETTLE - Duration::from_millis(1));
    state.wake_after_micros = None;
    refresh_scene(&mut state);
    assert!(dialog_shaded(&state));
    assert_eq!(dialog_pointer(&state), WindowPointerInput::Desktop);
    assert!(state.wake_after_micros.is_some());
    fix_keyboard_clock(arrived + BAR_SETTLE);
    refresh_scene(&mut state);
    assert!(!dialog_shaded(&state));
    assert_eq!(dialog_pointer(&state), WindowPointerInput::Application);
}

type PressBefore = Box<dyn FnOnce(&mut DesktopState, u64)>;

fn dialog_after(press: impl FnOnce(&mut DesktopState, u64), wait: Duration) -> DesktopState {
    let FileDialog {
        mut state, asker, ..
    } = file_dialog();
    press(&mut state, asker);
    fix_keyboard_clock(fixed_keyboard_clock() + wait);
    dialog_window_arrives(&mut state, true);
    state
}

fn ctrl_s(state: &mut DesktopState, _: u64) {
    let key = key_press(31)
        .mods(MOD_CTRL)
        .with_physical_modifiers(MOD_CTRL);
    let _ = question_shield_key(state, &key);
    let _ = question_shield_key(state, &key.released());
}

/// A file dialog the person's own click or shortcut in the asking program
/// opened takes input at once; one the program opened by itself, or after
/// other presses, waits half a second, shaded.
#[test]
fn a_file_dialog_the_person_opened_takes_input_at_once() {
    let soon = Duration::from_millis(200);
    let exempt: [(&str, PressBefore); 3] = [
        ("Ctrl+S", Box::new(ctrl_s)),
        (
            "a click on the asker",
            Box::new(|state: &mut DesktopState, asker| {
                note_physical_pointer_press(state, PRIMARY_POINTER_BUTTON, Some(asker));
            }),
        ),
        (
            "F12",
            Box::new(|state: &mut DesktopState, _| {
                let _ = question_shield_key(state, &physical_key(88));
                let _ = question_shield_key(state, &physical_key(88).released());
            }),
        ),
    ];
    for (name, press) in exempt {
        let _input = QuestionInputTestScope::new();
        let state = dialog_after(press, soon);
        assert!(portal_question_settle_wait(&state).is_none(), "{name}");
        assert!(!dialog_shaded(&state), "{name}");
        assert!(!letter_swallowed(&state), "{name}");
        let mut state = state;
        let (state_after, _) = pointer_event(
            state.clone(),
            pointer_button_on(
                PRIMARY_POINTER_BUTTON,
                pt(150.0, 150.0),
                DesktopPointerButtonState::Pressed,
                Some(DIALOG_WINDOW),
            ),
        );
        state = state_after;
        assert!(
            generation_state(&state).portal_pointer_buttons.is_empty(),
            "{name}: a click reaches the dialog"
        );
    }

    let settles: [(&str, PressBefore, Duration); 8] = [
        (
            "a letter",
            Box::new(|state: &mut DesktopState, _| {
                let _ = letter_swallowed(state);
            }),
            soon,
        ),
        (
            "Enter",
            Box::new(|state: &mut DesktopState, _| {
                let _ = question_shield_key(state, &physical_key(RETURN_EVDEV_CODE));
            }),
            soon,
        ),
        (
            "AltGr+Q",
            Box::new(|state: &mut DesktopState, _| {
                let key = physical_key(16).with_other_modifiers();
                let _ = question_shield_key(state, &key);
            }),
            soon,
        ),
        (
            "Ctrl+S, then a letter",
            Box::new(|state: &mut DesktopState, asker| {
                ctrl_s(state, asker);
                let _ = letter_swallowed(state);
            }),
            soon,
        ),
        (
            "Ctrl+S 3.1 s before",
            Box::new(ctrl_s),
            Duration::from_millis(3_100),
        ),
        (
            "Ctrl+S to another launch of the same program",
            Box::new(|state: &mut DesktopState, asker| {
                let mut other = state.windows[0].clone();
                other.id = 951;
                other.application_instance =
                    Some(DesktopApplicationInstance::Launch { serial: 11 });
                state.windows.push(other);
                state.focused_window = Some(951);
                ctrl_s(state, asker);
                state.focused_window = Some(asker);
            }),
            soon,
        ),
        (
            "a remote or agent Ctrl+S",
            Box::new(|state: &mut DesktopState, _| {
                let remote = key_press(31).mods(MOD_CTRL).remote();
                let _ = question_shield_key(state, &remote);
                let agent = key_press(31).mods(MOD_CTRL);
                let _ = question_shield_key(state, &agent);
            }),
            soon,
        ),
        (
            "no press at all",
            Box::new(|_: &mut DesktopState, _| {}),
            soon,
        ),
    ];
    for (name, press, wait) in settles {
        let _input = QuestionInputTestScope::new();
        let state = dialog_after(press, wait);
        assert!(portal_question_settle_wait(&state).is_some(), "{name}");
        assert!(dialog_shaded(&state), "{name}");
        assert!(letter_swallowed(&state), "{name}");
    }

    // An exempt dialog that a card covers settles when the keyboard returns.
    let _input = QuestionInputTestScope::new();
    let mut state = dialog_after(Box::new(ctrl_s), soon);
    assert!(portal_question_settle_wait(&state).is_none());
    state
        .desktop_tools
        .requests
        .push(seeddesk_core::desktop_protocol::DesktopToolRequest {
            id: 7,
            tool: seeddesk_core::desktop_protocol::DesktopTool::WindowList,
            owner: seeddesk_core::desktop_protocol::DesktopToolOwner {
                application_id: "fixture".into(),
                instance: DesktopApplicationInstance::Launch { serial: 9 },
                launch_context: 0,
            },
        });
    refresh_scene(&mut state);
    state.desktop_tools.requests.clear();
    refresh_scene(&mut state);
    assert!(portal_question_settle_wait(&state).is_some());
    assert!(letter_swallowed(&state));
}

const ASKER_CLIENT: u64 = 41;

fn client_contact(
    state: &mut DesktopState,
    window: u64,
    client_connection: u64,
    source: seeddesk_core::desktop_protocol::DirectInputSource,
    micros: u64,
) {
    use seeddesk_core::desktop_protocol::InputRoutingEvent;
    let (after, _) = pointer_event(
        state.clone(),
        DesktopEvent::InputRouting {
            input: InputRoutingEvent::ClientContact {
                window,
                client_connection,
                source,
                time: InputTime { epoch: 1, micros },
            },
        },
    );
    *state = after;
}

const FINGER: seeddesk_core::desktop_protocol::DirectInputSource =
    seeddesk_core::desktop_protocol::DirectInputSource::Touch {
        device: 7,
        contact: 0,
    };
const PEN: seeddesk_core::desktop_protocol::DirectInputSource =
    seeddesk_core::desktop_protocol::DirectInputSource::Tablet { device: 8, tool: 1 };

/// A touch going down on the desktop itself, away from every window; a
/// device made it when the broker numbered its press.
fn desktop_touch(state: &mut DesktopState, press_sequence: Option<u64>) {
    use seeddesk_core::desktop_protocol::{
        InputRoutingEvent, ShellInputTarget, ShellTouchChange, ShellTouchEvent,
    };
    for change in [
        ShellTouchChange::Down {
            contact: 1,
            position: pt(1_000.0, 500.0),
        },
        ShellTouchChange::Up { contact: 1 },
    ] {
        let (after, _) = pointer_event(
            state.clone(),
            DesktopEvent::InputRouting {
                input: InputRoutingEvent::Touch {
                    input: ShellTouchEvent {
                        device: 9,
                        target: ShellInputTarget::Scene { epoch: 3 },
                        time: InputTime {
                            epoch: 1,
                            micros: 30,
                        },
                        change,
                        press_sequence: press_sequence
                            .filter(|_| matches!(change, ShellTouchChange::Down { .. })),
                    },
                },
            },
        );
        *state = after;
    }
}

fn other_program_window(state: &mut DesktopState) -> u64 {
    let mut other = test_window(952, rect(500, 0, 300, 300)).with_app("fixture-viewer");
    other.application_instance = Some(DesktopApplicationInstance::Launch { serial: 12 });
    other.client_connection = 42;
    state.windows.push(other);
    952
}

/// Touch or pen down on the asking window exempts the file dialog from settling like a click,
/// whereas contacts on another app's window, an unknown window, the desktop, or non-device contacts
/// still settle.
#[test]
fn a_touch_or_pen_on_the_asking_window_opens_a_file_dialog_at_once() {
    let soon = Duration::from_millis(200);
    let on_asker = |source| {
        move |state: &mut DesktopState, asker: u64| {
            state.windows[0].client_connection = ASKER_CLIENT;
            client_contact(state, asker, ASKER_CLIENT, source, 10);
        }
    };
    let exempt: [(&str, PressBefore); 3] = [
        ("a touch on the asker", Box::new(on_asker(FINGER))),
        ("a pen on the asker", Box::new(on_asker(PEN))),
        (
            "a touch on the asker, then a contact no device made",
            Box::new(move |state: &mut DesktopState, asker| {
                on_asker(FINGER)(state, asker);
                desktop_touch(state, None);
            }),
        ),
    ];
    for (name, press) in exempt {
        let _input = QuestionInputTestScope::new();
        // Contacts an earlier case reported are no part of this desktop's.
        reset_direct_input();
        let state = dialog_after(press, soon);
        assert!(portal_question_settle_wait(&state).is_none(), "{name}");
        assert!(!dialog_shaded(&state), "{name}");
        assert!(!letter_swallowed(&state), "{name}");
    }

    let settles: [(&str, PressBefore); 5] = [
        (
            "a touch on another program",
            Box::new(|state: &mut DesktopState, _| {
                let other = other_program_window(state);
                client_contact(state, other, 42, FINGER, 10);
            }),
        ),
        (
            "a pen on the asker's window under another connection",
            Box::new(|state: &mut DesktopState, asker| {
                state.windows[0].client_connection = ASKER_CLIENT;
                client_contact(state, asker, 42, PEN, 10);
            }),
        ),
        (
            "a touch on the asker, then one on the desktop",
            Box::new(move |state: &mut DesktopState, asker| {
                on_asker(FINGER)(state, asker);
                desktop_touch(state, Some(5));
            }),
        ),
        (
            "a touch on the asker 3.1 s before",
            Box::new(move |state: &mut DesktopState, asker| {
                on_asker(FINGER)(state, asker);
                fix_keyboard_clock(fixed_keyboard_clock() + Duration::from_millis(2_900));
            }),
        ),
        (
            "only a contact no device made",
            Box::new(|state: &mut DesktopState, _| desktop_touch(state, None)),
        ),
    ];
    for (name, press) in settles {
        let _input = QuestionInputTestScope::new();
        reset_direct_input();
        let state = dialog_after(press, soon);
        assert!(portal_question_settle_wait(&state).is_some(), "{name}");
        assert!(dialog_shaded(&state), "{name}");
        assert!(letter_swallowed(&state), "{name}");
    }
}

fn drawn_in(state: &DesktopState, rectangle: Rect, rgba: [u8; 4]) -> bool {
    state
        .scene
        .iter()
        .any(|element| element.rgba == rgba && element.rectangle.fits(rectangle))
}

/// While a share picker settles, its source cards are drawn as unavailable
/// ones are and its grant is not lit, even with a source chosen; once it
/// settles, both are drawn ready.
#[test]
fn a_settling_share_picker_draws_its_cards_inactive_and_its_grant_unlit() {
    let _input = QuestionInputTestScope::new();
    let mut state = desk_state();
    queued_screenshot(&mut state, 750, 1);
    refresh_scene(&mut state);
    let picker = generation_state(&state).portal_picker.clone().unwrap();
    let chosen = portal_picker_layout(&state, &picker).unwrap().cards[0]
        .choice
        .clone();
    update_generation_state(&mut state, |generation| {
        generation.portal_picker.as_mut().unwrap().selected = Some(chosen);
    });
    refresh_scene(&mut state);
    assert!(portal_question_settle_wait(&state).is_some());
    let picker = generation_state(&state).portal_picker.clone().unwrap();
    let layout = portal_picker_layout(&state, &picker).unwrap();
    assert!(!portal_picker_confirm_armed(&state, &picker));
    for card in &layout.cards {
        assert!(
            drawn_in(&state, card.rectangle, menu_disabled_text_rgba()),
            "{}: drawn inactive",
            card.label
        );
        assert!(
            !drawn_in(&state, card.rectangle, text_rgba()),
            "{}: nothing of it drawn ready",
            card.label
        );
    }
    assert!(drawn_in(&state, layout.confirm, menu_disabled_text_rgba()));
    assert!(
        !drawn_in(&state, layout.confirm, text_rgba()),
        "the grant is not lit"
    );

    settle_portal_question_for_test(&state);
    refresh_scene(&mut state);
    assert!(portal_picker_confirm_armed(&state, &picker));
    for card in layout.cards.iter().filter(|card| card.available) {
        assert!(
            drawn_in(&state, card.rectangle, text_rgba()),
            "{}: drawn ready",
            card.label
        );
    }
    assert!(
        drawn_in(&state, layout.confirm, text_rgba()),
        "the grant is lit"
    );
}

fn wallpaper_buttons_reported(state: &mut DesktopState) -> [bool; 2] {
    let layout = wallpaper_layout(state);
    [layout.approve, layout.cancel].map(|button| {
        state.pointer = centre_of(button);
        let nodes = portal_wallpaper::card_widget_nodes(state, state.outputs[0]).unwrap();
        let node = nodes
            .iter()
            .find(|node| node.role == "button")
            .expect("the button under the pointer is reported");
        node.interactive
    })
}

fn wallpaper_buttons_veiled(state: &DesktopState) -> [bool; 2] {
    let layout = wallpaper_layout(state);
    [layout.approve, layout.cancel].map(|button| drawn_in(state, button, settling_veil_rgba()))
}

#[test]
fn a_settling_wallpaper_card_is_drawn_and_reported_inactive_until_it_settles() {
    let _clock = StableTargetClock::new();
    let _workers = portal_wallpaper::CardTestWorkers::new();
    let _input = QuestionInputTestScope::new();
    let mut state = wallpaper_card_state(630);
    let arrived = fixed_keyboard_clock();
    for (since, settling) in [
        (Duration::ZERO, true),
        (BAR_SETTLE - Duration::from_millis(1), true),
        (BAR_SETTLE, false),
        (BAR_SETTLE * 4, false),
    ] {
        fix_keyboard_clock(arrived + since);
        refresh_scene(&mut state);
        assert_eq!(
            portal_question_settle_wait(&state).is_some(),
            settling,
            "{since:?}"
        );
        assert_eq!(
            wallpaper_buttons_veiled(&state),
            [settling; 2],
            "{since:?}: drawn"
        );
        assert_eq!(
            wallpaper_buttons_reported(&mut state),
            [!settling; 2],
            "{since:?}: reported"
        );
    }
}

/// A wallpaper card under an administrator's password prompt is not on
/// screen; once the prompt goes it settles again, its buttons inactive.
#[test]
fn a_wallpaper_card_settles_again_when_a_password_prompt_over_it_goes() {
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();
    let _catalog = hold_catalog(vec![catalog_app(SEEDTERM_APPLICATION_ID, 940, 620)]);
    let _workers = portal_wallpaper::CardTestWorkers::new();
    let _input = QuestionInputTestScope::new();
    let mut state = wallpaper_card_state(640);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    refresh_scene(&mut state);
    assert!(portal_question_settle_wait(&state).is_none());
    assert_eq!(
        open_polkit_prompt(&mut state, 641, 141),
        DesktopAction::None
    );
    refresh_scene(&mut state);
    assert!(generation_state(&state).authentication.is_some());
    assert!(
        portal_question_settle_wait(&state).is_none(),
        "the card under the prompt is not shown"
    );
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE * 4);
    update_generation_state(&mut state, |generation| generation.authentication = None);
    refresh_scene(&mut state);
    assert!(
        portal_question_settle_wait(&state).is_some(),
        "the card settles again when the prompt goes"
    );
    assert_eq!(wallpaper_buttons_veiled(&state), [true; 2]);
    assert_eq!(wallpaper_buttons_reported(&mut state), [false; 2]);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    refresh_scene(&mut state);
    assert!(portal_question_settle_wait(&state).is_none());
    assert_eq!(wallpaper_buttons_veiled(&state), [false; 2]);
    assert_eq!(wallpaper_buttons_reported(&mut state), [true; 2]);
}

/// A print dialog whose window is minimised is not shown; when the window is
/// brought back the dialog settles again, its controls reported inactive.
#[test]
fn a_print_dialog_settles_again_when_its_hidden_window_returns() {
    let _input = QuestionInputTestScope::new();
    let mut state = desk_state();
    let mut request = printing_request();
    request.parent_window = "wayland:print-parent".into();
    state.windows[0].application_id = Some("trusted-browser".into());
    state.windows[0].application_instance = Some(DesktopApplicationInstance::Launch { serial: 44 });
    state.windows[0].external_parent_handles = vec![request.parent_window.clone()];
    let parent = state.windows[0].id;
    assert_eq!(printing_begin(&mut state, request), DesktopAction::None);
    advance_print_dialog(&mut state, 500_000);
    refresh_scene(&mut state);
    settle_portal_question_for_test(&state);
    let print = generation_state(&state).portal_print.clone().unwrap();
    let (_, panel) = print_panel(&state, &print).unwrap();
    let (_, sides) = PrintLayout::new(panel, print.scroll)
        .visible_controls()
        .into_iter()
        .find(|(control, _)| *control == 2)
        .expect("the choice of sides is shown");
    state.pointer = centre_of(sides);
    let sides_ready = |state: &DesktopState| {
        let nodes = print_widget_nodes(state).unwrap();
        assert_eq!(
            nodes.len(),
            2,
            "the dialog and the control under the pointer"
        );
        nodes[1].interactive
    };
    assert!(sides_ready(&state));
    take_window_off_the_screen(&mut state, parent);
    refresh_scene(&mut state);
    let print = generation_state(&state).portal_print.clone().unwrap();
    assert!(print_is_isolated(&state, &print));
    assert!(portal_question_settle_wait(&state).is_none());
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE * 4);
    restore_window(&mut state, parent);
    refresh_scene(&mut state);
    assert!(
        portal_question_settle_wait(&state).is_some(),
        "the dialog settles again when its window returns"
    );
    assert!(
        !sides_ready(&state),
        "its controls stand inactive meanwhile"
    );
    settle_portal_question_for_test(&state);
    assert!(sides_ready(&state));
}
