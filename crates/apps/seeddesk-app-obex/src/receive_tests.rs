//! Pure wire fixtures. No bus, executable, service or radio is started.
use super::*;
use crate::test_harness::{dbus_strings, device_id, provider_id, req};
use seeddesk_app_services::obex_protocol::DirectoryId;

#[derive(Default)]
struct FakeWire {
    serial: u32,
    sent: Vec<Message>,
}
impl Wire for FakeWire {
    fn send(&mut self, mut message: Message) -> Result<u32, String> {
        self.serial += 1;
        message.serial = self.serial;
        self.sent.push(message);
        Ok(self.serial)
    }
}
fn provider() -> ProviderId {
    provider_id(77, ":1.12")
}
fn device() -> DeviceId {
    device_id(provider_id(81, ":1.4"), "AA:BB:CC:DD:EE:FF")
}
fn state() -> State {
    State::new(
        provider(),
        req(70, 1),
        ReceiveConsent {
            id: req(70, 2),
            provider: provider(),
            directory: DirectoryId {
                lease: 1,
                device: 1,
                inode: 2,
            },
        },
        "/private/root".into(),
    )
}
fn callback(member: &str, serial: u32, body: Vec<Value>) -> Message {
    let mut message = Message::call(":1.99", AGENT_PATH, AGENT, member, body);
    message.sender = Some(provider().unique_owner);
    message.serial = serial;
    message
}
fn push(serial: u32) -> Message {
    callback(
        "AuthorizePush",
        serial,
        vec![Value::ObjectPath(
            "/org/bluez/obex/server/session1/transfer1".into(),
        )],
    )
}
fn answer(wire: &FakeWire, body: Vec<Value>) -> Message {
    let mut message = Message::reply_to(wire.sent.last().unwrap());
    message.sender = Some(provider().unique_owner);
    message.body = body;
    message
}
fn registered(now: Instant) -> (State, FakeWire) {
    let mut state = state();
    let mut wire = FakeWire::default();
    state.register(&mut wire, now).unwrap();
    let reply = answer(&wire, Vec::new());
    assert!(matches!(
        state.message(&mut wire, reply, now).unwrap().as_slice(),
        [ReceiveEvent::Registered]
    ));
    (state, wire)
}
fn offered(state: &mut State, wire: &mut FakeWire, serial: u32, now: Instant) -> OfferMetadata {
    assert!(state.message(wire, push(serial), now).unwrap().is_empty());
    let reply = answer(
        wire,
        vec![Value::options([
            (
                "Session".into(),
                Value::ObjectPath("/org/bluez/obex/server/session1".into()),
            ),
            ("Name".into(), Value::Str("received.txt".into())),
        ])],
    );
    assert!(state.message(wire, reply, now).unwrap().is_empty());
    let reply = answer(
        wire,
        vec![Value::options([
            ("Source".into(), Value::Str("11:22:33:44:55:66".into())),
            ("Destination".into(), Value::Str(device().address)),
            ("Root".into(), Value::Str("/private/root".into())),
        ])],
    );
    match state.message(wire, reply, now).unwrap().pop().unwrap() {
        ReceiveEvent::Offer(metadata) => metadata,
        _ => panic!("expected inspected offer"),
    }
}
fn bind(state: &mut State, metadata: &OfferMetadata, now: Instant) -> IncomingOffer {
    state
        .build_offer(
            metadata,
            req(90, metadata.incarnation),
            device(),
            "11:22:33:44:55:66",
            now,
        )
        .unwrap()
}
#[track_caller]
fn assert_rejected(wire: &FakeWire) {
    assert_eq!(
        wire.sent.last().unwrap().error_name.as_deref(),
        Some(REJECTED)
    );
}
#[track_caller]
fn approved(serial: u32, stage_path: &str, now: Instant) -> (State, FakeWire, IncomingOffer) {
    let (mut state, mut wire) = registered(now);
    let metadata = offered(&mut state, &mut wire, serial, now);
    let offer = bind(&mut state, &metadata, now);
    state
        .approve(&mut wire, &offer, stage_path.into(), now)
        .unwrap();
    (state, wire, offer)
}
fn status(serial: u32, value: &str) -> Message {
    let mut message = Message::call(
        "",
        "/org/bluez/obex/server/session1/transfer1",
        PROPERTIES,
        "PropertiesChanged",
        vec![
            Value::Str(TRANSFER.into()),
            Value::options([("Status".into(), Value::Str(value.into()))]),
            dbus_strings(&[]),
        ],
    );
    message.kind = dbus::MESSAGE_TYPE_SIGNAL;
    message.sender = Some(provider().unique_owner);
    message.serial = serial;
    message
}

