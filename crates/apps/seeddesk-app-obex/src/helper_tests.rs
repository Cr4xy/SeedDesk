//! Controlled messages and private filesystem custody fixtures; no native process, bus or radio.

use super::*;
use crate::test_harness::{dbus_strings, device_id, provider_id, req};

const SESSION_PATH: &str = "/org/bluez/obex/client/session7";
const TRANSFER_PATH: &str = "/org/bluez/obex/client/session7/transfer9";
const ALIAS: &str = "/run/user/1000/seeddesk-obex-fixture/picture.png";

#[test]
fn reactor_wait_policy_expires_active_turns_and_keeps_idle_custody_event_only() {
    let active = reactor_wait_bound(true);
    assert_eq!(wait::Bound::remaining(&active), Some(TURN));
    // Model the wait implementation asking again after its kernel wait,
    // without elapsed wall time or a worker schedule deciding this result.
    assert_eq!(wait::Bound::remaining(&active), None);
    assert_eq!(wait::Bound::remaining(&active), None);
    let next_turn = reactor_wait_bound(true);
    assert_eq!(wait::Bound::remaining(&next_turn), Some(TURN));

    let inactive = reactor_wait_bound(false);
    for _ in 0..3 {
        assert_eq!(
            wait::Bound::remaining(&inactive),
            wait::Bound::remaining(&wait::Forever),
        );
        assert_ne!(
            wait::Bound::remaining(&inactive),
            wait::Bound::remaining(&wait::Now),
        );
    }
}

#[test]
fn reactor_wait_policy_preserves_ready_descriptor_events_in_both_modes() {
    use std::os::unix::net::UnixStream;

    let (input, mut output) = UnixStream::pair().unwrap();
    output.write_all(b"ready").unwrap();
    let interests = [(input.as_fd(), Interest::Readable)];
    let active = reactor_wait_bound(true);
    assert_eq!(wait::first_ready(&interests, &active).unwrap(), Some(0));
    assert_eq!(wait::Bound::remaining(&active), None);

    let inactive = reactor_wait_bound(false);
    assert_eq!(wait::first_ready(&interests, &inactive).unwrap(), Some(0));
    assert_eq!(
        wait::Bound::remaining(&inactive),
        wait::Bound::remaining(&wait::Forever),
    );
}

fn admission(path: &[u8]) -> Admission {
    // Controlled metadata only, never a real chosen-file grant or an open.
    serde_json::from_value(serde_json::json!({
        "selection": { "path": path, "device":23, "inode":29, "kind":"file" },
        "descriptor":17, "display_name":"picture.png",
    }))
    .unwrap()
}

fn state() -> SendState {
    let device = device_id(provider_id(3, ":1.8"), "11:22:33:44:55:66");
    let request = req(5, 11);
    let gate = AdmissionGate {
        provider: provider_id(11, ":1.12"),
        source: SourceId {
            lease: 11,
            device: 23,
            inode: 29,
            display_name: "picture.png".into(),
            size: Some(37),
        },
    };
    SendState::new(
        request,
        gate.authorize(&gate.provider, &gate.source).unwrap(),
        device,
        ALIAS.into(),
        "AA:BB:CC:DD:EE:FF".into(),
    )
}

fn dispatch(state: &mut SendState, serial: u32) -> (Pending, Message) {
    while let Some(work) = state.work.pop_front() {
        if let Work::Call(pending, message) = work {
            state.pending.insert(serial, pending.clone());
            return (pending, message);
        }
    }
    panic!("expected one provider call");
}

fn reply(serial: u32, body: Vec<Value>) -> Message {
    let mut message = Message::reply_to(&Message::call("unused", "/", "unused", "unused", vec![]));
    message.reply_serial = Some(serial);
    message.sender = Some(":1.12".into());
    message.body = body;
    message
}

fn properties(status: &str, transferred: Option<u64>) -> Value {
    let mut values = vec![
        ("Session".into(), Value::ObjectPath(SESSION_PATH.into())),
        ("Name".into(), Value::Str("picture.png".into())),
        ("Filename".into(), Value::Str(ALIAS.into())),
        ("Size".into(), Value::U64(37)),
        ("Status".into(), Value::Str(status.into())),
    ];
    if let Some(bytes) = transferred {
        values.push(("Transferred".into(), Value::U64(bytes)));
    }
    Value::options(values)
}

fn session_properties() -> Value {
    Value::options([
        ("Destination".into(), Value::Str("11:22:33:44:55:66".into())),
        ("Source".into(), Value::Str("AA:BB:CC:DD:EE:FF".into())),
        (
            "Target".into(),
            Value::Str("00001105-0000-1000-8000-00805f9b34fb".into()),
        ),
    ])
}

fn signal(interface: &str, member: &str, path: &str, body: Vec<Value>) -> Message {
    let mut message = reply(0, body);
    message.kind = MESSAGE_TYPE_SIGNAL;
    message.reply_serial = None;
    message.interface = Some(interface.into());
    message.member = Some(member.into());
    message.path = Some(path.into());
    message
}

fn changed(values: Vec<(String, Value)>) -> Message {
    signal(
        PROPERTIES,
        "PropertiesChanged",
        TRANSFER_PATH,
        vec![
            Value::Str(TRANSFER.into()),
            Value::options(values),
            dbus_strings(&[]),
        ],
    )
}

fn status_changed(status: &str) -> Message {
    changed(vec![("Status".into(), Value::Str(status.into()))])
}

fn removed() -> Message {
    signal(
        "org.freedesktop.DBus.ObjectManager",
        "InterfacesRemoved",
        ROOT,
        vec![
            Value::ObjectPath(TRANSFER_PATH.into()),
            dbus_strings(&[TRANSFER]),
        ],
    )
}

fn name_changed(name: &str, old: &str, new: &str) -> Message {
    let mut message = signal(
        BUS,
        "NameOwnerChanged",
        BUS_PATH,
        vec![
            Value::Str(name.into()),
            Value::Str(old.into()),
            Value::Str(new.into()),
        ],
    );
    message.sender = Some(BUS.into());
    message
}

fn before_send() -> SendState {
    let mut state = state();
    assert_eq!(dispatch(&mut state, 1).0, Pending::Create);
    state.observe(reply(1, vec![Value::ObjectPath(SESSION_PATH.into())]));
    assert_eq!(dispatch(&mut state, 2).0, Pending::Session);
    state.observe(reply(2, vec![session_properties()]));
    let (pending, call) = dispatch(&mut state, 3);
    assert_eq!(pending, Pending::Send);
    assert_eq!(call.destination.as_deref(), Some(":1.12"));
    assert_eq!(call.body, vec![Value::Str(ALIAS.into())]);
    state
}

fn active() -> SendState {
    let mut state = before_send();
    state.observe(reply(
        3,
        vec![
            Value::ObjectPath(TRANSFER_PATH.into()),
            properties("active", Some(3)),
        ],
    ));
    assert!(matches!(dispatch(&mut state, 4).0, Pending::Inspect(_)));
    state.observe(reply(4, vec![properties("active", Some(3))]));
    state
}

#[test]
fn admission_alone_never_authorizes_start_and_begin_matches_the_exact_lease() {
    let prepared = state();
    let gate = AdmissionGate {
        provider: prepared.provider.clone(),
        source: prepared.source.clone(),
    };
    let mut replacement = gate.provider.clone();
    replacement.bus_epoch += 1;
    assert!(gate.authorize(&replacement, &gate.source).is_none());
    let mut replaced_source = gate.source.clone();
    replaced_source.inode += 1;
    assert!(gate.authorize(&gate.provider, &replaced_source).is_none());
    let mut other_lease = gate.source.clone();
    other_lease.lease += 1;
    assert!(gate.authorize(&gate.provider, &other_lease).is_none());
    // No SendState can be constructed from admission alone: it requires the
    // private authorization value produced by an exact matching Begin.
    let authorization = gate.authorize(&gate.provider, &gate.source).unwrap();
    let mut authorized = SendState::new(
        prepared.request,
        authorization,
        prepared.device,
        ALIAS.into(),
        "AA:BB:CC:DD:EE:FF".into(),
    );
    let (kind, call) = dispatch(&mut authorized, 1);
    assert_eq!(kind, Pending::Create);
    assert_eq!(call.member.as_deref(), Some("CreateSession"));
}

