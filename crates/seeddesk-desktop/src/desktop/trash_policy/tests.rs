use super::super::tests::desk_state;
use super::*;
use seeddesk_core::desktop_protocol::DesktopServiceProcess;

fn first_notice_body(state: &DesktopState) -> String {
    generation_state(state)
        .notifications
        .items
        .first()
        .unwrap()
        .notification
        .body
        .clone()
}

fn call_reply(state: &mut DesktopState, request: u64, operation: Operation, caller: bool) -> Reply {
    decode(call(state, request, operation, caller))
}

fn begin_lease(state: &mut DesktopState, request: u64, operation: u64) -> u64 {
    let Reply::Begun { lease } = call_reply(state, request, Operation::Begin { operation }, true)
    else {
        panic!("admission");
    };
    lease
}

fn round_trip_generation(generation: &GenerationState) -> GenerationState {
    serde_json::from_slice(&serde_json::to_vec(generation).unwrap()).unwrap()
}

#[test]
fn trash_notices_render_unknown_locations_in_english_and_german_without_path_fallback() {
    use seeddesk_locale::Language;
    for (language, moved, unavailable, repeated) in [
        (
            Language::English,
            "The file was moved",
            "Location unavailable",
            "will not repeat",
        ),
        (
            Language::German,
            "Die Datei wurde",
            "Speicherort nicht verfügbar",
            "nicht automatisch",
        ),
    ] {
        let mut state = desk_state();
        update_persistent_state(&mut state, |p| p.locale.language = language);
        refresh_locale(&state);
        report_trash_notice(
            &mut state,
            Notice {
                original: Vec::new(),
                trash: None,
                kind: NoticeKind::Durability,
            },
        );
        let body = first_notice_body(&state);
        assert!(body.contains(moved));
        assert_eq!(body.matches(unavailable).count(), 2);
        assert!(body.contains(repeated));
        assert!(!body.contains("The file is in Trash"));
        report_trash_notice(
            &mut state,
            Notice {
                original: b"/raw-\xff\nforged".to_vec(),
                trash: None,
                kind: NoticeKind::Recovery,
            },
        );
        let body = first_notice_body(&state);
        assert_eq!(body.matches(unavailable).count(), 1);
        assert!(body.contains("\\nforged"));
        assert!(!body.contains("\nforged"));
        assert!(body.contains(repeated));
    }
    forget_locale_cache();
}

#[test]
fn trash_configuration_uses_broker_home_and_civil_clock_before_any_storage_access() {
    let clock = WallClockTime {
        year: 2026,
        month: 10,
        day: 15,
        hour: 1,
        minute: 9,
        second: 30,
    };
    let raw_home = Path::new(OsStr::from_bytes(b"/home/fixture-\xff"));
    let configuration = trash_storage_configuration(Some(raw_home), Some(clock)).unwrap();
    assert_eq!(configuration.data_home, b"/home/fixture-\xff/.local/share");
    assert_eq!(configuration.deletion_date, "2026-10-15T01:09:30");
    assert_eq!(
        configuration
            .context()
            .unwrap()
            .data_home()
            .as_os_str()
            .as_bytes(),
        configuration.data_home
    );
    assert!(trash_storage_configuration(None, Some(clock)).is_err());
    assert!(trash_storage_configuration(Some(Path::new("relative")), Some(clock)).is_err());
    assert!(trash_storage_configuration(Some(raw_home), None).is_err());
    assert!(trash_storage_configuration(
        Some(raw_home),
        Some(WallClockTime { month: 13, ..clock })
    )
    .is_err());
    let mut state = desk_state();
    assert_eq!(
        call_reply(&mut state, 1, Operation::Configuration, false),
        Reply::Refused {
            reason: Refusal::InvalidArgument
        }
    );
    assert!(
        !generation_state(&state).portal_trash.active(),
        "configuration supplies no worker authority"
    );
}

struct ManualProbe(Option<Vec<trash::reaper::Helper>>);

impl HelperProbe for ManualProbe {
    fn poll(&mut self) -> Option<Vec<trash::reaper::Helper>> {
        self.0.take()
    }
}

#[test]
fn helper_inspection_is_bounded_and_unknown_answers_keep_generation_admission() {
    let mut state = desk_state();
    let _ = call(&mut state, 1, Operation::Begin { operation: 1 }, true);
    portal_service_request_closed(&mut state, 1);
    let helper = trash::reaper::Helper {
        pid: 42,
        start_ticks: 100,
    };
    let mut observer = HelperObserver::default();
    let mut starts = 0;
    let mut start = |helpers: Vec<_>| {
        assert_eq!(helpers, vec![helper]);
        starts += 1;
        Ok(ManualProbe(None))
    };
    assert!(poll_helper_observer(&mut observer, vec![helper], 0, &mut start).is_none());
    assert!(
        poll_helper_observer(&mut observer, vec![helper], HELPER_POLL_MICROS, &mut start).is_none()
    );
    assert_eq!(
        starts, 1,
        "one outstanding batch even when its answer stalls"
    );
    observer.batch.as_mut().unwrap().0 = Some(vec![]);
    let unknown = poll_helper_observer(
        &mut observer,
        vec![helper],
        0,
        |_| -> io::Result<ManualProbe> { panic!("do not overlap completion and a new inspection") },
    )
    .unwrap();
    assert!(unknown.is_empty());
    assert_eq!(
        retire_ended_trash_helpers(&mut state, unknown),
        DesktopAction::None
    );
    assert!(generation_state(&state).portal_trash.active());
    state.wake_after_micros = None;
    schedule_trash_helper_wake(&mut state);
    assert_eq!(state.wake_after_micros, Some(HELPER_POLL_MICROS));
}