#[test]
fn authorization_before_registration_ack_is_explicitly_rejected() {
    let now = Instant::now();
    let mut state = state();
    let mut wire = FakeWire::default();
    state.register(&mut wire, now).unwrap();
    state.message(&mut wire, push(41), now).unwrap();
    assert_rejected(&wire);
    assert!(state.pending.is_none());
}

#[test]
fn queries_preserve_original_metadata_and_require_exact_device_and_adapter_binding() {
    let now = Instant::now();
    let (mut state, mut wire) = registered(now);
    let metadata = offered(&mut state, &mut wire, 41, now);
    assert_eq!(metadata.remote_name, "received.txt");
    assert_eq!(metadata.size, None);
    assert_eq!(metadata.authorization_serial, 41);
    let request = RequestId {
        owner: 90,
        serial: 1,
    };
    assert!(state
        .build_offer(&metadata, request, device(), "00:00:00:00:00:00", now)
        .is_err());
    let mut wrong = device();
    wrong.address = "00:00:00:00:00:00".into();
    assert!(state
        .build_offer(&metadata, request, wrong, "11:22:33:44:55:66", now)
        .is_err());
    let mut stale = metadata.clone();
    stale.authorization_serial += 1;
    assert!(state
        .build_offer(&stale, request, device(), "11:22:33:44:55:66", now)
        .is_err());
    let offer = bind(&mut state, &metadata, now);
    assert_eq!(offer.authorization_serial, 41);
    assert_eq!(offer.remote_name, "received.txt");
    assert_eq!(offer.transfer.device, device());
}

#[test]
fn malformed_metadata_and_unknown_sender_cannot_authorize_a_path() {
    let now = Instant::now();
    let (mut state, mut wire) = registered(now);
    let mut call = push(41);
    call.sender = Some(":1.500".into());
    state.message(&mut wire, call, now).unwrap();
    assert_rejected(&wire);
    state.message(&mut wire, push(42), now).unwrap();
    let reply = answer(
        &wire,
        vec![Value::options([
            ("Session".into(), Value::ObjectPath("/wrong/session".into())),
            ("Name".into(), Value::Str("../../outside".into())),
        ])],
    );
    state.message(&mut wire, reply, now).unwrap();
    assert_rejected(&wire);
    assert!(state.pending.is_none());
}

#[test]
fn expired_and_cancelled_authorizations_reply_rejected_not_canceled_or_unknown_method() {
    let now = Instant::now();
    let (mut state, mut wire) = registered(now);
    let metadata = offered(&mut state, &mut wire, 41, now);
    let offer = bind(&mut state, &metadata, now);
    state.expire(&mut wire, now + APPROVAL_BUDGET).unwrap();
    assert_rejected(&wire);
    assert!(state
        .approve(
            &mut wire,
            &offer,
            "/private/root/staging/a/payload".into(),
            now + APPROVAL_BUDGET
        )
        .is_err());
    state
        .message(&mut wire, push(42), now + APPROVAL_BUDGET)
        .unwrap();
    state
        .message(
            &mut wire,
            callback("Cancel", 43, Vec::new()),
            now + APPROVAL_BUDGET,
        )
        .unwrap();
    assert!(wire
        .sent
        .iter()
        .any(|message| message.reply_serial == Some(42)
            && message.error_name.as_deref() == Some(REJECTED)));
    assert!(state.pending.is_none());
}