#[test]
fn metadata_is_typed_bounded_and_keeps_exact_command_identity() {
    let command = Command {
        version: VERSION,
        request: RequestId {
            owner: 5,
            serial: 11,
        },
        serial: 1,
        action: Action::RetryCleanup,
    };
    let bytes = encode_frame(&command).unwrap();
    assert_eq!(
        frame_length(bytes[..4].try_into().unwrap()).unwrap(),
        bytes.len() - 4
    );
    assert_eq!(
        serde_json::from_slice::<Command>(&bytes[4..]).unwrap(),
        command
    );
    assert!(frame_length(0_u32.to_be_bytes()).is_err());
    assert!(frame_length((MAX_FRAME as u32 + 1).to_be_bytes()).is_err());
    assert!(encode_frame(&"x".repeat(MAX_FRAME)).is_err());
    assert!(serde_json::from_str::<Command>(r#"{"version":1,"request":{"owner":5,"serial":11},"serial":1,"action":"RetryCleanup","extra":true}"#).is_err());
}

#[test]
fn source_admission_refuses_replacement_and_nonregular_sources() {
    let source = admission(b"/chosen/file");
    assert!(source::validate_identity(&source, 23, 29, true).is_ok());
    assert!(source::validate_identity(&source, 24, 29, true).is_err());
    assert!(source::validate_identity(&source, 23, 30, true).is_err());
    assert!(source::validate_identity(&source, 23, 29, false).is_err());
}

#[test]
fn source_inspection_uses_the_held_inode_and_emits_no_provider_or_transfer() {
    use seeddesk_app_services::file_question::{SelectedFiles, SelectionKind};
    use std::os::fd::AsRawFd;
    let scratch = seeddesk_app_services::test_support::Directory::new("obex-source-inspection");
    let original = scratch.join("private-choice.txt");
    scratch.write("private-choice.txt", b"private file contents");
    let selected =
        SelectedFiles::capture(std::slice::from_ref(&original), SelectionKind::File, 0).unwrap();
    let (receipt, file) = selected.into_opened().pop().unwrap();
    std::fs::rename(&original, scratch.join("moved.txt")).unwrap();
    scratch.write("private-choice.txt", b"replacement");
    std::fs::remove_file(scratch.join("moved.txt")).unwrap();
    let admission = Admission {
        selection: receipt,
        descriptor: file.as_raw_fd(),
        display_name: "file-access-check".into(),
    };
    let parent =
        source::ParentDescriptors::from_current_test_process(File::open(&scratch.path).unwrap())
            .unwrap();
    let mut events = Vec::new();
    inspect_source(
        &parent,
        RequestId {
            owner: 19,
            serial: 2,
        },
        admission.clone(),
        |detail| {
            events.push(Event {
                version: VERSION,
                request: RequestId {
                    owner: 19,
                    serial: 2,
                },
                serial: events.len() as u64 + 1,
                detail,
            });
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        events.iter().map(|e| e.serial).collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    assert!(events.iter().all(|e| e.request
        == RequestId {
            owner: 19,
            serial: 2
        }));
    assert!(
        matches!(&events[0].detail, Detail::Admitted { source, .. } if source_ack_matches(events[0].request, &admission, source))
    );
    assert!(matches!(&events[1].detail, Detail::SourceInspected { .. }));
    assert!(matches!(
        &events[2].detail,
        Detail::ProviderSettled(ProviderSettlement {
            provider: None,
            profile: ProfileFinalization::NotAcquired,
            ..
        })
    ));
    assert_eq!(events[3].detail, Detail::ActorFinished);
    let report = serde_json::to_string(&events[1]).unwrap();
    assert!(!report.contains("private-choice.txt"));
    assert!(!report.contains("private file contents"));
    assert_eq!(
        std::fs::read_dir(&scratch.path).unwrap().count(),
        1,
        "no private alias or staging tree is allocated"
    );
}

#[test]
fn source_acquisition_ack_never_releases_a_stale_or_replaced_selection() {
    let prepared = state();
    let admission = admission(b"/chosen/file");
    assert!(source_ack_matches(
        prepared.request,
        &admission,
        &prepared.source
    ));
    let mut stale = prepared.source.clone();
    stale.lease -= 1;
    assert!(!source_ack_matches(prepared.request, &admission, &stale));
    let mut replaced = prepared.source.clone();
    replaced.inode += 1;
    assert!(!source_ack_matches(prepared.request, &admission, &replaced));
    let mut wrong_name = prepared.source.clone();
    wrong_name.display_name = "other.png".into();
    assert!(!source_ack_matches(
        prepared.request,
        &admission,
        &wrong_name
    ));
    let mut missing_file = prepared.source.clone();
    missing_file.size = None;
    assert!(!source_ack_matches(
        prepared.request,
        &admission,
        &missing_file
    ));
    let next = RequestId {
        serial: prepared.request.serial + 1,
        ..prepared.request
    };
    assert!(!source_ack_matches(next, &admission, &prepared.source));
    // Refusal or Finished without Admitted never calls this matching receipt
    // path; the worker must retain its original until exact helper reap.
}

#[test]
fn source_metadata_recheck_detects_in_place_edit_growth_and_replacement() {
    let stamp = source::Stamp {
        device: 23,
        inode: 29,
        bytes: 37,
        modified: (2, 3),
        changed: (5, 7),
    };
    assert!(stamp.verify(stamp).is_ok());
    for changed in [
        source::Stamp { bytes: 38, ..stamp },
        source::Stamp { bytes: 36, ..stamp },
        source::Stamp {
            modified: (2, 4),
            ..stamp
        },
        source::Stamp {
            changed: (5, 8),
            ..stamp
        },
        source::Stamp { inode: 30, ..stamp },
        source::Stamp {
            device: 24,
            ..stamp
        },
    ] {
        assert!(stamp.verify(changed).is_err());
    }
}

#[test]
fn source_metadata_roundtrips_a_non_unicode_original_path_without_reopening_it() {
    let source = admission(b"/chosen/\xff/source");
    let encoded = serde_json::to_vec(&source).unwrap();
    assert_eq!(
        serde_json::from_slice::<Admission>(&encoded).unwrap(),
        source
    );
}

#[test]
fn wrong_sender_serial_or_message_kind_cannot_bind_a_session() {
    let mut state = state();
    dispatch(&mut state, 1);
    let mut wrong = reply(1, vec![Value::ObjectPath(SESSION_PATH.into())]);
    wrong.sender = Some(":1.99".into());
    state.observe(wrong);
    state.observe(reply(99, vec![Value::ObjectPath(SESSION_PATH.into())]));
    let mut wrong_kind = reply(1, vec![Value::ObjectPath(SESSION_PATH.into())]);
    wrong_kind.kind = MESSAGE_TYPE_SIGNAL;
    state.observe(wrong_kind);
    assert!(state.session.is_none());
    assert_eq!(state.pending.get(&1), Some(&Pending::Create));
    state.observe(reply(1, vec![Value::ObjectPath(SESSION_PATH.into())]));
    assert_eq!(state.session.as_deref(), Some(SESSION_PATH));
}

#[test]
fn stop_during_create_waits_for_that_reply_then_removes_without_sending() {
    let mut state = state();
    dispatch(&mut state, 1);
    state.stop(None);
    assert!(state.outcome.is_none());
    assert!(!state.settled);
    state.observe(reply(1, vec![Value::ObjectPath(SESSION_PATH.into())]));
    assert_eq!(
        state.outcome,
        Some(NativeResult::Cancelled { transferred: 0 })
    );
    let (pending, call) = dispatch(&mut state, 2);
    assert_eq!(pending, Pending::Remove);
    assert_eq!(call.body, vec![Value::ObjectPath(SESSION_PATH.into())]);
    assert!(!state.settled);
    state.observe(reply(2, vec![]));
    assert!(state.settled);
}

#[test]
fn wrong_adapter_or_device_session_never_receives_send_file() {
    let mut state = state();
    dispatch(&mut state, 1);
    state.observe(reply(1, vec![Value::ObjectPath(SESSION_PATH.into())]));
    dispatch(&mut state, 2);
    let wrong = Value::options([
        ("Destination".into(), Value::Str("11:22:33:44:55:66".into())),
        ("Source".into(), Value::Str("00:00:00:00:00:00".into())),
        (
            "Target".into(),
            Value::Str("00001105-0000-1000-8000-00805f9b34fb".into()),
        ),
    ]);
    state.observe(reply(2, vec![wrong]));
    assert!(matches!(state.outcome, Some(NativeResult::Failed { .. })));
    assert_eq!(dispatch(&mut state, 3).0, Pending::Remove);
}

#[test]
fn completion_before_send_reply_is_retained_and_not_reopened() {
    let mut state = before_send();
    state.observe(status_changed("complete"));
    state.observe(removed());
    assert_eq!(state.early.len(), 2);
    assert!(state.outcome.is_none());
    state.observe(reply(
        3,
        vec![
            Value::ObjectPath(TRANSFER_PATH.into()),
            properties("queued", None),
        ],
    ));
    assert_eq!(
        state.outcome,
        Some(NativeResult::Complete {
            advertised_size: 37,
            observed_transferred: 0
        })
    );
    assert_eq!(dispatch(&mut state, 4).0, Pending::Remove);
    assert!(!state.settled);
    state.observe(reply(4, vec![]));
    assert!(state.settled);
}

#[test]
fn foreign_or_unrelated_path_completion_never_finishes_this_transfer() {
    let mut state = active();
    let terminal = status_changed("complete");
    let mut foreign = terminal.clone();
    foreign.sender = Some(":1.99".into());
    state.observe(foreign);
    let mut wrong_path = terminal.clone();
    wrong_path.path = Some("/org/bluez/obex/client/session8/transfer9".into());
    state.observe(wrong_path);
    assert!(state.outcome.is_none());
    state.observe(terminal);
    assert_eq!(
        state.outcome,
        Some(NativeResult::Complete {
            advertised_size: 37,
            observed_transferred: 3
        })
    );
}

#[test]
fn cancel_ack_alone_never_finishes_or_releases_the_source() {
    let mut state = active();
    let transfer = state.transfer.clone().unwrap();
    state.stop(Some(&transfer));
    assert_eq!(dispatch(&mut state, 5).0, Pending::Cancel);
    state.observe(reply(5, vec![]));
    assert!(state.cancel_acknowledged);
    assert!(state.outcome.is_none());
    assert!(!state.settled);
    state.observe(removed());
    assert_eq!(
        state.outcome,
        Some(NativeResult::Cancelled { transferred: 3 })
    );
    assert_eq!(dispatch(&mut state, 6).0, Pending::Remove);
    state.observe(reply(6, vec![]));
    assert!(state.settled);
}

#[test]
fn stop_starting_survives_a_native_binding_which_has_not_reached_the_worker() {
    let mut state = active();
    state.stop(None);
    let (pending, call) = dispatch(&mut state, 5);
    assert_eq!(pending, Pending::Cancel);
    assert_eq!(call.path.as_deref(), Some(TRANSFER_PATH));
    assert_eq!(call.destination.as_deref(), Some(":1.12"));
    assert!(state.outcome.is_none());
    assert!(!state.settled);
}

#[test]
fn removal_before_cancel_ack_waits_for_exact_method_reply() {
    let mut state = active();
    state.stop(state.transfer.clone().as_ref());
    dispatch(&mut state, 5);
    state.observe(removed());
    assert!(state.outcome.is_none());
    state.observe(reply(7, vec![]));
    assert!(state.outcome.is_none());
    state.observe(reply(5, vec![]));
    assert!(matches!(
        state.outcome,
        Some(NativeResult::Cancelled { .. })
    ));
}

#[test]
fn completion_wins_a_racing_stop_but_still_waits_for_session_removal() {
    let mut state = active();
    state.stop(state.transfer.clone().as_ref());
    dispatch(&mut state, 5);
    state.observe(status_changed("complete"));
    assert!(matches!(state.outcome, Some(NativeResult::Complete { .. })));
    assert!(!state.settled);
    assert_eq!(dispatch(&mut state, 6).0, Pending::Remove);
    state.observe(reply(6, vec![]));
    assert!(state.settled);
    assert!(state.pending.is_empty());
}

#[test]
fn provider_replacement_never_retargets_the_old_session() {
    let mut state = active();
    state.observe(name_changed(SERVICE, ":1.12", ":1.99"));
    assert!(matches!(
        state.outcome,
        Some(NativeResult::Failed {
            reason: Failure::ProviderLost,
            ..
        })
    ));
    let (pending, call) = dispatch(&mut state, 5);
    assert_eq!(pending, Pending::Remove);
    assert_eq!(call.destination.as_deref(), Some(":1.12"));
    let mut replaced = reply(5, vec![]);
    replaced.sender = Some(":1.99".into());
    state.observe(replaced);
    assert!(!state.settled);
    state.observe(reply(5, vec![]));
    assert!(state.settled);
}

#[test]
fn provider_disconnection_needs_native_settlement_not_only_a_bus_name() {
    let mut state = state();
    dispatch(&mut state, 1);
    state.observe(name_changed(":1.12", ":1.12", ""));
    assert!(state.provider_disconnected);
    assert!(state.uncertain);
    assert!(!state.settled);
    state.process_ended();
    assert!(state.settled);
    assert!(state.pending.is_empty());
}

#[test]
fn remove_failure_keeps_ledger_until_exact_owned_provider_reap() {
    let mut state = active();
    state.observe(status_changed("complete"));
    dispatch(&mut state, 5);
    let mut failure = reply(5, vec![]);
    failure.kind = MESSAGE_TYPE_ERROR;
    failure.error_name = Some("org.bluez.obex.Error.Failed".into());
    state.observe(failure);
    assert!(!state.settled);
    assert!(state.session.is_some());
    assert!(state.cleanup_failed);
    assert!(state.uncertain);
    state.cleanup();
    assert!(!state.work.iter().any(|w| matches!(w, Work::Call(_, _))));
    state.cleanup_failed = false;
    state.cleanup();
    assert!(!state.work.iter().any(|w| matches!(w, Work::Call(_, _))));
    state.process_ended();
    assert!(state.settled);
    assert!(state.session.is_none());
}

#[test]
fn cancel_refusal_fails_and_removes_only_the_owned_session() {
    let mut state = active();
    state.stop(None);
    assert_eq!(dispatch(&mut state, 5).0, Pending::Cancel);
    let mut error = reply(5, vec![]);
    error.kind = MESSAGE_TYPE_ERROR;
    error.error_name = Some("org.bluez.obex.Error.Failed".into());
    let mut foreign = error.clone();
    foreign.sender = Some(":1.99".into());
    state.observe(foreign);
    assert!(state.outcome.is_none());
    assert!(state.pending.contains_key(&5));
    state.observe(error);
    assert!(matches!(state.outcome, Some(NativeResult::Failed { .. })));
    assert!(!state.settled);
    let (pending, call) = dispatch(&mut state, 6);
    assert_eq!(pending, Pending::Remove);
    assert_eq!(call.destination.as_deref(), Some(":1.12"));
    assert_eq!(call.body, vec![Value::ObjectPath(SESSION_PATH.into())]);
    state.observe(reply(6, vec![]));
    assert!(state.settled);
}

#[test]
fn stalled_stop_or_cleanup_requires_reap_without_a_payload_deadline() {
    let mut ordinary = active();
    assert!(ordinary.control_since.is_none());
    ordinary.control_timeout();
    assert!(ordinary.outcome.is_none());
    assert!(!ordinary.uncertain);

    for cancel_ack in [false, true] {
        let mut state = active();
        state.stop(None);
        dispatch(&mut state, 5);
        if cancel_ack {
            state.observe(reply(5, vec![]));
        }
        state.control_timeout();
        assert!(matches!(state.outcome, Some(NativeResult::Failed { .. })));
        assert!(state.uncertain);
        assert!(!state.settled);
        assert!(state.session.is_some());
        assert!(!state.work.iter().any(|w| matches!(w, Work::Call(_, _))));
        // A late positive signal cannot convert the expired Stop into success.
        state.observe(changed(vec![(
            "Status".into(),
            Value::Str("complete".into()),
        )]));
        assert!(matches!(state.outcome, Some(NativeResult::Failed { .. })));
        state.process_ended();
        assert!(state.settled);
        assert!(state.pending.is_empty());
    }

    let mut completed = active();
    completed.observe(status_changed("complete"));
    dispatch(&mut completed, 5);
    completed.control_timeout();
    assert!(matches!(
        completed.outcome,
        Some(NativeResult::Complete { .. })
    ));
    assert!(!completed.settled);
    completed.process_ended();
    assert!(completed.settled);
}

#[test]
fn invalid_progress_or_changed_file_identity_is_never_success() {
    let mut state = active();
    state.observe(changed(vec![
        ("Transferred".into(), Value::U64(38)),
        ("Status".into(), Value::Str("complete".into())),
    ]));
    assert!(matches!(state.outcome, Some(NativeResult::Failed { .. })));
    let mut state = active();
    state.observe(changed(vec![
        ("Filename".into(), Value::Str("/other/file".into())),
        ("Status".into(), Value::Str("complete".into())),
    ]));
    assert!(matches!(state.outcome, Some(NativeResult::Failed { .. })));
}

#[test]
fn duplicate_property_names_and_metadata_types_are_refused() {
    let duplicate = Value::options([
        ("Status".into(), Value::Str("active".into())),
        ("Status".into(), Value::Str("complete".into())),
    ]);
    assert!(!valid_properties(&duplicate));
    let mut state = active();
    state.observe(changed(vec![(
        "Transferred".into(),
        Value::Str("37".into()),
    )]));
    assert!(matches!(state.outcome, Some(NativeResult::Failed { .. })));
}

#[test]
fn incoming_addresses_resolve_real_paths_and_reject_ambiguity() {
    fn object(path: &str, interface: &str, properties: Value) -> Value {
        Value::DictEntry(
            Box::new(Value::ObjectPath(path.into())),
            Box::new(Value::Array {
                element: "{sa{sv}}".into(),
                items: vec![Value::DictEntry(
                    Box::new(Value::Str(interface.into())),
                    Box::new(properties),
                )],
            }),
        )
    }
    let bluez = state().device.bluez;
    let local = "AA:BB:CC:DD:EE:FF";
    let remote = "11:22:33:44:55:66";
    let adapter_path = "/org/bluez/hci7";
    // The remote path deliberately is not the conventional MAC-derived path.
    let device_path = "/org/bluez/hci7/actual_device";
    let adapter = object(
        adapter_path,
        "org.bluez.Adapter1",
        Value::options([("Address".into(), Value::Str(local.into()))]),
    );
    let device = object(
        device_path,
        "org.bluez.Device1",
        Value::options([
            ("Address".into(), Value::Str(remote.into())),
            ("Adapter".into(), Value::ObjectPath(adapter_path.into())),
        ]),
    );
    let tree = |items| {
        vec![Value::Array {
            element: "{oa{sa{sv}}}".into(),
            items,
        }]
    };
    let resolved = incoming_device(
        &tree(vec![adapter.clone(), device.clone()]),
        &bluez,
        local,
        remote,
    )
    .unwrap();
    assert_eq!(resolved.device_path, device_path);
    assert_eq!(resolved.adapter_path, adapter_path);
    assert_eq!(resolved.bluez, bluez);
    assert!(incoming_device(&tree(vec![device.clone()]), &bluez, local, remote).is_err());
    assert!(incoming_device(
        &tree(vec![adapter.clone(), device.clone()]),
        &bluez,
        "00:00:00:00:00:00",
        remote
    )
    .is_err());
    let duplicate_remote = object(
        "/org/bluez/hci7/another_device",
        "org.bluez.Device1",
        Value::options([
            ("Address".into(), Value::Str(remote.into())),
            ("Adapter".into(), Value::ObjectPath(adapter_path.into())),
        ]),
    );
    assert!(incoming_device(
        &tree(vec![adapter.clone(), device.clone(), duplicate_remote]),
        &bluez,
        local,
        remote
    )
    .is_err());
    assert!(incoming_device(
        &tree(vec![adapter.clone(), device.clone(), device]),
        &bluez,
        local,
        remote
    )
    .is_err());
}

#[test]
fn same_unique_name_on_a_restarted_bus_never_matches_the_selected_binding() {
    let selected = ServiceBinding::new("a".repeat(32), ":1.8".into()).unwrap();
    let bluez = state().device.bluez;
    assert!(system_binding_matches(
        &selected,
        &bluez,
        &"a".repeat(32),
        ":1.8"
    ));
    assert!(!system_binding_matches(
        &selected,
        &bluez,
        &"b".repeat(32),
        ":1.8"
    ));
    assert!(!system_binding_matches(
        &selected,
        &bluez,
        &"a".repeat(32),
        ":1.9"
    ));
    let mut stale_device = bluez.clone();
    stale_device.unique_owner = ":1.9".into();
    assert!(!system_binding_matches(
        &selected,
        &stale_device,
        &"a".repeat(32),
        ":1.8"
    ));
    // The opaque domain epoch is retained as supplied, never invented from
    // the GUID or treated as a substitute for comparing that actual GUID.
    assert_eq!(bluez.bus_epoch, 3);
}

#[test]
fn invalid_spawn_has_a_typed_failure_before_any_child_or_file_operation() {
    let prepared = state();
    let binding =
        ServiceBinding::new("a".repeat(32), prepared.device.bluez.unique_owner.clone()).unwrap();
    let mut invalid_device = prepared.device.clone();
    invalid_device.adapter_path.clear();
    for (request, device, binding) in [
        (
            RequestId {
                owner: 0,
                ..prepared.request
            },
            prepared.device.clone(),
            binding.clone(),
        ),
        (prepared.request, invalid_device, binding.clone()),
        (
            prepared.request,
            prepared.device.clone(),
            ServiceBinding {
                bus_id: String::new(),
                ..binding.clone()
            },
        ),
        (
            prepared.request,
            prepared.device,
            ServiceBinding {
                owner: ":1.9".into(),
                ..binding
            },
        ),
    ] {
        let source = admission(b"/not-opened/picture.png");
        let mut failure = match Client::spawn(request, device, binding, source) {
            Ok(_) => panic!("an invalid admission must not spawn a helper"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.reason(),
            "The outgoing file request is no longer valid."
        );
        assert!(!failure.owns_child());
        failure.terminate_and_reap().unwrap();
        failure.terminate_and_reap().unwrap();
        assert!(!failure.owns_child());
    }
}

#[test]
fn independent_session_dispatch_and_owned_reap_cover_every_operation() {
    let mut first = active();
    let prepared = state();
    let request = RequestId {
        serial: 12,
        ..prepared.request
    };
    let mut device = prepared.device;
    device.address = "22:33:44:55:66:77".into();
    device.device_path = "/org/bluez/hci0/dev_22_33_44_55_66_77".into();
    let gate = AdmissionGate {
        provider: prepared.provider,
        source: SourceId {
            lease: 12,
            ..prepared.source
        },
    };
    let mut second = SendState::new(
        request,
        gate.authorize(&gate.provider, &gate.source).unwrap(),
        device,
        ALIAS.into(),
        "AA:BB:CC:DD:EE:FF".into(),
    );
    // The second device dispatches its own CreateSession while the first is
    // active; payload work is not gated on another request's terminal event.
    let (pending, call) = dispatch(&mut second, 1);
    assert_eq!(pending, Pending::Create);
    assert_eq!(
        call.body.first(),
        Some(&Value::Str("22:33:44:55:66:77".into()))
    );
    assert!(first.outcome.is_none());
    first.observe(status_changed("complete"));
    let complete = first.outcome.clone();
    let mut states = [first, second];
    broadcast_provider_reaped(states.iter_mut());
    assert_eq!(states[0].outcome, complete);
    assert!(matches!(
        states[1].outcome,
        Some(NativeResult::Failed {
            reason: Failure::ProviderLost,
            ..
        })
    ));
    assert!(states
        .iter()
        .all(|state| state.settled && state.pending.is_empty()));
    states[1].observe(reply(1, vec![Value::ObjectPath(SESSION_PATH.into())]));
    assert!(states[1].session.is_none());
    assert!(!states[1]
        .work
        .iter()
        .any(|work| matches!(work, Work::Call(_, _))));
}

#[test]
fn watched_device_identity_changes_and_malformed_updates_fail_closed() {
    let device = state().device;
    let mut message = signal(
        PROPERTIES,
        "PropertiesChanged",
        &device.device_path,
        vec![
            Value::Str("org.bluez.Device1".into()),
            Value::options([("Address".into(), Value::Str("22:33:44:55:66:77".into()))]),
            Value::Array {
                element: "s".into(),
                items: vec![],
            },
        ],
    );
    message.sender = Some(device.bluez.unique_owner.clone());
    assert!(device_message_invalidates(&message, &device));
    let mut unrelated = message.clone();
    unrelated.sender = Some(":1.99".into());
    assert!(!device_message_invalidates(&unrelated, &device));
    message.body = vec![
        Value::Str("org.bluez.Device1".into()),
        Value::Str("malformed".into()),
        Value::Array {
            element: "s".into(),
            items: vec![],
        },
    ];
    assert!(device_message_invalidates(&message, &device));
}

#[test]
fn provider_settlement_requires_all_work_and_the_exact_actor_provider() {
    let actor = state().request;
    let provider = state().provider;
    let mut gate = ActorSettlement::default();
    gate.bound(&provider).unwrap();
    let receipt = ProviderSettlement {
        actor,
        provider: Some(provider.clone()),
        profile: ProfileFinalization::Unconfirmed {
            reason: "No external profile receipt.".into(),
        },
    };
    assert!(gate.accept(actor, &receipt, true).is_err());
    let mut stale = receipt.clone();
    stale.actor.serial += 1;
    assert!(gate.accept(actor, &stale, false).is_err());
    stale = receipt.clone();
    stale.provider.as_mut().unwrap().bus_epoch += 1;
    assert!(gate.accept(actor, &stale, false).is_err());
    gate.accept(actor, &receipt, false).unwrap();
    assert!(gate.accept(actor, &receipt, false).is_err());
    assert!(gate.bound(&provider).is_err());
}

#[test]
fn a_bound_provider_never_reports_no_profile_attempt() {
    let actor = state().request;
    let provider = state().provider;
    let mut gate = ActorSettlement::default();
    gate.bound(&provider).unwrap();
    let receipt = ProviderSettlement {
        actor,
        provider: Some(provider),
        profile: ProfileFinalization::NotAcquired,
    };
    assert!(gate.accept(actor, &receipt, false).is_err());
    let mut untouched = ActorSettlement::default();
    untouched
        .accept(
            actor,
            &ProviderSettlement {
                actor,
                provider: None,
                profile: ProfileFinalization::NotAcquired,
            },
            false,
        )
        .unwrap();
}

#[test]
fn directory_acquisition_requires_the_exact_chosen_receipt_and_lease() {
    let request = state().request;
    let receipt: SelectionReceipt = serde_json::from_value(serde_json::json!({
        "path": [47, 102, 111, 108, 100, 101, 114], "device": 23, "inode": 29, "kind": "directory"
    }))
    .unwrap();
    let mut directory = DirectoryId {
        lease: request.serial,
        device: 23,
        inode: 29,
    };
    assert!(directory_ack_matches(request, &receipt, &directory));
    directory.lease += 1;
    assert!(!directory_ack_matches(request, &receipt, &directory));
    directory.lease = request.serial;
    directory.inode += 1;
    assert!(!directory_ack_matches(request, &receipt, &directory));
    directory.inode = 29;
    directory.device += 1;
    assert!(!directory_ack_matches(request, &receipt, &directory));
    let file = admission(b"/file");
    assert!(!directory_ack_matches(request, &file.selection, &directory));
}

#[test]
fn incoming_scope_requires_ready_consent_and_rejects_stale_or_rebound_offers() {
    let transfer = active().transfer.unwrap();
    let consent = state().request;
    let mut scope = IncomingScope {
        consent,
        provider: transfer.provider.clone(),
        bluez: transfer.device.bluez.clone(),
        high: 0,
        ready: false,
    };
    let mut offer = IncomingOffer {
        transfer,
        authorization_serial: 17,
        consent,
        remote_name: "picture.png".into(),
        size: Some(37),
    };
    offer.transfer.request = RequestId {
        owner: 91,
        serial: 1,
    };
    let request = offer.transfer.request;
    assert!(scope.admit(request, &offer).is_err());
    scope.ready = true;
    let mut changed = offer.clone();
    changed.consent.serial += 1;
    assert!(scope.admit(request, &changed).is_err());
    changed = offer.clone();
    changed.transfer.provider.bus_epoch += 1;
    assert!(scope.admit(request, &changed).is_err());
    changed = offer.clone();
    changed.transfer.device.bluez.bus_epoch += 1;
    assert!(scope.admit(request, &changed).is_err());
    assert_eq!(scope.high, 0);
    scope.admit(request, &offer).unwrap();
    assert!(scope.admit(request, &offer).is_err());
    scope.ready = false;
    offer.transfer.request.serial += 1;
    assert!(scope.admit(offer.transfer.request, &offer).is_err());
}

#[test]
fn receive_retirement_failure_keeps_live_work_until_exact_retry_succeeds() {
    let actor = state().request;
    let provider = state().provider;
    let mut scope = IncomingScope {
        consent: actor,
        provider: provider.clone(),
        bluez: state().device.bluez,
        high: 0,
        ready: true,
    };
    let mut live = true;
    let mut gate = ActorSettlement::default();
    gate.bound(&provider).unwrap();
    let receipt = ProviderSettlement {
        actor,
        provider: Some(provider),
        profile: ProfileFinalization::Unconfirmed {
            reason: "No external profile receipt.".into(),
        },
    };
    if receive_mode_retired(
        Some(&mut scope),
        &Err("Unregister is still pending.".into()),
    ) {
        live = false;
    }
    assert!(!scope.ready);
    assert!(live);
    assert!(gate.accept(actor, &receipt, live).is_err());
    if receive_mode_retired(Some(&mut scope), &Ok(())) {
        live = false;
    }
    assert!(!live);
    gate.accept(actor, &receipt, live).unwrap();
}

#[test]
fn rejected_offer_release_cannot_replace_cleanup_after_dispatched_approval() {
    let offer = IncomingOffer {
        transfer: active().transfer.unwrap(),
        authorization_serial: 17,
        consent: state().request,
        remote_name: "picture.png".into(),
        size: Some(37),
    };
    let mut rejected = IncomingLease::new(offer.clone());
    assert!(rejected.release_rejected(&offer).is_err());
    rejected.end_callback(&offer).unwrap();
    rejected.release_rejected(&offer).unwrap();
    let mut stale = offer.clone();
    stale.authorization_serial += 1;
    assert!(rejected.release_rejected(&stale).is_err());
    let mut approved = IncomingLease::new(offer.clone());
    approved.approval(&offer).unwrap();
    // Expiry may race an approval write. It never proves no stage was started.
    approved.end_callback(&offer).unwrap();
    assert!(approved.release_rejected(&offer).is_err());
    assert!(approved.approval(&offer).is_err());
}

fn retained_incoming() -> (IncomingLease, ProviderScope, RetainedDataReceipt) {
    let offer = IncomingOffer {
        transfer: active().transfer.unwrap(),
        authorization_serial: 17,
        consent: state().request,
        remote_name: "picture.png".into(),
        size: Some(37),
    };
    let scope = ProviderScope {
        actor: state().request,
        provider: offer.transfer.provider.clone(),
        device: 41,
        inode: 43,
    };
    let data = ReceivedData {
        stage: StageId {
            lease: offer.transfer.request.serial,
            device: 23,
            inode: 29,
            bytes: 37,
        },
        completeness: seeddesk_app_services::obex_protocol::Completeness::Unconfirmed {
            reason: "The stream's completeness was not established.".into(),
        },
    };
    let receipt = RetainedDataReceipt {
        transfer: offer.transfer.clone(),
        data: data.clone(),
        recovery: RecoveryId {
            launch: scope.actor,
            scope_device: scope.device,
            scope_inode: scope.inode,
            record: "record.json".into(),
            payload_device: 47,
            payload_inode: 53,
            bytes: 37,
        },
    };
    let mut lease = IncomingLease::new(offer);
    lease.approval_requested = true;
    lease.data = Some(data);
    lease.retained = true;
    (lease, scope, receipt)
}

#[test]
fn keep_receipt_binds_original_stage_completeness_and_actual_native_scope() {
    let (mut lease, scope, receipt) = retained_incoming();
    lease.prepare_keep(&receipt.data.stage, 7).unwrap();
    for bad in 0..5 {
        let mut changed = receipt.clone();
        match bad {
            0 => changed.recovery.launch.serial += 1,
            1 => changed.recovery.scope_inode += 1,
            2 => changed.data.stage.inode += 1,
            3 => {
                changed.data.completeness =
                    seeddesk_app_services::obex_protocol::Completeness::Confirmed
            }
            _ => changed.recovery.record = "../record.json".into(),
        }
        assert!(lease.kept(7, &Ok(changed), &scope).is_err());
        assert!(lease.keep.is_some());
        assert!(lease.kept.is_none());
    }
    // A durable copy is a different actual inode; it never changes original
    // stage identity or promotes the transfer's completeness.
    assert_ne!(receipt.recovery.payload_inode, receipt.data.stage.inode);
    lease.kept(7, &Ok(receipt.clone()), &scope).unwrap();
    lease.adoption(7, &receipt).unwrap();
    assert!(lease.adoption(8, &receipt).is_err());
    let mut stale = receipt.clone();
    stale.recovery.payload_inode += 1;
    assert!(lease.adoption(7, &stale).is_err());
    assert!(
        lease.kept.is_some(),
        "validation alone never releases actual native custody"
    );
}

#[test]
fn failed_keep_accepts_a_new_exact_ticket_but_never_an_old_completion() {
    let (mut lease, scope, receipt) = retained_incoming();
    lease.prepare_keep(&receipt.data.stage, 7).unwrap();
    lease
        .kept(7, &Err("Storage synchronization failed.".into()), &scope)
        .unwrap();
    assert!(lease.data.is_some());
    assert!(lease.retained);
    assert!(lease.kept.is_none());
    lease.prepare_keep(&receipt.data.stage, 8).unwrap();
    assert!(lease.kept(7, &Ok(receipt.clone()), &scope).is_err());
    lease.kept(8, &Ok(receipt.clone()), &scope).unwrap();
    assert!(lease.prepare_keep(&receipt.data.stage, 9).is_err());
}

#[test]
fn provider_scope_cannot_rebind_to_a_later_file_or_replacement_provider() {
    let (_, scope, receipt) = retained_incoming();
    assert!(scope.valid(scope.actor));
    assert!(scope.matches(&receipt.recovery));
    let mut later = scope.actor;
    later.serial += 1;
    assert!(!scope.valid(later));
    let mut replacement = scope.clone();
    replacement.provider.bus_epoch += 1;
    let (mut lease, _, receipt) = retained_incoming();
    lease.prepare_keep(&receipt.data.stage, 7).unwrap();
    assert!(lease.kept(7, &Ok(receipt), &replacement).is_err());
}

#[test]
fn client_stock_data_policy_rejects_confirmed_without_releasing_custody() {
    let (original, _, receipt) = retained_incoming();
    for provider_failed in [false, true] {
        let mut lease = IncomingLease::new(original.offer.clone());
        lease.approval_requested = true;
        let mut data = receipt.data.clone();
        data.completeness = seeddesk_app_services::obex_protocol::Completeness::Confirmed;
        let detail = ReceiveDetail::Data {
            transfer: original.offer.transfer.clone(),
            data,
            provider_failed,
        };
        let ReceiveDetail::Data { data, .. } = detail else {
            unreachable!()
        };
        // Client::receive_event uses this exact validation before changing its
        // live map or forwarding a receipt. The diagnostic flag is no proof.
        assert!(lease
            .closed_data(original.offer.transfer.request, &data)
            .is_err());
        assert!(lease.data.is_none());
        assert!(lease.approval_requested);
        assert!(lease.release_rejected(&original.offer).is_err());
        let mut exact = receipt.data.clone();
        exact.stage.bytes = 0;
        lease
            .closed_data(original.offer.transfer.request, &exact)
            .unwrap();
        assert_eq!(lease.data.as_ref(), Some(&exact));
    }
}

#[test]
fn admission_batch_checks_owner_loss_and_newly_resolved_device_loss() {
    let state = state();
    let message = reply(7, vec![]);
    let lost = name_changed(SERVICE, &state.provider.unique_owner, ":1.99");
    assert!(admission_changed(
        &[message.clone(), lost],
        SERVICE,
        &state.provider,
        None
    ));
    let mut removed = signal(
        "org.freedesktop.DBus.ObjectManager",
        "InterfacesRemoved",
        "/",
        vec![
            Value::ObjectPath(state.device.device_path.clone()),
            dbus_strings(&["org.bluez.Device1"]),
        ],
    );
    removed.sender = Some(state.device.bluez.unique_owner.clone());
    let batch = [message, removed];
    assert!(!admission_changed(
        &batch,
        "org.bluez",
        &state.device.bluez,
        None
    ));
    assert!(admission_changed(
        &batch,
        "org.bluez",
        &state.device.bluez,
        Some(&state.device)
    ));
}

#[test]
fn alias_cleanup_refuses_renamed_directory_replacement_and_stale_link() {
    use seeddesk_atomic_file::FileIdentity;
    let directory = FileIdentity {
        device: 7,
        inode: 11,
    };
    let link = FileIdentity {
        device: 7,
        inode: 13,
    };
    // The original held directory still exists after a rename. A missing old
    // name does not authorize its cleanup, nor a replacement at that name.
    assert!(source::alias_entry_matches(directory, None).is_err());
    assert!(source::alias_entry_matches(
        directory,
        Some(FileIdentity {
            inode: 17,
            ..directory
        })
    )
    .is_err());
    assert!(source::alias_entry_matches(link, Some(FileIdentity { inode: 19, ..link })).is_err());
    assert!(source::alias_entry_matches(link, Some(directory)).is_err());
    // Matching names identify an entry; they never prove retirement of the
    // held inode or authorize a subsequent named unlink.
    source::alias_entry_matches(directory, Some(directory)).unwrap();
    source::alias_entry_matches(link, Some(link)).unwrap();
}

#[test]
fn revoked_unsent_start_is_retracted_but_written_send_waits_for_late_bound() {
    let mut create = state();
    dispatch(&mut create, 1);
    create.stop(None);
    assert!(!create.revoked_output(Some(vec![1])));
    assert!(create.settled);
    create.observe(reply(1, vec![Value::ObjectPath(SESSION_PATH.into())]));
    assert!(create.session.is_none());

    let mut unsent = before_send();
    unsent.stop(None);
    assert!(!unsent.revoked_output(Some(vec![3])));
    assert!(matches!(
        unsent.outcome,
        Some(NativeResult::Cancelled { .. })
    ));
    unsent.observe(reply(
        3,
        vec![
            Value::ObjectPath(TRANSFER_PATH.into()),
            properties("active", Some(0)),
        ],
    ));
    assert!(unsent.transfer.is_none());
    assert_eq!(dispatch(&mut unsent, 4).0, Pending::Remove);
    unsent.observe(reply(4, vec![]));
    assert!(unsent.settled);

    let mut written = before_send();
    written.stop(None);
    assert!(!written.revoked_output(Some(vec![])));
    assert!(written.outcome.is_none());
    written.observe(reply(
        3,
        vec![
            Value::ObjectPath(TRANSFER_PATH.into()),
            properties("active", Some(0)),
        ],
    ));
    assert!(written.transfer.is_some());
    assert!(written
        .work
        .iter()
        .any(|work| matches!(work, Work::Call(Pending::Cancel, _))));
}

#[test]
fn revoked_partial_frame_requires_exact_reap_and_keeps_source_session_ledger() {
    let mut partial = before_send();
    partial.stop(None);
    assert!(partial.revoked_output(None));
    assert!(partial.uncertain);
    assert!(partial.provider_disconnected);
    assert!(!partial.settled);
    assert!(partial.session.is_some());
    assert_eq!(partial.pending.get(&3), Some(&Pending::Send));
    partial.process_ended();
    assert!(partial.settled);
    assert!(partial.session.is_none());
}

#[test]
fn stopped_bootstrap_keeps_ownership_until_worker_completion_notification() {
    let (sent, reply) = std::sync::mpsc::channel();
    let mut task = ConnectionTask {
        held: Arc::new(Mutex::new(Some(Err(
            "controlled authentication refusal".into()
        )))),
        reply: Some(reply),
        stopped: Arc::new(AtomicBool::new(false)),
        finished: false,
    };
    // A stored result alone does not imply that the finite worker finished.
    assert!(task.poll().is_none());
    task.stop();
    assert!(task.stopped.load(Ordering::Acquire));
    assert!(!task.finished);
    sent.send(()).unwrap();
    assert!(matches!(task.poll(), Some(Err(_))));
    assert!(task.finished);
    assert!(task.poll().is_none());
}

#[test]
fn source_verification_never_authorizes_native_work_before_exact_result() {
    let prepared = state();
    let gate = AdmissionGate {
        provider: prepared.provider,
        source: prepared.source,
    };
    let (sent, reply) = std::sync::mpsc::channel();
    let verification = SourceVerification {
        kind: VerificationKind::Begin(gate.authorize(&gate.provider, &gate.source).unwrap()),
        reply,
    };
    assert!(verification.poll().is_none());
    sent.send(Err("source changed".into())).unwrap();
    assert!(matches!(verification.poll(), Some(Err(_))));
    // A checked Begin carries the original exact capability; the failure
    // cannot produce a new SendState or authorize a replacement source.
    let VerificationKind::Begin(authorization) = verification.kind else {
        panic!("wrong check kind")
    };
    assert_eq!(authorization.provider, gate.provider);
    assert_eq!(authorization.source, gate.source);
}

#[test]
fn native_worker_result_does_not_accept_or_retire_its_sealed_job() {
    let (sent, reply) = std::sync::mpsc::channel();
    let mut attempt = NativeAttempt {
        job: 17_u64,
        reply: Some(reply),
        result: None,
    };
    assert!(attempt.running());
    assert!(attempt.poll().is_none());
    sent.send(Err("controlled native cleanup failure".into()))
        .unwrap();
    assert!(matches!(attempt.poll(), Some(Err(_))));
    assert_eq!(attempt.job, 17);
    assert!(!attempt.running());
    attempt.retry();
    assert!(attempt.result.is_none());
    // Only the concrete native owner can accept its sealed receipt. Merely
    // receiving an Ok would still leave this exact job retained for it.
    attempt.result = Some(Ok(()));
    assert!(matches!(attempt.poll(), Some(Ok(()))));
    assert_eq!(attempt.job, 17);
}

fn data_task_fixture() -> (
    seeddesk_app_services::test_support::Directory,
    owned_provider::ControlledRoot,
    owned_provider::OwnedProvider,
    ClosedDataTask,
    Arc<DirectoryLease>,
    Destination,
) {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let scratch = seeddesk_app_services::test_support::Directory::new("obex-data-task");
    let base = scratch.join("native");
    let target = scratch.join("chosen");
    std::fs::create_dir(&base).unwrap();
    std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::create_dir(&target).unwrap();
    let file = File::open(&target).unwrap();
    let metadata = file.metadata().unwrap();
    let directory = Arc::new(
        DirectoryLease::from_held(
            file,
            seeddesk_atomic_file::FileIdentity {
                device: metadata.dev(),
                inode: metadata.ino(),
            },
            19,
        )
        .unwrap(),
    );
    let destination = Destination {
        directory: directory.identity().clone(),
        name: "saved.txt".into(),
    };
    let mut transfer = active().transfer.unwrap();
    transfer.request = RequestId {
        owner: 71,
        serial: 2,
    };
    let offer = IncomingOffer {
        transfer,
        authorization_serial: 17,
        consent: state().request,
        remote_name: "incoming.txt".into(),
        size: None,
    };
    let (provider, stage, root) = owned_provider::controlled_closed_stage(
        &base,
        state().request,
        &offer,
        &destination,
        b"exact closed data",
    )
    .unwrap();
    (
        scratch,
        root,
        provider,
        ClosedDataTask::new(stage),
        directory,
        destination,
    )
}

#[test]
fn closed_data_result_is_not_observed_before_worker_completion() {
    let (_scratch, _root, mut provider, mut task, _directory, _destination) = data_task_fixture();
    let (sent, reply) = std::sync::mpsc::channel();
    task.reply = Some(reply);
    task.reported = false;
    task.held.lock().unwrap().result = Some(StorageResult::Cleanup {
        attempt: 3,
        retain: true,
        result: Ok(()),
    });
    assert!(task.poll().is_none());
    assert!(task.busy());
    sent.send(()).unwrap();
    assert!(matches!(
        task.poll(),
        Some(StorageResult::Cleanup {
            attempt: 3,
            retain: true,
            result: Ok(())
        })
    ));
    assert!(!task.busy());
    task.with_settled(|work| work.stage.discard().unwrap())
        .unwrap();
    drop(task);
    provider.settle().unwrap();
}

#[test]
fn failed_or_panicked_data_attempt_keeps_the_actual_source_capability() {
    let (_scratch, _root, mut provider, mut task, _directory, _destination) = data_task_fixture();
    let identity = task.data.stage.clone();
    let failure = StorageAction::Cleanup {
        attempt: 4,
        retain: false,
    }
    .failure();
    task.failure = Some(failure);
    task.reported = false; // Same retained state as a refused finite spawn.
    assert!(matches!(
        task.poll(),
        Some(StorageResult::Cleanup { result: Err(_), .. })
    ));
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _held = task.held.lock().unwrap();
        panic!("controlled data worker panic");
    }))
    .is_err());
    let actual = task
        .with_settled(|work| (work.stage.identity(), work.stage.bytes))
        .unwrap();
    assert_eq!(actual.0.device, identity.device);
    assert_eq!(actual.0.inode, identity.inode);
    assert_eq!(actual.1, identity.bytes);
    task.with_settled(|work| work.stage.discard().unwrap())
        .unwrap();
    drop(task);
    provider.settle().unwrap();
}

#[test]
fn committed_publication_survives_a_missing_outer_result_without_republish() {
    use seeddesk_app_services::obex_protocol::domain::PublicationResult;
    let (scratch, _root, mut provider, mut task, directory, destination) = data_task_fixture();
    let transfer = task.transfer.clone();
    let data = task.data.clone();
    // Interrupt exactly after the irreversible native commit, before the task
    // stored its outer result. The concrete Publication owns the cached receipt.
    let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut work = task.held.lock().unwrap();
        work.stage.bind_recovery_stage(&data.stage).unwrap();
        let mut publication =
            Publication::new(transfer.clone(), data.stage.clone(), destination.clone()).unwrap();
        assert!(matches!(
            publication.attempt(&directory, &mut work.stage, &AtomicBool::new(false)),
            PublicationResult::Published { .. }
        ));
        work.publication = Some(publication);
        work.publication_destination = Some(destination.clone());
        panic!("controlled post-commit interruption");
    }));
    assert!(interrupted.is_err());
    task.with_settled(|work| {
        assert!(matches!(
            work.failed_attempt(
                StorageAction::Publish {
                    directory: Arc::clone(&directory),
                    destination: destination.clone()
                }
                .failure()
            ),
            StorageResult::Publication(PublicationResult::Published { bytes: 17 })
        ));
        assert!(matches!(
            work.failed_attempt(
                StorageAction::Cleanup {
                    attempt: 9,
                    retain: false
                }
                .failure()
            ),
            StorageResult::Cleanup {
                attempt: 9,
                result: Err(_),
                ..
            }
        ));
    })
    .unwrap();
    // Exercise the first ordinary polling callback with no outer result,
    // including a disconnected notification. It must report the cached commit
    // without rerunning Publication or asking the model to retain/discard it.
    let (sent, reply) = std::sync::mpsc::channel();
    drop(sent);
    task.reply = Some(reply);
    task.failure = Some(
        StorageAction::Publish {
            directory: Arc::clone(&directory),
            destination,
        }
        .failure(),
    );
    task.reported = false;
    assert!(matches!(
        task.poll(),
        Some(StorageResult::Publication(PublicationResult::Published {
            bytes: 17
        }))
    ));
    assert!(task.poll().is_none());
    assert_eq!(
        std::fs::read(scratch.join("chosen/saved.txt")).unwrap(),
        b"exact closed data"
    );
    task.with_settled(|work| {
        work.run(
            StorageAction::Cleanup {
                attempt: 5,
                retain: false,
            },
            &transfer,
            &data,
            &AtomicBool::new(false),
        )
    })
    .unwrap();
    drop(task);
    provider.settle().unwrap();
}

