use super::*;

fn start_receipts(state: &mut DesktopState, request: u64, folder: &[u8], key: &str) -> String {
    let mut question = open_question(folder);
    question["selection_receipts"] = true.into();
    question["key"] = key.into();
    let started = application_question(state, request, "notepad", 80, &question);
    let (ticket, ..) = chooser_launch(&started);
    let claimed = claim_question(
        state,
        request + 1,
        DesktopApplicationInstance::Launch { serial: 81 },
        &ticket,
    );
    assert_eq!(
        chooser_answer(&claimed)["question"]["selection_receipts"],
        true
    );
    ticket
}

fn choose_receipts(
    state: &mut DesktopState,
    request: u64,
    ticket: &str,
    path: &[u8],
    receipts: serde_json::Value,
) -> DesktopAction {
    question_window_call(
        state,
        request,
        DesktopApplicationInstance::Launch { serial: 81 },
        ticket,
        serde_json::json!({"operation":"choose","paths":[path],"choices":[],"filter":0,"replacing":[],"receipts":receipts}),
    )
}

fn ack(
    state: &mut DesktopState,
    request: u64,
    serial: u64,
    key: &str,
    selection: u64,
) -> DesktopAction {
    application_question(
        state,
        request,
        "notepad",
        serial,
        &serde_json::json!({"service":"file_question","version":1,"operation":"acquired","key":key,"selection":selection}),
    )
}

fn receipt(path: &[u8]) -> serde_json::Value {
    // Filesystem facts are supplied by the chooser worker; the desktop checks
    // associations and routing without doing filesystem I/O on its UI loop.
    serde_json::json!({"path":path,"device":71,"inode":91,"kind":"file"})
}

fn confirm(
    state: &mut DesktopState,
    request: u64,
    serial: u64,
    ticket: &str,
    selection: u64,
    acquisition: u64,
) -> DesktopAction {
    question_window_call(
        state,
        request,
        DesktopApplicationInstance::Launch { serial },
        ticket,
        serde_json::json!({"operation":"confirm_acquired","selection":selection,"acquisition":acquisition}),
    )
}

fn assert_challenge(action: &DesktopAction, selection: u64, acquisition: u64) {
    let DesktopAction::SendDesktopServiceEvent { request, body } = action else {
        panic!("acquisition must await a producer confirmation, got {action:?}");
    };
    assert_eq!(*request, selection);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(body).unwrap(),
        serde_json::json!({"result":"confirm_acquired","version":1,"selection":selection,"acquisition":acquisition})
    );
}

fn assert_no_acquired_success(action: &DesktopAction) {
    for action in flattened(action.clone()) {
        if let DesktopAction::AnswerDesktopServiceRequest { body, .. } = action {
            assert_ne!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap()["result"],
                "acquired"
            );
        }
    }
}