#[test]
fn exact_active_then_terminal_mints_close_evidence_without_completeness_claim() {
    let now = Instant::now();
    let (mut state, mut wire, offer) = approved(41, "/private/root/staging/a/payload", now);
    assert!(
        state
            .message(&mut wire, status(40, "complete"), now)
            .unwrap()
            .is_empty(),
        "a terminal sent before this authorization cannot close it"
    );
    let mut forged = status(42, "active");
    forged.sender = Some(":1.999".into());
    state.message(&mut wire, forged, now).unwrap();
    assert!(state
        .message(&mut wire, status(41, "complete"), now)
        .unwrap()
        .is_empty());
    state.message(&mut wire, status(42, "active"), now).unwrap();
    let evidence = match state
        .message(&mut wire, status(43, "complete"), now)
        .unwrap()
        .pop()
        .unwrap()
    {
        ReceiveEvent::StreamClosed(evidence) => evidence,
        _ => panic!("expected close evidence"),
    };
    assert!(evidence.matches(state.launch, &offer));
    assert!(!evidence.failed());
    let mut other = offer.clone();
    other.authorization_serial += 1;
    assert!(!evidence.matches(state.launch, &other));
    assert!(state
        .message(&mut wire, status(44, "complete"), now)
        .unwrap()
        .is_empty());
}

#[test]
fn coalesced_terminal_is_fenced_by_authorization_even_across_serial_wrap() {
    for authorization in [14, u32::MAX] {
        for terminal in ["complete", "error"] {
            let now = Instant::now();
            let (mut state, mut wire, offer) =
                approved(authorization, "/private/root/staging/a/payload", now);
            for stale in [
                0,
                authorization,
                authorization.wrapping_sub(1),
                authorization.wrapping_add(1 << 31),
            ] {
                assert!(state
                    .message(&mut wire, status(stale, terminal), now)
                    .unwrap()
                    .is_empty());
                assert!(!state.active.values().next().unwrap().terminal);
            }
            // Real BlueZ can coalesce Active away and invalidate Size when its
            // reset queues this terminal signal with a zero session offset.
            let serial = if authorization == u32::MAX {
                1
            } else {
                authorization + 1
            };
            let mut message = status(serial, terminal);
            message.body[1] = Value::options([
                ("Status".into(), Value::Str(terminal.into())),
                ("Transferred".into(), Value::U64(0)),
            ]);
            message.body[2] = Value::Array {
                element: "s".into(),
                items: vec![Value::Str("Size".into())],
            };
            state.accepting = false;
            let events = state.message(&mut wire, message.clone(), now).unwrap();
            let [ReceiveEvent::Progress { transfer, progress }, ReceiveEvent::StreamClosed(evidence)] =
                events.as_slice()
            else {
                panic!("expected the actual zero counter and exact close evidence");
            };
            assert_eq!(transfer, &offer.transfer);
            assert_eq!(progress.transferred, 0);
            assert_eq!(progress.total, None);
            assert!(evidence.matches(state.launch, &offer));
            assert_eq!(evidence.failed(), terminal == "error");
            assert_eq!(
                wire.sent.last().unwrap().member.as_deref(),
                Some("UnregisterAgent")
            );
            assert!(state.message(&mut wire, message, now).unwrap().is_empty());
            state.consume_closed(evidence);
            assert!(state.active.is_empty());
        }
    }
}