#[test]
fn receive_begin_requires_the_exact_prepared_mode_provider_and_directory() {
    let request = state().request;
    let provider = state().provider;
    let directory = DirectoryId {
        lease: 9,
        device: 17,
        inode: 19,
    };
    let consent = ReceiveConsent {
        id: request,
        provider: provider.clone(),
        directory: directory.clone(),
    };
    assert!(receive_begin_matches(
        request, &provider, &directory, &consent
    ));
    let mut stale = consent.clone();
    stale.id.serial += 1;
    assert!(!receive_begin_matches(
        request, &provider, &directory, &stale
    ));
    stale = consent.clone();
    stale.provider.bus_epoch += 1;
    assert!(!receive_begin_matches(
        request, &provider, &directory, &stale
    ));
    stale = consent;
    stale.directory.inode += 1;
    assert!(!receive_begin_matches(
        request, &provider, &directory, &stale
    ));
}

#[test]
fn receive_metadata_turns_revisit_every_admitted_request_without_a_count_cap() {
    let requests: BTreeMap<_, _> = (1..=MAX_EVENTS * 3 + 1)
        .map(|serial| {
            (
                RequestId {
                    owner: 9,
                    serial: serial as u64,
                },
                (),
            )
        })
        .collect();
    let mut cursor = None;
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..4 {
        let turn = fair_requests(&requests, &mut cursor);
        assert!(turn.len() <= MAX_EVENTS);
        seen.extend(turn);
    }
    assert_eq!(seen.len(), requests.len());
}