#[test]
fn matching_helper_death_releases_accounting_with_an_unconfirmed_move_notice() {
    let mut state = desk_state();
    let lease = begin_lease(&mut state, 1, 1);
    assert_eq!(
        call_reply(&mut state, 2, Operation::Commit { lease }, true),
        Reply::Accepted
    );
    portal_service_request_closed(&mut state, 1);
    let wrong = trash::reaper::Helper {
        pid: 42,
        start_ticks: 101,
    };
    assert_eq!(
        retire_ended_trash_helpers(&mut state, vec![wrong]),
        DesktopAction::None
    );
    assert!(generation_state(&state).portal_trash.active());
    let exact = trash::reaper::Helper {
        start_ticks: 100,
        ..wrong
    };
    assert_eq!(
        retire_ended_trash_helpers(&mut state, vec![exact]),
        DesktopAction::None
    );
    let generation = generation_state(&state);
    assert!(!generation.portal_trash.active());
    let explanation = ui_text("The application stopped before SeedDesk could confirm the move. Check the original folder and Trash before trying again; SeedDesk will not repeat the move automatically.");
    assert!(generation
        .notifications
        .items
        .iter()
        .any(|entry| { entry.notification.body.contains(explanation.as_str()) }));
    drop(generation);
    state.wake_after_micros = None;
    schedule_trash_helper_wake(&mut state);
    assert_eq!(state.wake_after_micros, None);
    assert_eq!(
        call_reply(&mut state, 3, Operation::Begin { operation: 2 }, true),
        Reply::Begun { lease: 2 }
    );
}

fn origin(caller: bool) -> DesktopServiceOrigin {
    DesktopServiceOrigin {
        installed_program: Default::default(),
        confined_application: None,
        service_context: Default::default(),
        bus_application_id: None,
        peer: DesktopServiceProcess {
            pid: 42,
            start_ticks: 100,
            program: "fixture-helper".into(),
        },
        delegated: caller.then(|| DesktopServiceProcess {
            pid: 43,
            start_ticks: 200,
            program: "fixture-caller".into(),
        }),
    }
}

fn call(
    state: &mut DesktopState,
    request: u64,
    operation: Operation,
    caller: bool,
) -> DesktopAction {
    handle_desktop_service_request(
        state,
        request,
        DesktopServiceRequestSource::Application,
        "fixture-program".into(),
        DesktopApplicationInstance::Launch { serial: 1 },
        origin(caller),
        trash::encode_call(&Call::new(operation)).unwrap(),
        false,
    )
}

fn decode(action: DesktopAction) -> Reply {
    let body = match action {
        DesktopAction::AnswerDesktopServiceRequest { body, .. }
        | DesktopAction::SendDesktopServiceEvent { body, .. } => body,
        _ => panic!("expected one policy reply"),
    };
    trash::decode_reply(&body).unwrap()
}

#[test]
fn trash_dispatch_requires_a_delegated_caller_and_retains_its_admission_watch() {
    let mut state = desk_state();
    assert_eq!(
        call_reply(&mut state, 1, Operation::Begin { operation: 1 }, false),
        Reply::Refused {
            reason: Refusal::InvalidArgument
        }
    );
    let action = call(&mut state, 2, Operation::Begin { operation: 1 }, true);
    assert!(matches!(
        action,
        DesktopAction::SendDesktopServiceEvent { request: 2, .. }
    ));
    assert!(matches!(decode(action), Reply::Begun { .. }));
    assert!(generation_state(&state).portal_trash.active());
    assert_eq!(
        call_reply(&mut state, 3, Operation::Begin { operation: 1 }, true),
        Reply::Refused {
            reason: Refusal::InvalidState
        }
    );
}

#[test]
fn closed_and_revoked_trash_work_cannot_commit_after_state_migration() {
    let mut state = desk_state();
    let lease = begin_lease(&mut state, 1, 1);
    portal_service_request_closed(&mut state, 1);
    let migrated = round_trip_generation(&owned_generation_state(&state));
    assert!(migrated.portal_trash.valid());
    assert!(migrated.portal_trash.active());
    write_generation_state(&mut state, migrated);
    assert_eq!(
        call_reply(&mut state, 2, Operation::Commit { lease }, true),
        Reply::Refused {
            reason: Refusal::InvalidState
        }
    );
    assert_eq!(
        call_reply(
            &mut state,
            3,
            Operation::FinishUnbegun { operation: 1 },
            false
        ),
        Reply::Finished
    );
    assert!(!generation_state(&state).portal_trash.active());
}

#[test]
fn committed_trash_work_keeps_authority_to_settle_after_application_exit_and_reload() {
    let mut state = desk_state();
    let lease = begin_lease(&mut state, 1, 1);
    assert_eq!(
        call_reply(&mut state, 2, Operation::Commit { lease }, true),
        Reply::Accepted
    );
    let mut generation = owned_generation_state(&state);
    remove_portal_application(
        &mut generation,
        "fixture-program",
        DesktopApplicationInstance::Launch { serial: 1 },
    );
    assert!(generation.portal_trash.active());
    write_generation_state(&mut state, round_trip_generation(&generation));
    assert_eq!(
        call_reply(&mut state, 3, Operation::Commit { lease }, true),
        Reply::Refused {
            reason: Refusal::InvalidState
        }
    );
    let action = call(
        &mut state,
        4,
        Operation::Finish {
            lease,
            completion: trash::Completion::Moved,
            notice: None,
        },
        false,
    );
    let DesktopAction::Batch { actions } = action else {
        panic!("finish also retires its watch");
    };
    assert_eq!(actions.len(), 2);
    assert!(!generation_state(&state).portal_trash.active());
}