#[test]
fn terminal_session_counter_reset_closes_once_without_revising_progress() {
    for terminal in ["complete", "error"] {
        let now = Instant::now();
        let (mut state, mut wire, offer) = approved(41, "/private/root/staging/a/payload", now);
        let mut serial = 42;
        let mut progress = |status_value: &str, bytes| {
            let mut message = status(serial, status_value);
            serial += 1;
            message.body[1] = Value::options([
                ("Status".into(), Value::Str(status_value.into())),
                ("Transferred".into(), Value::U64(bytes)),
            ]);
            message
        };
        assert!(matches!(
            state.message(&mut wire, progress("active", 619), now).unwrap().as_slice(),
            [ReceiveEvent::Progress { transfer, progress }]
                if transfer == &offer.transfer && progress.transferred == 619
        ));
        // Only the observed terminal reset is exempt. Active zero and other
        // decreasing terminal values still retire the native stream on error.
        for invalid in [progress("active", 0), progress(terminal, 618)] {
            assert!(state.message(&mut wire, invalid, now).is_err());
            assert!(!state.active.values().next().unwrap().terminal);
            assert_eq!(
                state.active.values().next().unwrap().progress.transferred,
                619
            );
        }
        let mut forged = progress(terminal, 0);
        forged.sender = Some(":1.999".into());
        assert!(state.message(&mut wire, forged, now).unwrap().is_empty());
        let events = state
            .message(&mut wire, progress(terminal, 0), now)
            .unwrap();
        let [ReceiveEvent::StreamClosed(evidence)] = events.as_slice() else {
            panic!("expected only exact close evidence, not revised progress");
        };
        assert!(evidence.matches(state.launch, &offer));
        assert_eq!(evidence.failed(), terminal == "error");
        for late in [progress(terminal, 0), progress("active", 700)] {
            assert!(state.message(&mut wire, late, now).unwrap().is_empty());
        }
        assert_eq!(
            state.active.values().next().unwrap().progress.transferred,
            619
        );
        state.consume_closed(evidence);
        assert!(state.active.is_empty());
    }
}

#[test]
fn consuming_old_close_preserves_a_new_authorization_at_the_same_server_path() {
    let now = Instant::now();
    let (mut state, mut wire, old_offer) = approved(41, "/private/root/staging/old/payload", now);
    state.message(&mut wire, status(42, "active"), now).unwrap();
    let old_closed = match state
        .message(&mut wire, status(43, "complete"), now)
        .unwrap()
        .pop()
        .unwrap()
    {
        ReceiveEvent::StreamClosed(evidence) => evidence,
        _ => panic!("expected old close evidence"),
    };
    let new_metadata = offered(&mut state, &mut wire, 51, now);
    let new_offer = bind(&mut state, &new_metadata, now);
    assert_eq!(
        old_offer.transfer.transfer_path,
        new_offer.transfer.transfer_path
    );
    assert_ne!(old_offer.transfer, new_offer.transfer);
    state
        .approve(
            &mut wire,
            &new_offer,
            "/private/root/staging/new/payload".into(),
            now,
        )
        .unwrap();
    state.consume_closed(&old_closed);
    assert_eq!(state.active.values().next().unwrap().offer, new_offer);
    assert!(state
        .message(&mut wire, status(43, "complete"), now)
        .unwrap()
        .is_empty());
    assert!(!state.active.values().next().unwrap().terminal);
    let mut progress = status(52, "active");
    progress.body[1] = Value::options([
        ("Status".into(), Value::Str("active".into())),
        ("Transferred".into(), Value::U64(7)),
    ]);
    assert!(matches!(
        state.message(&mut wire, progress, now).unwrap().as_slice(),
        [ReceiveEvent::Progress { transfer, progress }]
            if transfer == &new_offer.transfer && progress.transferred == 7
    ));
    let new_closed = match state
        .message(&mut wire, status(53, "complete"), now)
        .unwrap()
        .pop()
        .unwrap()
    {
        ReceiveEvent::StreamClosed(evidence) => evidence,
        _ => panic!("expected new close evidence"),
    };
    assert!(new_closed.matches(state.launch, &new_offer));
    state.consume_closed(&old_closed);
    assert_eq!(state.active.len(), 1);
    state.consume_closed(&new_closed);
    assert!(state.active.is_empty());
}

#[test]
fn receive_mode_off_rejects_new_requests_but_keeps_agent_until_active_stage_closes() {
    let now = Instant::now();
    let (mut state, mut wire, _offer) = approved(41, "/private/root/staging/a/payload", now);
    state.accepting = false;
    state.maybe_unregister(&mut wire, now).unwrap();
    assert!(!state.unregistering);
    state.message(&mut wire, push(42), now).unwrap();
    assert_rejected(&wire);
    state.message(&mut wire, status(42, "active"), now).unwrap();
    state.message(&mut wire, status(43, "error"), now).unwrap();
    assert!(state.unregistering);
    assert_eq!(
        wire.sent.last().unwrap().member.as_deref(),
        Some("UnregisterAgent")
    );
}