#[derive(Default)]
struct BackpressuredWriter {
    bytes: Vec<u8>,
    available: usize,
}
impl Write for BackpressuredWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.available == 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let count = self.available.min(7).min(bytes.len());
        self.bytes.extend_from_slice(&bytes[..count]);
        self.available -= count;
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
#[test]
fn a_slow_reader_preserves_more_than_one_encoded_turn_of_critical_receipts() {
    let mut outbox = EventOutbox::default();
    let total = MAX_EVENTS * 3 + 1;
    for serial in 1..=total {
        outbox.push(
            RequestId {
                owner: 17,
                serial: serial as u64,
            },
            Detail::Finished(NativeResult::Cancelled {
                transferred: serial as u64,
            }),
        );
    }
    let actor = RequestId {
        owner: 17,
        serial: 1,
    };
    outbox.push(
        actor,
        Detail::ProviderSettled(ProviderSettlement {
            actor,
            provider: None,
            profile: ProfileFinalization::NotAcquired,
        }),
    );
    outbox.push(actor, Detail::ActorFinished);
    let mut writer = BackpressuredWriter::default();
    outbox.flush(&mut writer).unwrap();
    assert_eq!(outbox.encoded.len(), MAX_EVENTS);
    assert_eq!(outbox.pending.len(), total + 2 - MAX_EVENTS);
    assert!(writer.bytes.is_empty());
    // Deterministic partial writes and explicit WouldBlock, no socket-buffer
    // capacity, scheduler, sleeps or wall-clock progress assumptions.
    while outbox.has_pending() {
        writer.available = 113;
        outbox.flush(&mut writer).unwrap();
        assert!(outbox.encoded.len() <= MAX_EVENTS);
    }
    let mut bytes = writer.bytes.as_slice();
    let mut events = vec![];
    while !bytes.is_empty() {
        let size = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        events.push(serde_json::from_slice::<Event>(&bytes[4..size + 4]).unwrap());
        bytes = &bytes[size + 4..];
    }
    assert_eq!(events.len(), total + 2);
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event.serial, index as u64 + 1);
    }
    for (index, event) in events[..total].iter().enumerate() {
        assert_eq!(event.request.serial, index as u64 + 1);
        assert!(
            matches!(event.detail, Detail::Finished(NativeResult::Cancelled { transferred }) if transferred == index as u64 + 1)
        );
    }
    assert!(matches!(events[total].detail, Detail::ProviderSettled(_)));
    assert!(matches!(events[total + 1].detail, Detail::ActorFinished));
}
#[test]
fn outbox_coalesces_progress_but_keeps_critical_ordering_barriers() {
    let transfer = active().transfer.unwrap();
    let request = transfer.request;
    let mut outbox = EventOutbox::default();
    for transferred in 1..=100 {
        outbox.push(
            request,
            Detail::Progress {
                transfer: transfer.clone(),
                progress: Progress {
                    transferred,
                    total: Some(100),
                },
            },
        );
    }
    assert_eq!(outbox.pending.len(), 1);
    outbox.push(
        request,
        Detail::Settling(NativeResult::Cancelled { transferred: 100 }),
    );
    outbox.push(request, Detail::CleanupPending("retained alias".into()));
    outbox.push(
        request,
        Detail::CleanupPending("same retained alias retry".into()),
    );
    outbox.push(
        request,
        Detail::Finished(NativeResult::Cancelled { transferred: 100 }),
    );
    assert_eq!(outbox.pending.len(), 4);
    assert!(matches!(
        outbox.pending[0].1,
        Detail::Progress {
            progress: Progress {
                transferred: 100,
                ..
            },
            ..
        }
    ));
    assert!(matches!(outbox.pending[1].1, Detail::Settling(_)));
    assert!(matches!(outbox.pending[3].1, Detail::Finished(_)));
}