#[test]
fn selected_receipt_ack_is_deferred_exact_and_one_shot() {
    let _catalog = asking_app_catalog();
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().as_os_str().as_bytes();
    let path = directory
        .path()
        .join("chosen.txt")
        .as_os_str()
        .as_bytes()
        .to_vec();
    let mut state = desk_state();
    let ticket = start_receipts(&mut state, 5000, folder, "q-first");
    let pending = choose_receipts(
        &mut state,
        5010,
        &ticket,
        &path,
        serde_json::json!([receipt(&path)]),
    );
    let DesktopAction::SendDesktopServiceEvent {
        request: 5000,
        body,
    } = pending
    else {
        panic!("selection must remain pending without ACK");
    };
    assert!(matches!(
        serde_json::from_slice::<FileQuestionServiceReply>(&body).unwrap(),
        FileQuestionServiceReply::Selected {
            selection: 5010,
            ..
        }
    ));
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .unwrap()
            .acquiring,
        Some(5010)
    );
    validate_portal_state(&state, &owned_generation_state(&state), false).unwrap();

    for (serial, key, selection) in [
        (81, "q-first", 5010),
        (80, "other", 5010),
        (80, "q-first", 5009),
    ] {
        let refused = ack(&mut state, 5020, serial, key, selection);
        assert!(matches!(
            file_question_reply_within(&refused, 5020),
            FileQuestionServiceReply::Unavailable { .. }
        ));
        assert_eq!(
            generation_state(&state)
                .portal_file_chooser
                .as_ref()
                .unwrap()
                .acquiring,
            Some(5010)
        );
    }
    let challenge = ack(&mut state, 5021, 80, "q-first", 5010);
    assert_challenge(&challenge, 5010, 5021);
    validate_portal_state(&state, &owned_generation_state(&state), false).unwrap();
    for invalid in [0, 5000, 5010] {
        let mut restored = owned_generation_state(&state);
        restored.portal_file_chooser.as_mut().unwrap().confirming = Some(invalid);
        assert!(
            validate_portal_state(&state, &restored, false).is_err(),
            "restored confirmation must name a distinct consumer endpoint"
        );
    }
    let mut restored = owned_generation_state(&state);
    restored.portal_file_chooser.as_mut().unwrap().acquiring = None;
    assert!(
        validate_portal_state(&state, &restored, false).is_err(),
        "confirmation cannot outlive its exact producer selection"
    );
    for (serial, selection, acquisition) in [(80, 5010, 5021), (81, 5009, 5021), (81, 5010, 5020)] {
        let refused = confirm(&mut state, 5023, serial, &ticket, selection, acquisition);
        assert_eq!(chooser_answer(&refused)["result"], "unavailable");
        assert_no_acquired_success(&refused);
        assert_eq!(
            generation_state(&state)
                .portal_file_chooser
                .as_ref()
                .unwrap()
                .confirming,
            Some(5021)
        );
    }
    let duplicate = ack(&mut state, 5024, 80, "q-first", 5010);
    assert!(matches!(
        file_question_reply_within(&duplicate, 5024),
        FileQuestionServiceReply::Unavailable { .. }
    ));
    let completed = confirm(&mut state, 5025, 81, &ticket, 5010, 5021);
    assert_eq!(
        chooser_answer_for(&completed, Some(5010))["result"],
        "accepted"
    );
    assert!(matches!(
        file_question_reply_within(&completed, 5021),
        FileQuestionServiceReply::Acquired {
            selection: 5010,
            ..
        }
    ));
    assert!(generation_state(&state).portal_file_chooser.is_none());
    let old = ack(&mut state, 5022, 80, "q-first", 5010);
    assert!(matches!(
        file_question_reply_within(&old, 5022),
        FileQuestionServiceReply::Unavailable { .. }
    ));

    let ticket = start_receipts(&mut state, 5030, folder, "q-second");
    let _pending = choose_receipts(
        &mut state,
        5040,
        &ticket,
        &path,
        serde_json::json!([receipt(&path)]),
    );
    let old = ack(&mut state, 5041, 80, "q-first", 5010);
    assert!(matches!(
        file_question_reply_within(&old, 5041),
        FileQuestionServiceReply::Unavailable { .. }
    ));
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .unwrap()
            .acquiring,
        Some(5040),
        "an old ACK cannot release the next producer"
    );
    let challenge = ack(&mut state, 5042, 80, "q-second", 5040);
    assert_challenge(&challenge, 5040, 5042);
    for (selection, acquisition) in [(5010, 5021), (5040, 5021), (5010, 5042)] {
        let old = confirm(&mut state, 5043, 81, &ticket, selection, acquisition);
        assert_eq!(chooser_answer(&old)["result"], "unavailable");
        assert_no_acquired_success(&old);
        assert_eq!(
            generation_state(&state)
                .portal_file_chooser
                .as_ref()
                .unwrap()
                .confirming,
            Some(5042),
            "old confirmation cannot reset the new selection"
        );
    }
    let completed = confirm(&mut state, 5044, 81, &ticket, 5040, 5042);
    assert_eq!(
        chooser_answer_for(&completed, Some(5040))["result"],
        "accepted"
    );
}

#[test]
fn receipt_association_kind_and_opt_in_are_validated_before_any_consumer_event() {
    let _catalog = asking_app_catalog();
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().as_os_str().as_bytes();
    let path = directory
        .path()
        .join("chosen.txt")
        .as_os_str()
        .as_bytes()
        .to_vec();
    let mut state = desk_state();
    let ticket = start_receipts(&mut state, 5100, folder, "q-exact");
    let mut wrong_path = receipt(&path);
    wrong_path["path"] = serde_json::json!(b"/other");
    let mut wrong_kind = receipt(&path);
    wrong_kind["kind"] = "directory".into();
    let mut unknown = receipt(&path);
    unknown["authority"] = 1.into();
    for receipts in [
        serde_json::json!([]),
        serde_json::json!([wrong_path]),
        serde_json::json!([wrong_kind]),
        serde_json::json!([unknown]),
    ] {
        let refused = choose_receipts(&mut state, 5110, &ticket, &path, receipts);
        assert_eq!(chooser_answer(&refused)["result"], "unavailable");
        assert_eq!(
            generation_state(&state)
                .portal_file_chooser
                .as_ref()
                .unwrap()
                .acquiring,
            None
        );
    }
    let page = question_window_call(
        &mut state,
        5111,
        DesktopApplicationInstance::Launch { serial: 81 },
        &ticket,
        serde_json::json!({"operation":"begin","transfer":"no-receipts","choices":[],"filter":0}),
    );
    assert_eq!(
        chooser_answer(&page)["result"],
        "unavailable",
        "legacy paging cannot bypass receipt acquisition"
    );
    let item = question_window_call(
        &mut state,
        5112,
        DesktopApplicationInstance::Launch { serial: 81 },
        &ticket,
        serde_json::json!({"operation":"choose_item","place":0,"id":"a1"}),
    );
    assert_eq!(chooser_answer(&item)["result"], "unavailable");
    let _ = portal_service_request_closed(&mut state, 5100);

    let started = application_question(&mut state, 5120, "notepad", 80, &open_question(folder));
    let (ticket, ..) = chooser_launch(&started);
    let _ = claim_question(
        &mut state,
        5121,
        DesktopApplicationInstance::Launch { serial: 81 },
        &ticket,
    );
    let unsolicited = choose_receipts(
        &mut state,
        5122,
        &ticket,
        &path,
        serde_json::json!([receipt(&path)]),
    );
    assert_eq!(chooser_answer(&unsolicited)["result"], "unavailable");
    let legacy = answer_question(
        &mut state,
        5123,
        DesktopApplicationInstance::Launch { serial: 81 },
        &ticket,
        &[&path],
    );
    assert!(matches!(
        file_question_reply_within(&legacy, 5120),
        FileQuestionServiceReply::Chosen { .. }
    ));
}