#[test]
fn registration_has_a_control_deadline_and_source_paths_and_duplicate_properties_fail_closed() {
    let now = Instant::now();
    let mut state = state();
    let mut wire = FakeWire::default();
    state.register(&mut wire, now).unwrap();
    assert!(state.expire(&mut wire, now + BUDGET).is_err());
    for path in [
        "/org/bluez/obex/server/session1/transfer1/extra",
        "/org/bluez/obex/client/session1/transfer1",
        "/org/bluez/obex/server/session/transfer1",
    ] {
        assert!(session_of(path).is_none());
    }
    let repeated = Value::options([
        ("Name".into(), Value::Str("a".into())),
        ("Name".into(), Value::Str("b".into())),
    ]);
    assert!(properties(&repeated).is_err());
}

#[test]
fn asynchronous_subscriptions_and_owner_receipts_precede_registration() {
    let now = Instant::now();
    let mut state = state();
    let mut wire = FakeWire::default();
    state.subscribe(&mut wire, now).unwrap();
    assert_eq!(
        wire.sent.last().unwrap().member.as_deref(),
        Some("AddMatch")
    );
    // A same-serial reply from the provider cannot consume a bus-owned query.
    let forged = answer(&wire, Vec::new());
    state.message(&mut wire, forged, now).unwrap();
    assert_eq!(state.queries.len(), 1);
    for expected in ["AddMatch", "GetNameOwner", "RegisterAgent"] {
        let mut reply = Message::reply_to(wire.sent.last().unwrap());
        reply.sender = Some("org.freedesktop.DBus".into());
        if expected == "RegisterAgent" {
            reply.body.push(Value::Str(provider().unique_owner));
        }
        state.message(&mut wire, reply, now).unwrap();
        assert_eq!(wire.sent.last().unwrap().member.as_deref(), Some(expected));
        assert!(!state.registered);
    }
    state.message(&mut wire, push(601), now).unwrap();
    assert_rejected(&wire);
    let serial = state
        .queries
        .iter()
        .find_map(|(serial, query)| matches!(query, Query::Register).then_some(*serial))
        .unwrap();
    let mut registered = Message::reply_to(
        wire.sent
            .iter()
            .find(|message| message.serial == serial)
            .unwrap(),
    );
    registered.sender = Some(provider().unique_owner);
    assert!(matches!(
        state
            .message(&mut wire, registered, now)
            .unwrap()
            .as_slice(),
        [ReceiveEvent::Registered]
    ));
}

#[test]
fn output_backpressure_retains_original_callbacks_and_emits_each_reply_once() {
    struct Backpressured {
        wire: FakeWire,
        queued: bool,
    }
    impl Wire for Backpressured {
        fn send(&mut self, message: Message) -> Result<u32, String> {
            assert!(
                !self.queued,
                "dispatch must stop while a response remains queued"
            );
            let serial = self.wire.send(message)?;
            self.queued = true;
            Ok(serial)
        }
        fn wants_write(&self) -> bool {
            self.queued
        }
    }
    let now = Instant::now();
    let mut state = state();
    let mut wire = Backpressured {
        wire: FakeWire::default(),
        queued: true,
    };
    let mut incoming = VecDeque::from([push(701), push(702)]);
    assert!(dispatch_ready(&mut state, &mut wire, &mut incoming, now)
        .unwrap()
        .is_empty());
    assert_eq!(incoming.len(), 2);
    assert!(wire.wire.sent.is_empty());
    wire.queued = false;
    dispatch_ready(&mut state, &mut wire, &mut incoming, now).unwrap();
    assert_eq!(incoming.len(), 1);
    assert_eq!(wire.wire.sent[0].reply_serial, Some(701));
    dispatch_ready(&mut state, &mut wire, &mut incoming, now).unwrap();
    assert_eq!(incoming.len(), 1);
    assert_eq!(wire.wire.sent.len(), 1);
    wire.queued = false;
    dispatch_ready(&mut state, &mut wire, &mut incoming, now).unwrap();
    assert!(incoming.is_empty());
    assert_eq!(wire.wire.sent.len(), 2);
    assert_eq!(wire.wire.sent[1].reply_serial, Some(702));
    assert!(wire
        .wire
        .sent
        .iter()
        .all(|reply| reply.error_name.as_deref() == Some(REJECTED)));
}