fn pending_native_offer(offer: IncomingOffer) -> IncomingNative {
    let metadata = OfferMetadata {
        provider: offer.transfer.provider.clone(),
        authorization_serial: offer.authorization_serial,
        transfer_path: offer.transfer.transfer_path.clone(),
        session_path: offer.transfer.session_path.clone(),
        source_address: "AA:BB:CC:DD:EE:FF".into(),
        destination_address: offer.transfer.device.address.clone(),
        remote_name: offer.remote_name.clone(),
        size: offer.size,
        incarnation: offer.transfer.incarnation,
    };
    IncomingNative {
        offer,
        metadata,
        destination: None,
        preparation: None,
        preparation_cleanup: None,
        close: None,
        closed: None,
        terminal: None,
        cleanup: None,
        adopted: None,
        authorized: false,
        no_grant_reported: false,
        provider_failed: false,
        watch: None,
        callback_ended: false,
        end_notified: false,
        invalidated: false,
        grant_attempted: false,
        finished: false,
    }
}
#[test]
fn device_loss_does_not_hide_the_exact_rejected_callback_end_or_release_a_reused_offer() {
    let (lease, _, _) = retained_incoming();
    let offer = lease.offer;
    let mut native = pending_native_offer(offer.clone());
    native.invalidated = true; // Future grant is revoked, callback still owned.
    assert!(!native.callback_ended);
    assert!(!native.release_rejected(&offer));
    let mut stale = offer.clone();
    stale.transfer.incarnation += 1;
    stale.transfer.request.serial += 1;
    assert!(native
        .ended_event(&stale, "stale same path".into())
        .is_none());
    assert!(!native.callback_ended);
    let event = native
        .ended_event(&offer, "exact owned reap".into())
        .unwrap();
    let ReceiveDetail::OfferEnded { offer: ended, .. } = event else {
        panic!("exact end")
    };
    let mut rejected = IncomingLease::new(offer.clone());
    rejected.end_callback(&ended).unwrap();
    rejected.release_rejected(&ended).unwrap();
    assert!(native.ended_event(&offer, "duplicate end".into()).is_none());
    assert!(native.release_rejected(&ended));
    let mut actor = ReceiveActor::default();
    actor.incoming.insert(offer.transfer.request, native);
    assert!(
        !actor.has_work(),
        "the rejected watch no longer prevents settlement"
    );
    let mut replacement = pending_native_offer(stale.clone());
    replacement.invalidated = true;
    assert!(replacement
        .ended_event(&offer, "old completion".into())
        .is_none());
    assert!(!replacement.release_rejected(&offer));
    assert!(replacement
        .ended_event(&stale, "current exact reap".into())
        .is_some());
    assert!(replacement.release_rejected(&stale));
}