#[test]
fn withdrawing_any_receipt_endpoint_cancels_acquisition_and_refuses_late_confirm() {
    let _catalog = asking_app_catalog();
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().as_os_str().as_bytes();
    let path = directory
        .path()
        .join("chosen.txt")
        .as_os_str()
        .as_bytes()
        .to_vec();
    for closed in [5200, 5210, 5215] {
        let mut state = desk_state();
        let ticket = start_receipts(&mut state, 5200, folder, "q-cancel");
        let _pending = choose_receipts(
            &mut state,
            5210,
            &ticket,
            &path,
            serde_json::json!([receipt(&path)]),
        );
        let challenge = ack(&mut state, 5215, 80, "q-cancel", 5210);
        assert_challenge(&challenge, 5210, 5215);
        let cancelled = portal_service_request_closed(&mut state, closed);
        assert!(generation_state(&state).portal_file_chooser.is_none());
        assert!(matches!(
            file_question_reply_within(&cancelled, 5200),
            FileQuestionServiceReply::Cancelled { .. }
        ));
        assert_eq!(
            chooser_answer_for(&cancelled, Some(5210))["result"],
            "unavailable"
        );
        assert!(matches!(
            file_question_reply_within(&cancelled, 5215),
            FileQuestionServiceReply::Unavailable { .. }
        ));
        assert_no_acquired_success(&cancelled);
        let late = ack(&mut state, 5220, 80, "q-cancel", 5210);
        assert!(matches!(
            file_question_reply_within(&late, 5220),
            FileQuestionServiceReply::Unavailable { .. }
        ));
    }
}

#[test]
fn early_producer_loss_before_maintenance_never_publishes_acquisition_success() {
    let _catalog = asking_app_catalog();
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().as_os_str().as_bytes();
    let path = directory
        .path()
        .join("chosen.txt")
        .as_os_str()
        .as_bytes()
        .to_vec();
    for process_died in [false, true] {
        let mut state = desk_state();
        let ticket = start_receipts(&mut state, 5300, folder, "q-lost-producer");
        let _pending = choose_receipts(
            &mut state,
            5310,
            &ticket,
            &path,
            serde_json::json!([receipt(&path)]),
        );
        // If the producer exits before maintenance delivers its closure event, a separate consumer
        // acquisition must not publish success from stale generation state; only the original
        // producer could confirm.
        let acquired = ack(&mut state, 5320, 80, "q-lost-producer", 5310);
        assert_challenge(&acquired, 5310, 5320);
        assert_no_acquired_success(&acquired);
        let closed = if process_died {
            let mut generation = owned_generation_state(&state);
            let closed = portal_file_chooser_window_exited(
                &mut generation,
                FILE_EXPLORER_APPLICATION_ID,
                DesktopApplicationInstance::Launch { serial: 81 },
            )
            .unwrap();
            write_generation_state(&mut state, generation);
            closed
        } else {
            portal_service_request_closed(&mut state, 5310)
        };
        assert_no_acquired_success(&closed);
        assert!(matches!(
            file_question_reply_within(&closed, 5320),
            FileQuestionServiceReply::Unavailable { .. }
        ));
        assert!(generation_state(&state).portal_file_chooser.is_none());
        let late = confirm(&mut state, 5330, 81, &ticket, 5310, 5320);
        assert_eq!(chooser_answer(&late)["result"], "unavailable");
        assert_no_acquired_success(&late);
    }
}