#[test]
fn stopped_subscription_never_registers_after_a_late_owner_receipt() {
    let now = Instant::now();
    let mut state = state();
    let mut wire = FakeWire::default();
    state.subscribe(&mut wire, now).unwrap();
    for _ in 0..2 {
        let mut reply = Message::reply_to(wire.sent.last().unwrap());
        reply.sender = Some("org.freedesktop.DBus".into());
        state.message(&mut wire, reply, now).unwrap();
    }
    state.accepting = false;
    let mut owner = Message::reply_to(wire.sent.last().unwrap());
    owner.sender = Some("org.freedesktop.DBus".into());
    owner.body.push(Value::Str(provider().unique_owner));
    state.message(&mut wire, owner, now).unwrap();
    assert!(!state.registering && !state.registered);
    assert!(state.queries.is_empty());
    assert!(!wire
        .sent
        .iter()
        .any(|message| message.member.as_deref() == Some("RegisterAgent")));
}

#[test]
fn no_reply_authorization_is_never_admitted_or_given_a_filename() {
    let now = Instant::now();
    let (mut state, mut wire) = registered(now);
    let before = wire.sent.len();
    let incarnation = state.incarnation;
    let mut notification = push(801);
    notification.flags |= 1;
    assert!(!notification.expects_reply());
    assert!(state
        .message(&mut wire, notification, now)
        .unwrap()
        .is_empty());
    assert!(state.pending.is_none());
    assert_eq!(state.incarnation, incarnation);
    assert_eq!(wire.sent.len(), before);
    // An ordinary declined call still receives the exact Rejected error.
    state.accepting = false;
    state.message(&mut wire, push(802), now).unwrap();
    assert_rejected(&wire);
    assert_eq!(wire.sent.last().unwrap().reply_serial, Some(802));
}

#[test]
fn revoking_exact_unsent_grant_preserves_stage_correlations_and_other_queries() {
    let now = Instant::now();
    let (mut state, wire, offer) = approved(811, "/private/root/staging/exact/payload", now);
    let grant = wire.sent.last().unwrap().serial;
    state.queries.insert(grant + 1, Query::Unregister);
    state.queries.insert(grant + 2, Query::Owner);
    state.revoke_unsent(&[grant, grant + 1]);
    let active = state.active.get(&offer.transfer.transfer_path).unwrap();
    assert!(active.grant_revoked_unsent);
    assert_eq!(active.offer, offer);
    assert!(!state.queries.contains_key(&(grant + 1)));
    assert!(matches!(
        state.queries.get(&(grant + 2)),
        Some(Query::Owner)
    ));
    // A partly written front supplies no retractable serial receipt. Lack of
    // an ACK is never used to erase active data or invent never-granted proof.
    state.revoke_unsent(&[]);
    assert_eq!(state.active.len(), 1);
}

struct StageFixture {
    _scratch: seeddesk_app_services::test_support::Directory,
    root: std::fs::File,
    provider: Option<OwnedProvider>,
}
impl StageFixture {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let scratch = seeddesk_app_services::test_support::Directory::new("obex-close-ledger");
        let base = scratch.join("private");
        std::fs::create_dir(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
        let spec =
            super::super::owned_provider::LaunchSpec::prepare(&base, state().launch).unwrap();
        let mut owner = OwnedProvider::new(spec);
        owner.observe_owner(provider()).unwrap();
        let root = std::fs::File::open(owner.receive_root()).unwrap();
        Self {
            _scratch: scratch,
            root,
            provider: Some(owner),
        }
    }
    fn owner(&self) -> &OwnedProvider {
        self.provider.as_ref().unwrap()
    }
    fn stage(&self, offer: &IncomingOffer, bytes: &[u8]) -> ReceiveStage {
        let stage = self
            .owner()
            .stage(
                offer,
                &Destination {
                    directory: state().consent.directory,
                    name: "approved.txt".into(),
                },
            )
            .unwrap();
        use std::io::Write;
        // The provider fills the already held reservation. Replacing this
        // inode would test a foreign-file refusal instead of stream closure.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(stage.provider_path())
            .unwrap();
        file.set_len(0).unwrap();
        file.write_all(bytes).unwrap();
        stage
    }
}
impl Drop for StageFixture {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        if let Some(mut owner) = self.provider.take() {
            let _ = owner.settle();
            drop(owner);
            seeddesk_app_services::owned_work::finish_retirements_for_test();
        }
        let _ = self
            .root
            .set_permissions(std::fs::Permissions::from_mode(0o700));
    }
}