#[test]
fn retired_incoming_data_does_not_reopen_callback_accounting() {
    let (lease, _, _) = retained_incoming();
    let offer = lease.offer;
    let mut completed = pending_native_offer(offer.clone());
    completed.authorized = true;
    completed.grant_attempted = true;
    // Mirrors cleanup/adoption before provider shutdown: the parent has
    // consumed the final receipt and removed this incoming request.
    completed.finished = true;
    assert!(!completed.end_notified);
    assert!(completed
        .ended_event(&offer, "The owned Bluetooth provider ended.".into())
        .is_none());
    assert!(!completed.end_notified);

    // A failed cleanup still owns its callback accounting. Reusing the path
    // does not let an older offer finish the new exact authorization.
    let mut replacement = offer.clone();
    replacement.transfer.request.serial += 1;
    replacement.transfer.incarnation += 1;
    replacement.authorization_serial += 1;
    let mut unfinished = pending_native_offer(replacement.clone());
    unfinished.authorized = true;
    unfinished.grant_attempted = true;
    assert!(unfinished.ended_event(&offer, "old reap".into()).is_none());
    assert!(!unfinished.callback_ended);
    assert!(!unfinished.end_notified);
    assert!(matches!(
        unfinished.ended_event(&replacement, "exact reap".into()),
        Some(ReceiveDetail::OfferEnded { offer: ended, .. }) if ended == replacement
    ));
    assert!(unfinished.callback_ended);
    assert!(unfinished.end_notified);
    assert!(!unfinished.finished);
    assert!(unfinished
        .ended_event(&replacement, "duplicate reap".into())
        .is_none());
}

#[test]
fn another_requests_critical_event_is_a_global_progress_coalescing_barrier() {
    let transfer = active().transfer.unwrap();
    let request = transfer.request;
    let mut other = transfer.clone();
    other.request.serial += 1;
    let mut outbox = EventOutbox::default();
    outbox.push(
        request,
        Detail::Progress {
            transfer: transfer.clone(),
            progress: Progress {
                transferred: 1,
                total: None,
            },
        },
    );
    outbox.push(other.request, Detail::Bound(other));
    outbox.push(
        request,
        Detail::Progress {
            transfer,
            progress: Progress {
                transferred: 2,
                total: None,
            },
        },
    );
    assert_eq!(outbox.pending.len(), 3);
    assert!(matches!(
        outbox.pending[0].1,
        Detail::Progress {
            progress: Progress { transferred: 1, .. },
            ..
        }
    ));
    assert!(matches!(outbox.pending[1].1, Detail::Bound(_)));
    assert!(matches!(
        outbox.pending[2].1,
        Detail::Progress {
            progress: Progress { transferred: 2, .. },
            ..
        }
    ));
}
#[test]
fn missing_or_failed_rejection_evidence_never_ends_a_callback() {
    let (lease, _, _) = retained_incoming();
    let mut native = pending_native_offer(lease.offer.clone());
    let mut agent = None;
    let proved = reject_callback(&mut agent, &native.metadata, false, "unavailable stream");
    assert!(!proved);
    assert!(callback_end_if(
        proved,
        &native.offer,
        &mut native.callback_ended,
        &mut native.end_notified,
        &lease.offer,
        "not an end receipt".into()
    )
    .is_none());
    assert!(!native.callback_ended);
    assert!(!native.end_notified);
    assert!(!native.release_rejected(&lease.offer));
    // Actual exact native reap/expiry is independent evidence, after the
    // no-grant failure. It then permits one end notification and release.
    assert!(native
        .ended_event(&lease.offer, "actual exact reap".into())
        .is_some());
    assert!(native.release_rejected(&lease.offer));
}

fn recovered_protocol() -> (RecoveryClient, recovered::Entry) {
    let (lease, _, receipt) = retained_incoming();
    let scan = state().request;
    let entry = recovered::Entry {
        id: recovered::Id { scan, serial: 1 },
        record: receipt.recovery.clone(),
        origin: lease.offer,
        historical_destination: Destination {
            directory: DirectoryId {
                lease: 7,
                device: 41,
                inode: 43,
            },
            name: "old.txt".into(),
        },
        data: recovered::Data::Closed(ReceivedData {
            stage: StageId {
                lease: 1,
                device: receipt.recovery.payload_device,
                inode: receipt.recovery.payload_inode,
                bytes: receipt.recovery.bytes,
            },
            completeness: receipt.data.completeness,
        }),
    };
    let mut protocol = RecoveryClient::new(scan);
    protocol.command(scan, &RecoveryAction::Scan).unwrap();
    (protocol, entry)
}
#[test]
fn recovery_inventory_stream_has_no_frame_count_limit_and_never_accepts_partial_error_completion() {
    let (mut protocol, entry) = recovered_protocol();
    let scan = protocol.scan;
    for serial in 1..=(MAX_EVENTS * 3 + 1) as u64 {
        let mut row = entry.clone();
        row.id.serial = serial;
        if let recovered::Data::Closed(data) = &mut row.data {
            data.stage.lease = serial;
        }
        assert!(
            encode_frame(&Event {
                version: VERSION,
                request: scan,
                serial,
                detail: Detail::Recovery(RecoveryDetail::Entry(Box::new(row.clone())))
            })
            .unwrap()
            .len()
                <= MAX_FRAME + 4
        );
        protocol
            .event(scan, &RecoveryDetail::Entry(Box::new(row)))
            .unwrap();
    }
    assert!(protocol
        .event(scan, &RecoveryDetail::Scanned(Err("partial stream".into())))
        .is_err());
    assert!(!protocol.scanned);
    protocol
        .event(scan, &RecoveryDetail::Scanned(Ok(())))
        .unwrap();
    protocol
        .command(scan, &RecoveryAction::Release { attempt: 1 })
        .unwrap();
    for serial in 1..=protocol.entries.len() as u64 {
        protocol
            .event(
                scan,
                &RecoveryDetail::ReleaseRetained {
                    attempt: 1,
                    entry: recovered::Id { scan, serial },
                },
            )
            .unwrap();
    }
    protocol
        .event(
            scan,
            &RecoveryDetail::Released {
                attempt: 1,
                result: Ok(()),
            },
        )
        .unwrap();
    assert!(protocol.released);
}
#[test]
fn recovery_abandonment_keeps_acquisition_identity_and_never_starts_a_late_prepared_save() {
    let (mut protocol, entry) = recovered_protocol();
    let scan = protocol.scan;
    protocol
        .event(scan, &RecoveryDetail::Entry(Box::new(entry.clone())))
        .unwrap();
    protocol
        .event(scan, &RecoveryDetail::Scanned(Ok(())))
        .unwrap();
    let operation = RequestId {
        serial: scan.serial + 1,
        ..scan
    };
    let selection: SelectionReceipt = serde_json::from_value(
        serde_json::json!({ "path": [47,100], "device":23, "inode":29, "kind":"directory" }),
    )
    .unwrap();
    protocol
        .command(
            operation,
            &RecoveryAction::PrepareSave {
                entry: entry.id,
                directory: selection.clone(),
                descriptor: 17,
                name: "fresh.txt".into(),
            },
        )
        .unwrap();
    protocol
        .command(operation, &RecoveryAction::AbandonSave { entry: entry.id })
        .unwrap();
    let directory = DirectoryId {
        lease: operation.serial,
        device: selection.device(),
        inode: selection.inode(),
    };
    protocol
        .event(
            operation,
            &RecoveryDetail::DirectoryAcquired {
                entry: entry.id,
                directory: directory.clone(),
            },
        )
        .unwrap();
    let destination = Destination {
        directory,
        name: "fresh.txt".into(),
    };
    protocol
        .event(
            operation,
            &RecoveryDetail::Prepared {
                entry: entry.id,
                destination: destination.clone(),
            },
        )
        .unwrap();
    assert!(protocol
        .command(
            operation,
            &RecoveryAction::Publish {
                entry: Box::new(entry.clone()),
                destination
            }
        )
        .is_err());
    protocol
        .event(
            operation,
            &RecoveryDetail::SaveAbandoned {
                entry: entry.id,
                result: Ok(()),
            },
        )
        .unwrap();
    assert!(!protocol.operations.contains_key(&operation));
    assert!(!protocol.disposed.contains(&entry.id));
}