#[test]
fn close_job_acceptance_retires_only_old_stage_and_preserves_new_path_incarnation() {
    let fixture = StageFixture::new();
    let now = Instant::now();
    let (mut state, mut wire) = registered(now);
    let mut ledger = StageLedger::default();
    let metadata = offered(&mut state, &mut wire, 901, now);
    let old = bind(&mut state, &metadata, now);
    ledger.entries.insert(
        old.transfer.clone(),
        StageSlot::Open(Box::new(fixture.stage(&old, b"old"))),
    );
    state
        .approve(
            &mut wire,
            &old,
            "/private/root/staging/old/payload".into(),
            now,
        )
        .unwrap();
    state
        .message(&mut wire, status(902, "active"), now)
        .unwrap();
    let old_events = state
        .message(&mut wire, status(903, "complete"), now)
        .unwrap();
    let evidence = old_events
        .iter()
        .find_map(|event| match event {
            ReceiveEvent::StreamClosed(evidence) => Some(evidence.clone()),
            _ => None,
        })
        .unwrap();
    let close = ledger.prepare_terminal(fixture.owner(), &evidence).unwrap();
    assert!(matches!(
        ledger.entries.get(&old.transfer),
        Some(StageSlot::Closing(_))
    ));
    assert!(ledger.accept(fixture.owner(), &close).is_err());
    close.run().unwrap();
    assert_eq!(
        close.status(),
        super::super::owned_provider::NativeWorkStatus::Ready
    );
    // Install the next authorization at the same server pathname before the
    // actor accepts the old worker's result. Distinct transfer incarnation
    // and actual original-stage custody must both survive this ordering.
    let metadata = offered(&mut state, &mut wire, 911, now);
    let new = state
        .build_offer(
            &metadata,
            RequestId {
                owner: 90,
                serial: 2,
            },
            device(),
            "11:22:33:44:55:66",
            now,
        )
        .unwrap();
    ledger.entries.insert(
        new.transfer.clone(),
        StageSlot::Open(Box::new(fixture.stage(&new, b"new data"))),
    );
    state
        .approve(
            &mut wire,
            &new,
            "/private/root/staging/new/payload".into(),
            now,
        )
        .unwrap();
    let mut closed_old = ledger.accept(fixture.owner(), &close).unwrap();
    state.consume_offer(closed_old.offer());
    assert_eq!(closed_old.bytes, 3);
    assert!(matches!(
        ledger.entries.get(&new.transfer),
        Some(StageSlot::Open(_))
    ));
    assert_eq!(
        state.active.get(&new.transfer.transfer_path).unwrap().offer,
        new
    );
    // The new push's Active property may coalesce into its terminal update.
    let events = state
        .message(&mut wire, status(913, "complete"), now)
        .unwrap();
    let evidence = events
        .iter()
        .find_map(|event| match event {
            ReceiveEvent::StreamClosed(evidence) => Some(evidence.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(evidence.transfer(), &new.transfer);
    let close_new = ledger.prepare_terminal(fixture.owner(), &evidence).unwrap();
    close_new.run().unwrap();
    let mut closed_new = ledger.accept(fixture.owner(), &close_new).unwrap();
    state.consume_offer(closed_new.offer());
    assert_eq!(closed_new.bytes, 8);
    assert!(ledger.entries.is_empty());
    assert!(state.active.is_empty());
    closed_old.discard().unwrap();
    closed_new.discard().unwrap();
}