#[test]
fn recovered_save_uses_fresh_payload_identity_without_rebinding_original_stage_history() {
    use seeddesk_app_services::obex_protocol::domain::PublicationResult;
    use std::os::unix::fs::MetadataExt;
    let (scratch, _root, mut provider, mut task, old_directory, _) = data_task_fixture();
    let original = task.data.stage.clone();
    let transfer = task.transfer.clone();
    let data = task.data.clone();
    task.with_settled(|work| {
        rustix::fs::unlinkat(
            work.stage.source_directory(),
            work.stage.source_name(),
            rustix::fs::AtFlags::empty(),
        )
        .unwrap();
        assert_eq!(work.stage.payload().metadata().unwrap().nlink(), 0);
    })
    .unwrap();
    let kept = task
        .with_settled(|work| {
            work.run(
                StorageAction::Keep { attempt: 1 },
                &transfer,
                &data,
                &AtomicBool::new(false),
            )
        })
        .unwrap();
    let StorageResult::Kept { result, .. } = kept else {
        panic!("actual durable Keep")
    };
    let Ok(receipt) = *result else {
        panic!("actual durable Keep")
    };
    assert_ne!(
        receipt.recovery.payload_inode, original.inode,
        "unlinked bytes require a named private copy"
    );
    let stop = provider.prepare_shutdown();
    stop.run().unwrap();
    provider.accept_shutdown(&stop).unwrap();
    drop(stop);
    let job = provider
        .prepare_finalization(owned_provider::FinalizationMode::Keep)
        .unwrap();
    job.run().unwrap();
    let handoff = provider.accept_finalization(&job).unwrap().unwrap();
    assert_eq!(handoff.stages().len(), 1);
    // Model adoption and exact native handoff have happened in this controlled
    // fixture. The accepted job still holds the recovery scope through its
    // LaunchSpec, so provider Drop alone must not be mistaken for release.
    drop(task);
    drop(handoff);
    drop(old_directory);
    let base = File::open(scratch.join("native")).unwrap();
    assert!(super::super::recovery::scan_orphans(&base)
        .unwrap()
        .scopes
        .is_empty());
    let mut provider = Some(provider);
    let mut finalization = Some(NativeAttempt::new(job));
    release_finalized_owner(&mut finalization, &mut provider);
    assert!(provider.is_none());
    assert!(finalization.is_none());
    let mut scan = super::super::recovery::scan_orphans(&base).unwrap();
    let scan_id = RequestId {
        owner: 91,
        serial: 1,
    };
    let inventory = scan.inventory(scan_id).unwrap();
    assert_eq!(inventory.entries.len(), 1);
    let entry = inventory.entries[0].clone();
    let source = scan
        .scopes
        .iter_mut()
        .find_map(|scope| scope.entries.pop())
        .unwrap();
    assert_eq!(source.descriptor().original_stage, Some(original.clone()));
    let recovered::Data::Closed(recovered_data) = &entry.data else {
        panic!("closed native inventory")
    };
    assert_eq!(recovered_data.stage.lease, entry.id.serial);
    assert_ne!(recovered_data.stage.lease, original.lease);
    assert_ne!(recovered_data.stage.inode, original.inode);
    let source = source
        .into_closed()
        .unwrap_or_else(|_| panic!("native close receipt"));
    let mut recovered_task = ClosedDataTask::recovered(source, &entry);
    assert_eq!(recovered_task.data, *recovered_data);
    let target = scratch.join("fresh-choice");
    std::fs::create_dir(&target).unwrap();
    let chosen = File::open(&target).unwrap();
    let metadata = chosen.metadata().unwrap();
    let directory = Arc::new(
        DirectoryLease::from_held(
            chosen,
            seeddesk_atomic_file::FileIdentity {
                device: metadata.dev(),
                inode: metadata.ino(),
            },
            2,
        )
        .unwrap(),
    );
    let destination = Destination {
        directory: directory.identity().clone(),
        name: "recovered.txt".into(),
    };
    let transfer = recovered_task.transfer.clone(); // historical native binding only
    let data = recovered_task.data.clone();
    let saved = recovered_task
        .with_settled(|work| {
            work.run(
                StorageAction::Publish {
                    directory: Arc::clone(&directory),
                    destination,
                },
                &transfer,
                &data,
                &AtomicBool::new(false),
            )
        })
        .unwrap();
    assert!(matches!(
        saved,
        StorageResult::Publication(PublicationResult::Published { bytes: 17 })
    ));
    assert_eq!(
        std::fs::read(target.join("recovered.txt")).unwrap(),
        b"exact closed data"
    );
    let cleaned = recovered_task
        .with_settled(|work| {
            work.run(
                StorageAction::Cleanup {
                    attempt: 1,
                    retain: false,
                },
                &transfer,
                &data,
                &AtomicBool::new(false),
            )
        })
        .unwrap();
    assert!(matches!(
        cleaned,
        StorageResult::Cleanup { result: Ok(()), .. }
    ));
    drop(directory);
    let source = Box::new(recovered_task)
        .into_stage()
        .unwrap_or_else(|_| panic!("settled exclusive stage"));
    let release = scan.prepare_release(
        vec![super::super::recovery::ReleaseRow::Closed {
            id: entry.id,
            source,
        }],
        vec![],
    );
    // The actual batch verifier compares the immutable historical record.stage.
    // Accidentally using the live bind_recovery_stage route makes this fail.
    release.run().unwrap();
    assert_eq!(
        release.receipt().unwrap(),
        recovered::Released {
            scan: scan_id,
            retained: vec![]
        }
    );
}

#[test]
fn returning_a_recovery_stage_refuses_while_a_worker_still_holds_the_slot() {
    let (_scratch, _root, mut provider, task, _directory, _destination) = data_task_fixture();
    let worker_capability = Arc::clone(&task.held);
    let identity = task.data.stage.clone();
    let task = match Box::new(task).into_stage() {
        Ok(_) => panic!("worker still owns the slot"),
        Err(task) => task,
    };
    assert_eq!(task.data.stage, identity);
    drop(worker_capability);
    let mut source = task
        .into_stage()
        .unwrap_or_else(|_| panic!("exclusive settled slot"));
    assert_eq!(source.identity().inode, identity.inode);
    source.discard().unwrap();
    drop(source);
    provider.settle().unwrap();
}

fn source_alias_fixture() -> (
    seeddesk_app_services::test_support::Directory,
    source::Lease,
    std::path::PathBuf,
) {
    let (scratch, lease, directory) =
        source_alias_fixture_using(|parent, admission| source::Lease::admit(parent, admission, 1));
    assert!(lease.admission_error().is_none());
    assert_eq!(
        std::fs::read(lease.provider_path()).unwrap(),
        b"held source bytes"
    );
    (scratch, lease, directory)
}

fn source_alias_fixture_using(
    prepare: impl FnOnce(&source::ParentDescriptors, Admission) -> Result<source::Lease, String>,
) -> (
    seeddesk_app_services::test_support::Directory,
    source::Lease,
    std::path::PathBuf,
) {
    use std::os::fd::AsRawFd;
    use std::os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
    };
    let scratch = seeddesk_app_services::test_support::Directory::new("obex-alias-retirement");
    scratch.write("selected", b"held source bytes");
    let runtime = scratch.join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    let selected = File::open(scratch.join("selected")).unwrap();
    let metadata = selected.metadata().unwrap();
    let admission = Admission {
        selection: serde_json::from_value(serde_json::json!({
            "path": scratch.join("selected").as_os_str().as_bytes(),
            "device": metadata.dev(), "inode": metadata.ino(), "kind": "file",
        }))
        .unwrap(),
        descriptor: selected.as_raw_fd(),
        display_name: "approved.txt".into(),
    };
    let parent =
        source::ParentDescriptors::from_current_test_process(File::open(&runtime).unwrap())
            .unwrap();
    let lease = prepare(&parent, admission).unwrap();
    let directory = std::fs::read_link(lease.provider_path().parent().unwrap()).unwrap();
    (scratch, lease, directory)
}

fn source_alias_custody(lease: &source::Lease) -> [Option<(i32, u64, u64)>; 4] {
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
    lease.held_for_test().map(|file| {
        file.map(|file| {
            let metadata = file.metadata().unwrap();
            (file.as_raw_fd(), metadata.dev(), metadata.ino())
        })
    })
}

#[test]
fn alias_cleanup_retires_the_owned_namespace_and_releases_only_completed_custody() {
    let (_scratch, mut lease, directory) = source_alias_fixture();
    assert!(source_alias_custody(&lease).iter().all(Option::is_some));
    lease.cleanup().unwrap();
    assert!(source_alias_custody(&lease).iter().all(Option::is_none));
    assert!(!directory.exists());
    lease.cleanup().unwrap();
}

#[test]
fn alias_cleanup_missing_name_retains_the_moved_link_until_both_originals_are_unlinked() {
    use std::os::unix::fs::MetadataExt;
    let (scratch, mut lease, directory) = source_alias_fixture();
    let held = source_alias_custody(&lease);
    let moved = scratch.join("moved-alias");
    std::fs::rename(directory.join("approved.txt"), &moved).unwrap();
    std::fs::remove_dir(&directory).unwrap();
    assert_eq!(
        lease.held_for_test()[2]
            .unwrap()
            .metadata()
            .unwrap()
            .nlink(),
        0
    );
    assert_eq!(
        lease.held_for_test()[1]
            .unwrap()
            .metadata()
            .unwrap()
            .nlink(),
        1
    );
    assert!(lease.cleanup().is_err());
    assert_eq!(source_alias_custody(&lease), held);
    assert_eq!(std::fs::read(&moved).unwrap(), b"held source bytes");
    std::fs::remove_file(&moved).unwrap();
    lease.cleanup().unwrap();
    assert!(source_alias_custody(&lease).iter().all(Option::is_none));
    lease.cleanup().unwrap(); // Exact completed retirement remains idempotent.
}

#[test]
fn alias_cleanup_preserves_a_replacement_link_after_a_matching_named_observation() {
    use std::os::unix::fs::{symlink, MetadataExt};
    let (scratch, mut lease, directory) = source_alias_fixture();
    let held = source_alias_custody(&lease);
    let leaf = directory.join("approved.txt");
    // Deterministic boundary: the old named observation succeeds, then a
    // different actor swaps the entry before cleanup gets a turn. No timing.
    let observed = std::fs::symlink_metadata(&leaf).unwrap();
    assert_eq!(
        (observed.dev(), observed.ino()),
        (held[1].unwrap().1, held[1].unwrap().2)
    );
    let original = scratch.join("original-link");
    std::fs::rename(&leaf, &original).unwrap();
    symlink("/controlled-foreign-target", &leaf).unwrap();
    let replacement = std::fs::symlink_metadata(&leaf).unwrap();
    assert!(lease.cleanup().is_err());
    assert_eq!(
        std::fs::symlink_metadata(&leaf).unwrap().ino(),
        replacement.ino()
    );
    assert_eq!(
        std::fs::read_link(&leaf).unwrap(),
        std::path::PathBuf::from("/controlled-foreign-target")
    );
    assert_eq!(source_alias_custody(&lease), held);
    std::fs::remove_file(&original).unwrap();
    // The held link is now retired, but the directory is still linked. Keep
    // even that zero-link FD and the source FD while any owned object remains.
    assert!(lease.cleanup().is_err());
    assert_eq!(source_alias_custody(&lease), held);
    let replacement_after = scratch.join("replacement-link");
    std::fs::rename(&leaf, &replacement_after).unwrap();
    std::fs::remove_dir(&directory).unwrap();
    lease.cleanup().unwrap();
    assert_eq!(
        std::fs::symlink_metadata(&replacement_after).unwrap().ino(),
        replacement.ino()
    );
    assert_eq!(
        std::fs::read_link(&replacement_after).unwrap(),
        std::path::PathBuf::from("/controlled-foreign-target")
    );
}

#[test]
fn alias_cleanup_preserves_a_replacement_directory_after_a_matching_named_observation() {
    use std::os::unix::fs::MetadataExt;
    let (scratch, mut lease, directory) = source_alias_fixture();
    let held = source_alias_custody(&lease);
    let observed = std::fs::metadata(&directory).unwrap();
    assert_eq!(
        (observed.dev(), observed.ino()),
        (held[2].unwrap().1, held[2].unwrap().2)
    );
    let original = scratch.join("moved-directory");
    std::fs::rename(&directory, &original).unwrap();
    std::fs::create_dir(&directory).unwrap(); // Deliberately empty: rmdir would succeed.
    let replacement = std::fs::metadata(&directory).unwrap();
    assert!(lease.cleanup().is_err());
    assert_eq!(source_alias_custody(&lease), held);
    std::fs::remove_file(original.join("approved.txt")).unwrap();
    assert!(lease.cleanup().is_err());
    assert_eq!(source_alias_custody(&lease), held);
    assert_eq!(
        std::fs::metadata(&directory).unwrap().ino(),
        replacement.ino()
    );
    std::fs::remove_dir(&original).unwrap();
    lease.cleanup().unwrap();
    assert_eq!(
        std::fs::metadata(&directory).unwrap().ino(),
        replacement.ino()
    );
    assert!(source_alias_custody(&lease).iter().all(Option::is_none));
}

#[test]
fn alias_cleanup_successful_named_unlink_cannot_retire_a_moved_held_link() {
    let (scratch, mut lease, directory) = source_alias_fixture();
    let held = source_alias_custody(&lease);
    let moved = scratch.join("moved-during-unlink");
    let mut calls = 0;
    let error = lease
        .cleanup_with_unlink_for_test(|parent, name, is_directory| {
            calls += 1;
            assert!(!is_directory);
            // The real precheck saw the original. Interleave a namespace change
            // before the named syscall, then return its actual successful result.
            std::fs::rename(directory.join(name), &moved).unwrap();
            std::os::unix::fs::symlink("/controlled-replacement", directory.join(name)).unwrap();
            rustix::fs::unlinkat(parent, name, rustix::fs::AtFlags::empty())
                .map_err(|error| error.to_string())
        })
        .unwrap_err();
    assert_eq!(calls, 1);
    assert!(error.contains("symlink is still linked"));
    assert_eq!(source_alias_custody(&lease), held);
    assert_eq!(std::fs::read(&moved).unwrap(), b"held source bytes");
    assert!(lease.cleanup().is_err()); // Missing name is still not retirement.
    assert_eq!(source_alias_custody(&lease), held);
    std::fs::remove_file(&moved).unwrap();
    lease.cleanup().unwrap();
}

#[test]
fn alias_cleanup_successful_named_rmdir_cannot_retire_a_moved_held_directory() {
    let (scratch, mut lease, directory) = source_alias_fixture();
    let held = source_alias_custody(&lease);
    let moved = scratch.join("moved-during-rmdir");
    let mut calls = 0;
    let error = lease
        .cleanup_with_unlink_for_test(|parent, name, is_directory| {
            calls += 1;
            if is_directory {
                std::fs::rename(&directory, &moved).unwrap();
                std::fs::create_dir(&directory).unwrap();
            }
            let flags = if is_directory {
                rustix::fs::AtFlags::REMOVEDIR
            } else {
                rustix::fs::AtFlags::empty()
            };
            rustix::fs::unlinkat(parent, name, flags).map_err(|error| error.to_string())
        })
        .unwrap_err();
    assert_eq!(calls, 2);
    assert!(error.contains("directory is still linked"));
    assert_eq!(source_alias_custody(&lease), held);
    assert!(moved.is_dir());
    assert!(!directory.exists());
    assert!(lease.cleanup().is_err());
    assert_eq!(source_alias_custody(&lease), held);
    std::fs::remove_dir(&moved).unwrap();
    lease.cleanup().unwrap();
}

#[test]
fn alias_cleanup_retires_an_exact_directory_after_proven_failed_link_creation() {
    let (_scratch, mut lease, directory) = source_alias_fixture_using(|parent, admission| {
        source::Lease::admit_with_creation_for_test(parent, admission, 1, |_, _, _| {
            Err("controlled ENOSPC before any link creation".into())
        })
    });
    assert!(lease.admission_error().unwrap().contains("ENOSPC"));
    let held = source_alias_custody(&lease);
    assert!(held[0].is_some() && held[1].is_none() && held[2].is_some() && held[3].is_some());
    assert!(directory.is_dir());
    lease.cleanup().unwrap();
    assert!(!directory.exists());
    assert!(source_alias_custody(&lease).iter().all(Option::is_none));
}

#[test]
fn alias_cleanup_never_created_attempt_refuses_an_unexpected_leaf() {
    let (_scratch, mut lease, directory) = source_alias_fixture_using(|parent, admission| {
        source::Lease::admit_with_creation_for_test(
            parent,
            admission,
            1,
            |target, directory, name| {
                rustix::fs::symlinkat("/controlled-foreign-leaf", directory, name).unwrap();
                rustix::fs::symlinkat(target, directory, name).map_err(|error| error.to_string())
            },
        )
    });
    assert!(lease.admission_error().is_some());
    let held = source_alias_custody(&lease);
    assert!(lease
        .cleanup()
        .unwrap_err()
        .contains("unexpected alias leaf"));
    assert_eq!(source_alias_custody(&lease), held);
    let leaf = directory.join("approved.txt");
    assert_eq!(
        std::fs::read_link(&leaf).unwrap(),
        std::path::PathBuf::from("/controlled-foreign-leaf")
    );
    std::fs::remove_file(leaf).unwrap();
    lease.cleanup().unwrap();
}

#[test]
fn alias_cleanup_cannot_infer_never_created_from_a_missing_post_success_link_fd() {
    let (_scratch, mut lease, directory) = source_alias_fixture_using(|parent, admission| {
        source::Lease::admit_with_creation_for_test(
            parent,
            admission,
            1,
            |target, directory, name| {
                rustix::fs::symlinkat(target, directory, name).unwrap();
                // Success is real, but identity/open observations lose the leaf.
                rustix::fs::unlinkat(directory, name, rustix::fs::AtFlags::empty()).unwrap();
                Ok(())
            },
        )
    });
    assert!(lease.admission_error().is_some());
    let held = source_alias_custody(&lease);
    assert!(held[0].is_some() && held[1].is_none() && held[2].is_some() && held[3].is_some());
    assert!(lease
        .cleanup()
        .unwrap_err()
        .contains("created source alias is not held"));
    assert_eq!(source_alias_custody(&lease), held);
    assert!(directory.is_dir());
}

fn launch_observer_fixture(
    actor: RequestId,
) -> (seeddesk_app_services::test_support::Directory, Observer) {
    use std::os::unix::fs::PermissionsExt;
    let scratch = seeddesk_app_services::test_support::Directory::new("obex-launch-ledger");
    std::fs::set_permissions(&scratch.path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let parent =
        source::ParentDescriptors::from_current_test_process(File::open(&scratch.path).unwrap())
            .unwrap();
    let observer = Observer {
        parent: Arc::new(parent),
        workers: RunWorkers::default(),
        admissions: VecDeque::new(),
        input: FrameReader::new(File::open("/dev/null").unwrap()),
        output: std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/null")
            .unwrap(),
        actor,
        received: 1,
        outbox: EventOutbox::default(),
        attached: true,
        recovery_only: false,
        admitted_high: 0,
        sources: VecDeque::new(),
        cleanup: VecDeque::new(),
        active: Default::default(),
        receive_requests: Default::default(),
        provider: None,
        provider_scope: None,
        provider_launch: None,
        launch_binding: None,
        launch_failure: None,
        launch_ready: false,
        launch_waiting_cleanup: false,
    };
    (scratch, observer)
}
fn launch_binding() -> ServiceBinding {
    ServiceBinding {
        bus_id: "a".repeat(32),
        owner: state().device.bluez.unique_owner,
    }
}

#[test]
fn exchange_waiters_share_one_actor_launch_and_cannot_replace_its_selected_binding() {
    let (_scratch, mut observer) = launch_observer_fixture(state().request);
    let binding = launch_binding();
    let mut prepared = 0;
    for _ in 0..3 {
        assert!(!observer
            .request_provider_using(&binding, |actor, binding| {
                prepared += 1;
                owned_provider::prepare_exchange(actor, binding)
            })
            .unwrap());
    }
    assert_eq!(prepared, 1);
    assert!(observer.provider_launch.is_some());
    let mut replacement = binding.clone();
    replacement.bus_id = "b".repeat(32);
    assert!(observer
        .request_provider_using(&replacement, |_, _| panic!("must not prepare replacement"))
        .is_err());
    assert_eq!(observer.launch_binding.as_ref(), Some(&binding));
    assert!(!observer.launch_ready);
}

#[test]
fn cancelled_exchange_result_is_not_adopted_before_the_exact_worker_notification() {
    let (_scratch, mut observer) = launch_observer_fixture(state().request);
    observer.request_provider(&launch_binding()).unwrap();
    observer.cancel_provider_launch();
    let attempt = observer.provider_launch.as_mut().unwrap();
    // This exact pre-cancelled native run returns before ANY filesystem or
    // process acquisition. Only its controlled notification is delayed here.
    assert!(attempt.job.run().is_err());
    let (sent, reply) = std::sync::mpsc::channel();
    attempt.reply = Some(reply);
    let mut owner = None;
    assert!(!observer.poll_provider_launch(&mut owner));
    assert!(observer.provider_launch.is_some());
    assert!(owner.is_none());
    assert!(observer.launch_failure.is_none());
    sent.send(Err("controlled cancelled completion".into()))
        .unwrap();
    assert!(observer.poll_provider_launch(&mut owner));
    assert!(observer.provider_launch.is_none());
    assert!(owner.is_none());
    assert!(observer.launch_failure.is_some());
    assert!(!observer.launch_ready);
}

#[test]
fn exchange_completion_without_an_extractable_native_result_retains_the_same_job() {
    let (_scratch, mut observer) = launch_observer_fixture(state().request);
    observer.request_provider(&launch_binding()).unwrap();
    observer.cancel_provider_launch();
    let (sent, reply) = std::sync::mpsc::channel();
    observer.provider_launch.as_mut().unwrap().reply = Some(reply);
    // Simulate notification failure while the sealed job refuses extraction.
    // No native run occurred, and no process/FS acquisition is attempted.
    drop(sent);
    let mut owner = None;
    assert!(observer.poll_provider_launch(&mut owner));
    assert!(observer.provider_launch.is_some());
    assert!(observer.launch_waiting_cleanup);
    assert!(!observer.poll_provider_launch(&mut owner));
    assert!(owner.is_none());
    observer.retry_provider_launch_cleanup();
    assert!(observer.provider_launch.is_some());
    assert!(!observer.launch_waiting_cleanup);
    assert!(observer.provider_launch.as_ref().unwrap().result.is_none());
    // It is still the exact cancelled job: a retry finishes without acquisition.
    let attempt = observer.provider_launch.as_mut().unwrap();
    assert!(attempt.job.run().is_err());
    let (sent, reply) = std::sync::mpsc::channel();
    attempt.reply = Some(reply);
    sent.send(Err("controlled same-job cleanup".into()))
        .unwrap();
    observer.poll_provider_launch(&mut owner);
    assert!(observer.provider_launch.is_none());
}

#[test]
fn failed_exchange_owner_is_retained_even_when_scope_announcement_refuses() {
    let (_scratch, _root, provider, mut data, _directory, _destination) = data_task_fixture();
    let (_observer_scratch, mut observer) = launch_observer_fixture(state().request);
    let mut stale = retained_incoming().1;
    stale.actor = observer.actor;
    observer.provider_scope = Some(stale);
    let actual = provider.diagnostic_identity();
    let mut owner = None;
    observer.adopt_provider_launch_outcome(
        &mut owner,
        owned_provider::LaunchOutcome::Failed {
            owner: Some(provider),
            reason: "controlled launch refusal".into(),
        },
    );
    assert_eq!(
        owner.as_ref().unwrap().diagnostic_identity().scope,
        actual.scope
    );
    assert!(observer.launch_failure.is_some());
    assert!(!observer.launch_ready);
    data.with_settled(|work| work.stage.discard().unwrap())
        .unwrap();
    drop(data);
    owner.as_mut().unwrap().settle().unwrap();
}

#[test]
fn stopped_send_ignores_late_shared_launch_failure_without_another_refusal() {
    let (_source_scratch, lease, _directory) = source_alias_fixture();
    let request = RequestId {
        owner: state().request.owner,
        serial: lease.identity().lease,
    };
    let (_observer_scratch, mut observer) = launch_observer_fixture(request);
    let mut send = ActiveSend::new(QueuedSource {
        request,
        device: state().device,
        binding: launch_binding(),
        lease: HeldSource::new(lease),
    });
    send.command(&mut observer, Action::Stop { transfer: None });
    let serial = observer.outbox.serial;
    observer.launch_failure = Some("late shared launch refusal".into());
    let workers = observer.workers.clone();
    send.step(&mut observer, &mut None, &workers);
    assert_eq!(observer.outbox.serial, serial);
    assert!(matches!(send.result, Some(NativeResult::Cancelled { .. })));
    send.source.lease.cleanup_worker().unwrap();
}
