use super::*;
use crate::test_harness::{device_id, provider_id, req};

fn id(serial: u64) -> RequestId {
    req(7, serial)
}
fn provider() -> ProviderId {
    provider_id(1, ":1.42")
}
fn scope() -> helper::ProviderScope {
    // A controlled observation from the fake native actor, never authority
    // reconstructed from a persisted recovery row.
    helper::ProviderScope {
        actor: id(1),
        provider: provider(),
        device: 4,
        inode: 100,
    }
}
fn device() -> DeviceId {
    device_id(provider_id(1, ":1.3"), "AA:BB:CC:DD:EE:FF")
}
fn new_actor(request: RequestId) -> Actor {
    Actor {
        request,
        serial: 0,
        provider: None,
        cleanup_error: None,
        settlement: None,
        scope: None,
    }
}
fn selection() -> SelectionReceipt {
    // A model-only receipt is a fact fixture, never a file capability.
    serde_json::from_value(serde_json::json!({ "path": b"/chosen/file".as_slice(),
        "device": 2, "inode": 44, "kind": "file" }))
    .unwrap()
}
fn admission() -> source::Admission {
    source::Admission {
        selection: selection(),
        descriptor: 12,
        display_name: "chosen.txt".into(),
    }
}

fn source() -> SourceId {
    SourceId {
        lease: 1,
        device: 2,
        inode: 44,
        display_name: "chosen.txt".into(),
        size: Some(10),
    }
}
fn transfer() -> TransferId {
    TransferId {
        request: id(1),
        provider: provider(),
        device: device(),
        session_path: "/org/bluez/obex/session0".into(),
        transfer_path: "/org/bluez/obex/session0/transfer0".into(),
        incarnation: 1,
    }
}
fn engine() -> Engine {
    let mut engine = Engine::new(domain::Support {
        send_unavailable: None,
        receive_unavailable: Some("receive fixture unavailable".into()),
    });
    engine.model.reserve_request(id(1)).unwrap();
    engine.add(id(1), device(), admission());
    engine.actor = Some(new_actor(id(1)));
    engine
}
fn event(engine: &Engine, detail: helper::Detail) -> helper::Event {
    helper::Event {
        version: 1,
        request: id(1),
        serial: engine.actor.as_ref().unwrap().serial + 1,
        detail,
    }
}
fn deliver(
    engine: &mut Engine,
    detail: helper::Detail,
) -> Result<Vec<(RequestId, helper::Action)>, String> {
    let event = event(engine, detail);
    engine.event(event)
}
fn admitted(engine: &mut Engine) {
    assert!(deliver(
        engine,
        helper::Detail::Admitted {
            source: source(),
            send_unavailable: String::new(),
            receive_unavailable: "unavailable".into()
        }
    )
    .unwrap()
    .is_empty());
}
fn starting() -> Engine {
    let mut engine = engine();
    admitted(&mut engine);
    deliver(&mut engine, helper::Detail::ProviderScope(scope())).unwrap();
    let commands = deliver(&mut engine, helper::Detail::Provider(provider())).unwrap();
    assert!(
        matches!(&commands[..], [(request, helper::Action::Begin { provider: p, source: s })]
        if *request == id(1) && *p == provider() && *s == source())
    );
    engine
}
fn bound() -> Engine {
    let mut engine = starting();
    deliver(&mut engine, helper::Detail::Bound(transfer())).unwrap();
    engine
}
fn reported() -> helper::NativeResult {
    helper::NativeResult::Complete {
        advertised_size: 10,
        observed_transferred: 4,
    }
}
fn file_finished() -> Engine {
    let mut engine = bound();
    deliver(&mut engine, helper::Detail::Settling(reported())).unwrap();
    deliver(&mut engine, helper::Detail::Finished(reported())).unwrap();
    engine
}
fn settlement(provider: Option<ProviderId>) -> ProviderSettlement {
    ProviderSettlement {
        actor: id(1),
        provider,
        profile: protocol::ProfileFinalization::Unconfirmed {
            reason: "No public unregister acknowledgement is available.".into(),
        },
    }
}
fn finished() -> Engine {
    let mut engine = file_finished();
    deliver(
        &mut engine,
        helper::Detail::ProviderSettled(settlement(Some(provider()))),
    )
    .unwrap();
    engine
}

fn directory_selection() -> SelectionReceipt {
    serde_json::from_value(serde_json::json!({ "path": b"/chosen/directory".as_slice(),
        "device": 3, "inode": 55, "kind": "directory" }))
    .unwrap()
}
fn directory() -> DirectoryId {
    DirectoryId {
        lease: 1,
        device: 3,
        inode: 55,
    }
}
fn consent() -> ReceiveConsent {
    ReceiveConsent {
        id: id(1),
        provider: provider(),
        directory: directory(),
    }
}
fn incoming_id() -> RequestId {
    req(71, 1)
}
fn deliver_data_with(
    engine: &mut Engine,
    data: protocol::ReceivedData,
    provider_failed: bool,
) -> Result<Vec<(RequestId, helper::Action)>, String> {
    receive_deliver(
        engine,
        incoming_id(),
        helper::ReceiveDetail::Data {
            transfer: offer().transfer,
            data,
            provider_failed,
        },
    )
}
fn deliver_data(
    engine: &mut Engine,
    data: protocol::ReceivedData,
) -> Result<Vec<(RequestId, helper::Action)>, String> {
    deliver_data_with(engine, data, false)
}
fn deliver_data_after_failure(
    engine: &mut Engine,
    data: protocol::ReceivedData,
) -> Result<Vec<(RequestId, helper::Action)>, String> {
    deliver_data_with(engine, data, true)
}
fn deliver_cleanup_with(
    engine: &mut Engine,
    attempt: u64,
    retained: bool,
    result: Result<(), String>,
) -> Result<Vec<(RequestId, helper::Action)>, String> {
    receive_deliver(
        engine,
        incoming_id(),
        helper::ReceiveDetail::Cleanup {
            transfer: offer().transfer,
            attempt,
            retained,
            result,
        },
    )
}
fn deliver_cleanup_retained(
    engine: &mut Engine,
    attempt: u64,
    result: Result<(), String>,
) -> Result<Vec<(RequestId, helper::Action)>, String> {
    deliver_cleanup_with(engine, attempt, true, result)
}
fn deliver_cleanup_discarded(
    engine: &mut Engine,
    attempt: u64,
    result: Result<(), String>,
) -> Result<Vec<(RequestId, helper::Action)>, String> {
    deliver_cleanup_with(engine, attempt, false, result)
}
fn deliver_ended(
    engine: &mut Engine,
    result: Result<(), String>,
) -> Result<Vec<(RequestId, helper::Action)>, String> {
    receive_deliver(
        engine,
        id(1),
        helper::ReceiveDetail::Ended {
            consent: id(1),
            result,
        },
    )
}
fn offer() -> IncomingOffer {
    let mut identity = transfer();
    identity.request = incoming_id();
    IncomingOffer {
        transfer: identity,
        authorization_serial: 29,
        consent: id(1),
        remote_name: "incoming.txt".into(),
        size: Some(10),
    }
}
fn destination() -> Destination {
    Destination {
        directory: directory(),
        name: "approved.txt".into(),
    }
}
fn data(confirmed: bool) -> protocol::ReceivedData {
    protocol::ReceivedData {
        stage: protocol::StageId {
            lease: 1,
            device: 8,
            inode: 99,
            bytes: 10,
        },
        completeness: if confirmed {
            protocol::Completeness::Confirmed
        } else {
            protocol::Completeness::Unconfirmed {
                reason: "The provider supplied no final completeness evidence.".into(),
            }
        },
    }
}
fn receive_engine() -> Engine {
    let mut engine = Engine::new(domain::Support {
        send_unavailable: None,
        receive_unavailable: None,
    });
    engine.model.reserve_request(id(1)).unwrap();
    engine.actor = Some(new_actor(id(1)));
    engine.add_receive(id(1), directory_selection(), device().bluez, 71);
    engine
}
fn receive_deliver(
    engine: &mut Engine,
    request: RequestId,
    detail: helper::ReceiveDetail,
) -> Result<Vec<(RequestId, helper::Action)>, String> {
    let serial = engine.actor.as_ref().unwrap().serial + 1;
    engine.event(helper::Event {
        version: 1,
        request,
        serial,
        detail: helper::Detail::Receive(detail),
    })
}
fn prepared_receive() -> Engine {
    let mut engine = receive_engine();
    receive_deliver(
        &mut engine,
        id(1),
        helper::ReceiveDetail::DirectoryAcquired {
            directory: directory(),
        },
    )
    .unwrap();
    deliver(&mut engine, helper::Detail::ProviderScope(scope())).unwrap();
    let commands = receive_deliver(
        &mut engine,
        id(1),
        helper::ReceiveDetail::Prepared {
            provider: provider(),
            bluez: device().bluez,
            directory: directory(),
            incoming_owner: 71,
        },
    )
    .unwrap();
    assert!(
        matches!(&commands[..], [(request, helper::Action::Receive(helper::ReceiveAction::Begin { consent: actual }))] if *request == id(1) && *actual == consent())
    );
    engine
}

fn deliver_for(
    engine: &mut Engine,
    request: RequestId,
    detail: helper::Detail,
) -> Result<Vec<(RequestId, helper::Action)>, String> {
    let serial = engine.actor.as_ref().unwrap().serial + 1;
    engine.event(helper::Event {
        version: 1,
        request,
        serial,
        detail,
    })
}

fn source_ready(engine: &mut Engine, request: RequestId) {
    let mut chosen = source();
    chosen.lease = request.serial;
    deliver_for(
        engine,
        request,
        helper::Detail::Admitted {
            source: chosen.clone(),
            send_unavailable: String::new(),
            receive_unavailable: String::new(),
        },
    )
    .unwrap();
    let actions = deliver_for(engine, request, helper::Detail::Provider(provider())).unwrap();
    assert!(
        matches!(&actions[..], [(actual, helper::Action::Begin { source, .. })]
        if *actual == request && *source == chosen)
    );
}

fn directory_ready(engine: &mut Engine, request: RequestId) {
    let mut chosen = directory();
    chosen.lease = request.serial;
    receive_deliver(
        engine,
        request,
        helper::ReceiveDetail::DirectoryAcquired {
            directory: chosen.clone(),
        },
    )
    .unwrap();
    let actions = receive_deliver(
        engine,
        request,
        helper::ReceiveDetail::Prepared {
            provider: provider(),
            bluez: device().bluez,
            directory: chosen.clone(),
            incoming_owner: 71,
        },
    )
    .unwrap();
    assert!(
        matches!(&actions[..], [(actual, helper::Action::Receive(helper::ReceiveAction::Begin { consent }))]
        if *actual == request && consent.id == request && consent.directory == chosen)
    );
}

#[test]
fn later_source_or_directory_readiness_does_not_invalidate_an_earlier_reserved_choice() {
    for later_receive in [false, true] {
        let mut engine = if later_receive {
            engine()
        } else {
            receive_engine()
        };
        engine.support.receive_unavailable = None;
        // Support is a fake capability fixture; IPC flags never change it.
        if later_receive {
            engine.model = domain::Model::for_transport(engine.support.clone());
            engine.model.reserve_request(id(1)).unwrap();
        }
        engine.model.reserve_request(id(2)).unwrap();
        if later_receive {
            engine.add_receive(id(2), directory_selection(), device().bluez, 71);
        } else {
            engine.add(id(2), device(), admission());
        }
        deliver(&mut engine, helper::Detail::ProviderScope(scope())).unwrap();
        if later_receive {
            directory_ready(&mut engine, id(2));
            assert!(!engine.files[&id(1)].domain_admitted);
            source_ready(&mut engine, id(1));
        } else {
            source_ready(&mut engine, id(2));
            assert!(!engine.receiving[&id(1)].domain_admitted);
            directory_ready(&mut engine, id(1));
        }
        let send = if later_receive { id(1) } else { id(2) };
        let receive = if later_receive { id(2) } else { id(1) };
        assert!(engine.files[&send].domain_admitted);
        assert!(engine.receiving[&receive].domain_admitted);
        assert_eq!(engine.model.snapshot().transfers[0].request, send);
        for request in [id(1), id(2)] {
            assert!(!engine.model.retire_request_reservation(request));
            assert_eq!(
                engine.model.reserve_request(request),
                Err(domain::Refusal::DuplicateRequest)
            );
        }
        assert!(deliver_for(&mut engine, send, helper::Detail::Provider(provider())).is_err());
        let directory = engine.receiving[&receive].directory.clone().unwrap();
        assert!(receive_deliver(
            &mut engine,
            receive,
            helper::ReceiveDetail::Prepared {
                provider: provider(),
                bluez: device().bluez,
                directory,
                incoming_owner: 71,
            }
        )
        .is_err());
    }
}

#[test]
fn abandoned_reservations_never_release_native_resources_or_become_reusable() {
    for failure in [0, 1, 2] {
        let mut engine = engine();
        engine.model.reserve_request(id(2)).unwrap();
        engine.add_receive(id(2), directory_selection(), device().bluez, 71);
        match failure {
            0 => {
                deliver(
                    &mut engine,
                    helper::Detail::Finished(helper::NativeResult::Failed {
                        transferred: 0,
                        reason: Failure::Refused,
                    }),
                )
                .unwrap();
                engine.receive_end(id(2)).unwrap();
                assert!(engine.actor.is_some());
                assert!(!engine.receiving[&id(2)].ended);
            }
            1 => {
                engine.connection_failed("controlled lost IPC before admission");
                assert!(engine.actor.is_some());
                assert!(!engine.owned_work_finished());
            }
            _ => {
                engine.lost("controlled exact helper reap before admission");
                assert!(engine.actor.is_none());
            }
        }
        assert!(engine.model.snapshot().transfers.is_empty());
        assert!(engine.model.snapshot().provider_settlements.is_empty());
        for request in [id(1), id(2)] {
            assert!(!engine.model.retire_request_reservation(request));
            assert_eq!(
                engine.model.reserve_request(request),
                Err(domain::Refusal::DuplicateRequest)
            );
        }
    }
}

#[test]
fn cancellation_during_metadata_work_stays_visible_before_descriptor_publication() {
    let state = shared(engine());
    let mut controller = Controller::new(7, RunWorkers::default()).unwrap();
    controller.shared = Arc::clone(&state);
    {
        let mut shared = lock(&state);
        shared.engine.model.reserve_request(id(2)).unwrap();
        shared.engine.preparing.insert(
            id(2),
            Pending {
                request: id(2),
                device: device(),
                display_name: "second.txt".into(),
                source_pinned: false,
                problem: None,
            },
        );
        assert!(!preparation_stopped(&mut shared, id(2)));
    }
    // Controlled handoff while verification is in progress; no clocks or I/O.
    controller
        .request(Request::StopStarting { request: id(2) })
        .unwrap();
    let mut shared = lock(&state);
    assert!(preparation_stopped(&mut shared, id(2)));
    assert!(!shared.engine.model.retire_request_reservation(id(2)));
    assert!(!shared.engine.files.contains_key(&id(2)));
    shared.engine.retire_preparation(id(2));
    assert!(!shared.engine.preparing.contains_key(&id(2)));
    drop(shared);
}

#[test]
fn close_and_worker_unwind_retire_unpublished_choices_without_reopening_their_ids() {
    for unwind in [false, true] {
        let mut engine = engine();
        engine.model.reserve_request(id(2)).unwrap();
        engine.model.reserve_request(id(3)).unwrap();
        engine.preparing.insert(
            id(2),
            Pending {
                request: id(2),
                device: device(),
                display_name: "second.txt".into(),
                source_pinned: false,
                problem: None,
            },
        );
        engine.preparing_receive.insert(
            id(3),
            PendingReceive {
                request: id(3),
                bluez: device().bluez,
                incoming_owner: 71,
                directory: None,
                problem: None,
            },
        );
        let state = shared(engine);
        if unwind {
            drop(WorkerLife {
                shared: Arc::clone(&state),
                armed: true,
            });
        } else {
            lock(&state).engine.stop_all().unwrap();
        }
        let mut shared = lock(&state);
        assert!(shared.engine.preparing.is_empty());
        assert!(shared.engine.preparing_receive.is_empty());
        for request in [id(2), id(3)] {
            assert!(!shared.engine.model.retire_request_reservation(request));
            assert_eq!(
                shared.engine.model.reserve_request(request),
                Err(domain::Refusal::DuplicateRequest)
            );
        }
    }
}

#[test]
fn controller_reserves_send_and_receive_in_intent_order_before_any_helper_admission() {
    use seeddesk_app_services::file_question::SelectedFiles;
    let (fixture, mut choices) = metadata_choices(1);
    let Intent::Selected(chosen) = choices.pop_front().unwrap() else {
        unreachable!()
    };
    let selected_directory =
        SelectedFiles::capture(&[fixture.join("")], SelectionKind::Directory, 0).unwrap();
    let (directory, held_directory) = selected_directory.into_opened().pop().unwrap();
    let mut controller = Controller::new(7, RunWorkers::default()).unwrap();
    // A controlled mailbox stands for an already retained worker. No thread,
    // helper or native provider is launched by this fixture.
    controller.shared = shared(Engine::on_request());
    assert_eq!(
        controller
            .send_selected(
                chosen.device,
                chosen.binding,
                chosen.selection,
                chosen.file,
                chosen.name
            )
            .unwrap(),
        id(1)
    );
    assert_eq!(
        controller
            .receive_selected(
                device().bluez.clone(),
                ServiceBinding {
                    bus_id: "a".repeat(32),
                    owner: device().bluez.unique_owner,
                },
                directory,
                held_directory,
                71
            )
            .unwrap(),
        id(2)
    );
    let mut shared = lock(&controller.shared);
    assert!(shared.engine.files.is_empty());
    assert!(shared.engine.receiving.is_empty());
    assert!(shared.engine.model.snapshot().transfers.is_empty());
    assert!(!shared.engine.model.has_native_work());
    assert_eq!(shared.queue.len(), 2);
    for request in [id(1), id(2)] {
        assert!(shared.engine.model.retire_request_reservation(request));
        assert_eq!(
            shared.engine.model.reserve_request(request),
            Err(domain::Refusal::DuplicateRequest)
        );
    }
    drop(shared);
}

#[test]
fn recovery_controls_require_actual_native_custody() {
    let mut controller = Controller::new(7, RunWorkers::default()).unwrap();
    assert!(controller
        .request(Request::Recovery(recovered::Request::Scan { id: id(1) }))
        .is_err());
    assert!(controller
        .discard_recovered(recovered_entry(1, true).id)
        .is_err());
    assert!(!controller.busy());
    let mut engine = Engine::on_request();
    assert!(engine
        .request(Request::Recovery(recovered::Request::Scan { id: id(2) }))
        .is_err());
    assert!(engine.model.snapshot().recovered.scans.is_empty());
    assert!(!engine.model.has_native_work());
    assert!(engine
        .effects(vec![domain::Effect::Recovery(recovered::Effect::Scan {
            scan: id(2)
        })])
        .is_err());
}

// Controlled native facts only. These fixtures never reopen saved paths,
// restore old bus authority, or execute a helper/provider subprocess.
fn recovery_engine() -> Engine {
    let mut engine = Engine::new(domain::Support {
        send_unavailable: None,
        receive_unavailable: None,
    });
    engine.model.reserve_request(id(1)).unwrap();
    engine.pending_scan = Some(id(1));
    engine.begin_recovery(id(1)).unwrap();
    engine
}

fn recovered_entry(serial: u64, closed: bool) -> recovered::Entry {
    let mut data = data(false);
    data.stage.lease = serial;
    data.stage.inode += serial;
    recovered::Entry {
        id: recovered::Id {
            scan: id(1),
            serial,
        },
        record: protocol::RecoveryId {
            launch: RequestId {
                owner: 88,
                serial: 9,
            },
            scope_device: 4,
            scope_inode: 123,
            record: format!("row-{serial}.json"),
            payload_device: data.stage.device,
            payload_inode: data.stage.inode,
            bytes: data.stage.bytes,
        },
        origin: offer(),
        historical_destination: destination(),
        data: if closed {
            recovered::Data::Closed(data)
        } else {
            recovered::Data::ClosureUnproven { observed_bytes: 10 }
        },
    }
}

fn recovery_deliver(
    engine: &mut Engine,
    request: RequestId,
    detail: helper::RecoveryDetail,
) -> Result<Vec<(RequestId, helper::Action)>, String> {
    deliver_for(engine, request, helper::Detail::Recovery(detail))
}

fn inventoried_recovery() -> Engine {
    let mut engine = recovery_engine();
    recovery_deliver(
        &mut engine,
        id(1),
        helper::RecoveryDetail::Entry(Box::new(recovered_entry(1, true))),
    )
    .unwrap();
    assert!(
        recovery_deliver(&mut engine, id(1), helper::RecoveryDetail::Scanned(Ok(())))
            .unwrap()
            .is_empty()
    );
    engine
}

fn recovery_save_preparation() -> Engine {
    let mut engine = inventoried_recovery();
    engine.model.reserve_request(id(2)).unwrap();
    let mut op = RecoveryOperation::new(
        recovered_entry(1, true).id,
        Some(directory_selection()),
        Some("restored.txt".into()),
    );
    op.published_to_helper = true;
    engine.recovery_operations.insert(id(2), op);
    engine
}

fn recovery_destination() -> Destination {
    Destination {
        directory: DirectoryId {
            lease: 2,
            ..directory()
        },
        name: "restored.txt".into(),
    }
}

fn recovery_publication() -> Engine {
    let mut engine = recovery_save_preparation();
    recovery_deliver(
        &mut engine,
        id(2),
        helper::RecoveryDetail::DirectoryAcquired {
            entry: recovered_entry(1, true).id,
            directory: recovery_destination().directory,
        },
    )
    .unwrap();
    let commands = recovery_deliver(
        &mut engine,
        id(2),
        helper::RecoveryDetail::Prepared {
            entry: recovered_entry(1, true).id,
            destination: recovery_destination(),
        },
    )
    .unwrap();
    assert!(
        matches!(&commands[..], [(request, helper::Action::Recovery(helper::RecoveryAction::Publish { entry, destination }))]
        if *request == id(2) && **entry == recovered_entry(1, true) && *destination == recovery_destination())
    );
    engine
}

#[test]
fn recovery_inventory_is_streamed_without_restoring_old_authority_or_a_row_count_cap() {
    let mut engine = recovery_engine();
    for serial in 1..=129 {
        recovery_deliver(
            &mut engine,
            id(1),
            helper::RecoveryDetail::Entry(Box::new(recovered_entry(serial, serial != 2))),
        )
        .unwrap();
    }
    recovery_deliver(
        &mut engine,
        id(1),
        helper::RecoveryDetail::Notice("An unknown record was preserved.".into()),
    )
    .unwrap();
    assert!(engine.model.snapshot().recovered.scans[0].items.is_empty());
    recovery_deliver(&mut engine, id(1), helper::RecoveryDetail::Scanned(Ok(()))).unwrap();
    let snapshot = engine.model.snapshot();
    assert_eq!(snapshot.recovered.scans[0].items.len(), 129);
    assert_eq!(
        snapshot.recovered.scans[0].items[1].phase,
        recovered::EntryPhase::Quarantined
    );
    assert_eq!(snapshot.recovered.scans[0].notices.len(), 1);
    assert!(snapshot.transfers.is_empty());
    assert!(snapshot.provider_settlements.is_empty());
    assert!(engine.model.has_native_work());
    assert!(engine
        .recovery_available(recovered_entry(2, false).id)
        .is_err());
    assert!(deliver(
        &mut engine,
        helper::Detail::ProviderSettled(settlement(None))
    )
    .is_err());
    assert!(engine.model.snapshot().provider_settlements.is_empty());
}

#[test]
fn recovery_rejects_identity_gaps_fabricated_closure_and_lost_partial_inventory() {
    for fault in 0..5 {
        let mut engine = recovery_engine();
        let mut entry = recovered_entry(1, true);
        match fault {
            0 => entry.id.serial = 2,
            1 => {
                if let recovered::Data::Closed(data) = &mut entry.data {
                    data.completeness = protocol::Completeness::Confirmed;
                }
            }
            2 => entry.record.payload_inode += 1,
            _ => {
                recovery_deliver(
                    &mut engine,
                    id(1),
                    helper::RecoveryDetail::Entry(Box::new(entry.clone())),
                )
                .unwrap();
            }
        }
        let bad = if fault == 4 {
            helper::RecoveryDetail::Scanned(Err("partial inventory lost".into()))
        } else {
            helper::RecoveryDetail::Entry(Box::new(entry))
        };
        assert!(recovery_deliver(&mut engine, id(1), bad).is_err());
        assert!(engine.model.snapshot().recovered.scans[0].items.is_empty());
        assert!(engine.model.has_native_work());
    }
    assert!(deliver(
        &mut engine(),
        helper::Detail::Recovery(helper::RecoveryDetail::Entry(Box::new(recovered_entry(
            1, true
        ))))
    )
    .is_err());
}

#[test]
fn empty_inventory_releases_immediately_and_applies_release_before_helper_reap() {
    let state = shared(recovery_engine());
    let mut native = FakeNative::default();
    let notice = event(
        &lock(&state).engine,
        helper::Detail::Recovery(helper::RecoveryDetail::Notice(
            "No closed records were found.".into(),
        )),
    );
    update(&state, &mut native, notice).unwrap();
    let scanned = event(
        &lock(&state).engine,
        helper::Detail::Recovery(helper::RecoveryDetail::Scanned(Ok(()))),
    );
    update(&state, &mut native, scanned).unwrap();
    assert!(
        matches!(&native.commands[..], [(request, helper::Action::Recovery(helper::RecoveryAction::Release { attempt: 1 }))] if *request == id(1))
    );
    let premature = event(&lock(&state).engine, helper::Detail::ActorFinished);
    assert!(update(&state, &mut native, premature).is_err());
    assert_eq!(native.reaps, 0);
    let released = event(
        &lock(&state).engine,
        helper::Detail::Recovery(helper::RecoveryDetail::Released {
            attempt: 1,
            result: Ok(()),
        }),
    );
    update(&state, &mut native, released).unwrap();
    assert!(!lock(&state).engine.model.has_native_work());
    assert!(lock(&state).engine.actor.is_some());
    let observed = Arc::clone(&state);
    native.on_reap = Some(Box::new(move || {
        let state = lock(&observed);
        assert_eq!(
            state.engine.model.snapshot().recovered.scans[0].phase,
            recovered::ScanPhase::Released
        );
        assert!(state
            .engine
            .model
            .snapshot()
            .provider_settlements
            .is_empty());
    }));
    let done = event(&lock(&state).engine, helper::Detail::ActorFinished);
    assert_eq!(update(&state, &mut native, done).unwrap(), Receipt::Reaped);
    assert_eq!(native.reaps, 1);
    assert!(lock(&state).engine.actor.is_none());
    assert_eq!(
        lock(&state).engine.model.snapshot().recovered.scans[0]
            .notices
            .len(),
        1
    );
}

#[test]
fn recovery_release_requires_the_exact_retained_set_and_attempt() {
    for wrong in [true, false] {
        let mut engine = inventoried_recovery();
        engine
            .recovery_request(recovered::Request::Release { scan: id(1) })
            .unwrap();
        if wrong {
            assert!(recovery_deliver(
                &mut engine,
                id(1),
                helper::RecoveryDetail::ReleaseRetained {
                    attempt: 2,
                    entry: recovered_entry(1, true).id,
                }
            )
            .is_err());
        } else {
            assert!(recovery_deliver(
                &mut engine,
                id(1),
                helper::RecoveryDetail::Released {
                    attempt: 1,
                    result: Ok(())
                }
            )
            .is_err());
        }
        assert!(engine.model.has_native_work());
        assert!(!engine.recovery.as_ref().unwrap().released);
    }
    let mut engine = inventoried_recovery();
    engine
        .recovery_request(recovered::Request::Release { scan: id(1) })
        .unwrap();
    recovery_deliver(
        &mut engine,
        id(1),
        helper::RecoveryDetail::Released {
            attempt: 1,
            result: Err("sync failed".into()),
        },
    )
    .unwrap();
    let retry = engine
        .recovery_request(recovered::Request::RetryRelease { scan: id(1) })
        .unwrap();
    assert!(matches!(
        &retry[..],
        [(
            _,
            helper::Action::Recovery(helper::RecoveryAction::Release { attempt: 2 })
        )]
    ));
    recovery_deliver(
        &mut engine,
        id(1),
        helper::RecoveryDetail::ReleaseRetained {
            attempt: 2,
            entry: recovered_entry(1, true).id,
        },
    )
    .unwrap();
    assert!(recovery_deliver(
        &mut engine,
        id(1),
        helper::RecoveryDetail::ReleaseRetained {
            attempt: 2,
            entry: recovered_entry(1, true).id
        }
    )
    .is_err());
    recovery_deliver(
        &mut engine,
        id(1),
        helper::RecoveryDetail::Released {
            attempt: 2,
            result: Ok(()),
        },
    )
    .unwrap();
    assert!(!engine.model.has_native_work());
}

#[test]
fn recovery_save_needs_the_actual_directory_ack_and_late_prepared_cannot_undo_stop() {
    let mut engine = recovery_save_preparation();
    assert!(recovery_deliver(
        &mut engine,
        id(2),
        helper::RecoveryDetail::Prepared {
            entry: recovered_entry(1, true).id,
            destination: recovery_destination(),
        }
    )
    .is_err());
    assert!(engine.model.snapshot().recovered.operations.is_empty());
    let commands = engine
        .recovery_request(recovered::Request::Stop { operation: id(2) })
        .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Recovery(helper::RecoveryAction::AbandonSave { .. })
        )]
    ));
    recovery_deliver(
        &mut engine,
        id(2),
        helper::RecoveryDetail::DirectoryAcquired {
            entry: recovered_entry(1, true).id,
            directory: recovery_destination().directory,
        },
    )
    .unwrap();
    assert!(recovery_deliver(
        &mut engine,
        id(2),
        helper::RecoveryDetail::Prepared {
            entry: recovered_entry(1, true).id,
            destination: recovery_destination(),
        }
    )
    .unwrap()
    .is_empty());
    assert!(engine.model.snapshot().recovered.operations.is_empty());
    assert!(!engine.model.retire_request_reservation(id(2)));
    recovery_deliver(
        &mut engine,
        id(2),
        helper::RecoveryDetail::SaveAbandoned {
            entry: recovered_entry(1, true).id,
            result: Ok(()),
        },
    )
    .unwrap();
    assert_eq!(
        engine.model.snapshot().recovered.scans[0].items[0].phase,
        recovered::EntryPhase::Available
    );
}

#[test]
fn never_acquired_recovery_directory_stays_pinned_through_abandon_until_reap() {
    let state = shared(recovery_save_preparation());
    let drops = std::rc::Rc::new(std::cell::Cell::new(0));
    let mut held = BTreeMap::from([(id(2), Pin(drops.clone()))]);
    let mut native = FakeNative::default();
    let actions = lock(&state)
        .engine
        .recovery_request(recovered::Request::Release { scan: id(1) })
        .unwrap();
    assert!(matches!(
        &actions[..],
        [(
            _,
            helper::Action::Recovery(helper::RecoveryAction::AbandonSave { .. })
        )]
    ));
    let abandoned = helper::Event {
        version: 1,
        request: id(2),
        serial: 3,
        detail: helper::Detail::Recovery(helper::RecoveryDetail::SaveAbandoned {
            entry: recovered_entry(1, true).id,
            result: Ok(()),
        }),
    };
    let receipt = update(&state, &mut native, abandoned).unwrap();
    release_pins(&mut held, receipt);
    assert_eq!(drops.get(), 0);
    assert!(matches!(
        &native.commands[..],
        [(
            _,
            helper::Action::Recovery(helper::RecoveryAction::Release { attempt: 1 })
        )]
    ));
    for detail in [
        helper::RecoveryDetail::ReleaseRetained {
            attempt: 1,
            entry: recovered_entry(1, true).id,
        },
        helper::RecoveryDetail::Released {
            attempt: 1,
            result: Ok(()),
        },
    ] {
        let observed = event(&lock(&state).engine, helper::Detail::Recovery(detail));
        let receipt = update(&state, &mut native, observed).unwrap();
        release_pins(&mut held, receipt);
    }
    assert_eq!(drops.get(), 0);
    let done = event(&lock(&state).engine, helper::Detail::ActorFinished);
    let receipt = update(&state, &mut native, done).unwrap();
    release_pins(&mut held, receipt);
    assert_eq!(drops.get(), 1);
}

#[test]
fn recovery_preparation_failure_waits_for_exact_abandon_and_allows_retry_without_a_model_ticket() {
    let mut engine = recovery_save_preparation();
    let commands = recovery_deliver(
        &mut engine,
        id(2),
        helper::RecoveryDetail::SavePreparationFailed {
            entry: recovered_entry(1, true).id,
            reason: "controlled selected-directory failure".into(),
        },
    )
    .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Recovery(helper::RecoveryAction::AbandonSave { .. })
        )]
    ));
    recovery_deliver(
        &mut engine,
        id(2),
        helper::RecoveryDetail::SaveAbandoned {
            entry: recovered_entry(1, true).id,
            result: Err("directory close needs retry".into()),
        },
    )
    .unwrap();
    assert!(!engine.recovery_operations[&id(2)].finished);
    assert!(engine.model.snapshot().recovered.operations.is_empty());
    let retry = engine
        .recovery_request(recovered::Request::RetryCleanup { operation: id(2) })
        .unwrap();
    assert!(matches!(
        &retry[..],
        [(
            _,
            helper::Action::Recovery(helper::RecoveryAction::AbandonSave { .. })
        )]
    ));
    recovery_deliver(
        &mut engine,
        id(2),
        helper::RecoveryDetail::SaveAbandoned {
            entry: recovered_entry(1, true).id,
            result: Ok(()),
        },
    )
    .unwrap();
    assert!(engine.recovery_operations[&id(2)].finished);
    assert!(engine
        .recovery_available(recovered_entry(1, true).id)
        .is_ok());
    assert_eq!(
        engine.model.reserve_request(id(2)),
        Err(domain::Refusal::DuplicateRequest)
    );
}

#[test]
fn recovered_publication_commit_wins_close_and_failed_copies_preserve_the_original() {
    for complete in [false, true] {
        let mut engine = recovery_publication();
        let stop = engine.stop_all().unwrap();
        assert!(stop.iter().any(|(_, action)| matches!(
            action,
            helper::Action::Recovery(helper::RecoveryAction::CancelPublication { .. })
        )));
        let commands = recovery_deliver(
            &mut engine,
            id(2),
            helper::RecoveryDetail::Publication {
                entry: recovered_entry(1, true).id,
                result: if complete {
                    helper::NativePublication::Published { bytes: 10 }
                } else {
                    helper::NativePublication::Cancelled
                },
            },
        )
        .unwrap();
        assert!(
            matches!(&commands[..], [(_, helper::Action::Recovery(helper::RecoveryAction::Cleanup { attempt: 1, retain, .. }))] if *retain != complete)
        );
        assert!(recovery_deliver(
            &mut engine,
            id(2),
            helper::RecoveryDetail::Cleanup {
                entry: recovered_entry(1, true).id,
                attempt: 2,
                retained: !complete,
                result: Ok(()),
            }
        )
        .is_err());
        let commands = recovery_deliver(
            &mut engine,
            id(2),
            helper::RecoveryDetail::Cleanup {
                entry: recovered_entry(1, true).id,
                attempt: 1,
                retained: !complete,
                result: Ok(()),
            },
        )
        .unwrap();
        assert!(matches!(
            &commands[..],
            [(
                _,
                helper::Action::Recovery(helper::RecoveryAction::Release { attempt: 1 })
            )]
        ));
        if !complete {
            recovery_deliver(
                &mut engine,
                id(1),
                helper::RecoveryDetail::ReleaseRetained {
                    attempt: 1,
                    entry: recovered_entry(1, true).id,
                },
            )
            .unwrap();
        }
        recovery_deliver(
            &mut engine,
            id(1),
            helper::RecoveryDetail::Released {
                attempt: 1,
                result: Ok(()),
            },
        )
        .unwrap();
        let snapshot = engine.model.snapshot();
        assert!(
            matches!(&snapshot.recovered.operations[0].phase,
            recovered::Phase::Finished(recovered::Outcome::Saved { bytes: 10, destination, completeness: protocol::Completeness::Unconfirmed { .. } }) if complete && *destination == recovery_destination())
                || matches!(&snapshot.recovered.operations[0].phase, recovered::Phase::Finished(recovered::Outcome::Retained { .. }) if !complete)
        );
        assert!(!engine.model.has_native_work());
    }
}

#[test]
fn explicit_recovered_discard_uses_current_native_row_and_exact_cleanup() {
    let mut engine = inventoried_recovery();
    engine.model.reserve_request(id(2)).unwrap();
    engine.recovery_operations.insert(
        id(2),
        RecoveryOperation::new(recovered_entry(1, true).id, None, None),
    );
    let commands = engine
        .recovery_request(recovered::Request::Discard {
            id: id(2),
            entry: recovered_entry(1, true).id,
        })
        .unwrap();
    assert!(
        matches!(&commands[..], [(request, helper::Action::Recovery(helper::RecoveryAction::Cleanup { entry, attempt: 1, retain: false }))]
        if *request == id(2) && **entry == recovered_entry(1, true))
    );
    recovery_deliver(
        &mut engine,
        id(2),
        helper::RecoveryDetail::Cleanup {
            entry: recovered_entry(1, true).id,
            attempt: 1,
            retained: false,
            result: Err("metadata sync".into()),
        },
    )
    .unwrap();
    assert!(!engine.recovery_operations[&id(2)].finished);
    let retry = engine
        .recovery_request(recovered::Request::RetryCleanup { operation: id(2) })
        .unwrap();
    assert!(matches!(
        &retry[..],
        [(
            _,
            helper::Action::Recovery(helper::RecoveryAction::Cleanup {
                attempt: 2,
                retain: false,
                ..
            })
        )]
    ));
    recovery_deliver(
        &mut engine,
        id(2),
        helper::RecoveryDetail::Cleanup {
            entry: recovered_entry(1, true).id,
            attempt: 2,
            retained: false,
            result: Ok(()),
        },
    )
    .unwrap();
    assert_eq!(
        engine.model.snapshot().recovered.scans[0].items[0].phase,
        recovered::EntryPhase::Disposed { operation: id(2) }
    );
    assert!(engine.model.snapshot().transfers.is_empty());
}

#[test]
fn recovery_no_child_failure_is_distinct_from_partial_child_reap_or_observed_scan() {
    let mut before = recovery_engine();
    before
        .recovery_not_started(id(1), "typed before-child refusal fixture".into())
        .unwrap();
    assert!(before.actor.is_none());
    assert!(!before.model.has_native_work());
    assert_eq!(
        before.model.snapshot().recovered.scans[0].phase,
        recovered::ScanPhase::Released
    );
    assert!(before.model.snapshot().provider_settlements.is_empty());
    assert_eq!(
        before.model.reserve_request(id(1)),
        Err(domain::Refusal::DuplicateRequest)
    );
    let state = shared(recovery_engine());
    let mut native = FakeNative {
        fail_termination: true,
        ..Default::default()
    };
    assert!(!ipc_failed(
        &state,
        &mut native,
        "partial constructor fixture".into()
    ));
    assert!(lock(&state).engine.actor.is_some());
    native.fail_termination = false;
    assert!(ipc_failed(&state, &mut native, "exact reap fixture".into()));
    assert!(lock(&state).engine.actor.is_none());
    assert!(lock(&state).engine.model.has_native_work());
    assert!(lock(&state)
        .engine
        .recovery_not_started(id(1), "reap is not no-start".into())
        .is_err());
    let mut observed = recovery_engine();
    recovery_deliver(
        &mut observed,
        id(1),
        helper::RecoveryDetail::Notice("scan began".into()),
    )
    .unwrap();
    assert!(observed
        .recovery_not_started(id(1), "too late".into())
        .is_err());
}

#[test]
fn a_reaped_scan_without_release_cannot_authorize_fresh_save_or_exchange_work() {
    let mut engine = inventoried_recovery();
    assert!(engine.exchange_admission().is_err());
    assert!(engine
        .recovery_available(recovered_entry(1, true).id)
        .is_ok());
    engine.lost("controlled helper reap without a native release receipt");
    assert!(engine.actor.is_none());
    assert!(engine.model.has_native_work());
    assert!(engine
        .recovery_available(recovered_entry(1, true).id)
        .is_err());
    assert!(engine.exchange_admission().is_err());
    assert!(engine
        .recovery_request(recovered::Request::Discard {
            id: id(2),
            entry: recovered_entry(1, true).id
        })
        .is_err());
}

#[test]
fn recovery_acquisition_releases_only_its_exact_parent_pin_and_does_not_admit_publication() {
    let state = shared(recovery_save_preparation());
    let drops = std::rc::Rc::new(std::cell::Cell::new(0));
    let mut held = BTreeMap::from([(id(2), Pin(drops.clone())), (id(3), Pin(drops.clone()))]);
    let observed = helper::Event {
        version: 1,
        request: id(2),
        serial: lock(&state).engine.actor.as_ref().unwrap().serial + 1,
        detail: helper::Detail::Recovery(helper::RecoveryDetail::DirectoryAcquired {
            entry: recovered_entry(1, true).id,
            directory: recovery_destination().directory,
        }),
    };
    let mut native = FakeNative::default();
    let receipt = update(&state, &mut native, observed).unwrap();
    assert_eq!(receipt, Receipt::Acquired(id(2)));
    release_pins(&mut held, receipt);
    assert_eq!(drops.get(), 1);
    assert!(!held.contains_key(&id(2)));
    assert!(held.contains_key(&id(3)));
    assert!(native.commands.is_empty());
    assert!(lock(&state)
        .engine
        .model
        .snapshot()
        .recovered
        .operations
        .is_empty());
}

#[test]
fn a_stop_queued_by_the_controller_prevents_prepared_from_admitting_save_before_dispatch() {
    let state = shared(recovery_save_preparation());
    let mut controller = Controller::new(7, RunWorkers::default()).unwrap();
    controller.shared = Arc::clone(&state);
    controller
        .request(Request::StopStarting { request: id(2) })
        .unwrap();
    assert!(!lock(&state).queue.is_empty());
    let mut native = FakeNative::default();
    for detail in [
        helper::RecoveryDetail::DirectoryAcquired {
            entry: recovered_entry(1, true).id,
            directory: recovery_destination().directory,
        },
        helper::RecoveryDetail::Prepared {
            entry: recovered_entry(1, true).id,
            destination: recovery_destination(),
        },
    ] {
        let observed = helper::Event {
            version: 1,
            request: id(2),
            serial: lock(&state).engine.actor.as_ref().unwrap().serial + 1,
            detail: helper::Detail::Recovery(detail),
        };
        update(&state, &mut native, observed).unwrap();
    }
    assert!(matches!(
        &native.commands[..],
        [(
            _,
            helper::Action::Recovery(helper::RecoveryAction::AbandonSave { .. })
        )]
    ));
    assert!(lock(&state)
        .engine
        .model
        .snapshot()
        .recovered
        .operations
        .is_empty());
    assert!(!lock(&state).engine.model.retire_request_reservation(id(2)));
}

#[test]
fn controls_pass_deferred_metadata_without_reordering_choices_even_when_arriving_mid_turn() {
    let (_fixture, mut queue) = metadata_choices(DISPATCH_TURN + 9);
    let before = chosen_ids(&queue);
    let deferred = take_metadata_turn(&mut queue);
    enqueue_control(
        &mut queue,
        Request::Recovery(recovered::Request::Release { scan: id(1) }),
    );
    enqueue_control(
        &mut queue,
        Request::AcknowledgeProvider {
            actor: id(1),
            provider: None,
        },
    );
    restore_metadata_turn(&mut queue, deferred);
    let mut turn = take_metadata_turn(&mut queue);
    assert!(
        matches!(turn.pop_front(), Some(Intent::Request(request)) if matches!(*request, Request::Recovery(recovered::Request::Release { .. })))
    );
    assert!(
        matches!(turn.pop_front(), Some(Intent::Request(request)) if matches!(*request, Request::AcknowledgeProvider { .. }))
    );
    let mut files = chosen_ids(&turn);
    files.extend(chosen_ids(&queue));
    assert_eq!(files, before);
}

#[test]
fn close_withdrawal_keeps_cleanup_retry_usable_and_waits_for_reap_and_exact_completion_before_readmission(
) {
    let mut engine = bound();
    deliver(&mut engine, helper::Detail::Settling(reported())).unwrap();
    deliver(
        &mut engine,
        helper::Detail::CleanupPending("controlled cleanup error".into()),
    )
    .unwrap();
    let mut controller = Controller::new(7, RunWorkers::default()).unwrap();
    controller.next = 1;
    controller.shared = shared(engine);
    let (send, receive) = mpsc::channel();
    controller.work.start_foreground(|| receive).unwrap();
    controller.stop_for_close();
    let _stop = lock(&controller.shared).queue.pop_front().unwrap();
    lock(&controller.shared).engine.stop_all().unwrap();
    controller.cancel_close();
    assert!(lock(&controller.shared).closing);
    assert!(controller.close_withdrawn);
    assert!(controller
        .request(Request::Approve {
            offer: offer(),
            destination: destination()
        })
        .is_err());
    assert!(controller
        .request(Request::SaveReceivedData {
            transfer: offer().transfer,
            stage: data(false).stage,
            destination: destination()
        })
        .is_err());
    controller
        .request(Request::RetryCleanup { request: id(1) })
        .unwrap();
    let Intent::Request(retry) = lock(&controller.shared).queue.pop_front().unwrap() else {
        panic!("exact cleanup control")
    };
    let actions = lock(&controller.shared).engine.request(*retry).unwrap();
    assert!(actions
        .iter()
        .any(|(_, action)| matches!(action, helper::Action::RetryCleanup)));
    let state = Arc::clone(&controller.shared);
    let mut native = FakeNative::default();
    for detail in [
        helper::Detail::Finished(reported()),
        helper::Detail::ProviderSettled(settlement(Some(provider()))),
        helper::Detail::ActorFinished,
    ] {
        let observed = event(&lock(&state).engine, detail);
        update(&state, &mut native, observed).unwrap();
    }
    assert_eq!(native.reaps, 1);
    assert!(lock(&state).engine.actor.is_none());
    lock(&state).running = false;
    controller.poll();
    assert!(lock(&state).closing);
    let result = Finished {
        view: lock(&state).engine.view(),
        completion: Completion::Succeeded,
    };
    send.send(result).unwrap();
    controller.poll();
    assert!(!controller.work.is_busy());
    assert!(!lock(&state).closing);
    assert!(!lock(&state).engine.closing);
    assert!(controller
        .snapshot()
        .snapshot
        .transfers
        .iter()
        .any(|row| row.request == id(1) && matches!(row.phase, Phase::Finished(_))));
    assert!(controller.snapshot().snapshot.receive.is_none());
    // A fresh deliberate admission enters a controlled worker mailbox. No
    // production thread/helper is started in this model fixture.
    lock(&state).running = true;
    let (_fixture, mut choices) = metadata_choices(1);
    let Intent::Selected(chosen) = choices.pop_front().unwrap() else {
        unreachable!()
    };
    assert_eq!(
        controller
            .send_selected(
                chosen.device,
                chosen.binding,
                chosen.selection,
                chosen.file,
                chosen.name
            )
            .unwrap(),
        id(2)
    );
    assert!(!lock(&state).engine.files.contains_key(&id(1)));
    assert_eq!(chosen_ids(&lock(&state).queue), vec![id(2)]);
    assert_eq!(
        lock(&state).engine.model.reserve_request(id(1)),
        Err(domain::Refusal::DuplicateRequest)
    );
}

#[test]
fn cancelling_close_never_restores_receive_consent_or_restarts_abandoned_choices() {
    let mut controller = Controller::new(7, RunWorkers::default()).unwrap();
    controller.shared = shared(ready_receive());
    let (send, receive) = mpsc::channel();
    controller.work.start_foreground(|| receive).unwrap();
    controller.stop_for_close();
    lock(&controller.shared).queue.pop_front();
    lock(&controller.shared).engine.stop_all().unwrap();
    controller.cancel_close();
    assert!(lock(&controller.shared)
        .engine
        .model
        .snapshot()
        .receive
        .is_none());
    assert!(lock(&controller.shared).engine.receiving[&id(1)].stopped);
    assert!(lock(&controller.shared).closing);
    let state = Arc::clone(&controller.shared);
    receive_deliver(
        &mut lock(&state).engine,
        id(1),
        helper::ReceiveDetail::Ended {
            consent: id(1),
            result: Ok(()),
        },
    )
    .unwrap();
    deliver(
        &mut lock(&state).engine,
        helper::Detail::ProviderSettled(settlement(Some(provider()))),
    )
    .unwrap();
    let done = event(&lock(&state).engine, helper::Detail::ActorFinished);
    update(&state, &mut FakeNative::default(), done).unwrap();
    lock(&state).running = false;
    send.send(Finished {
        view: lock(&state).engine.view(),
        completion: Completion::Succeeded,
    })
    .unwrap();
    controller.poll();
    assert!(!lock(&state).closing);
    assert!(lock(&state).engine.model.snapshot().receive.is_none());
    assert!(lock(&state).queue.is_empty());
    assert!(!controller.busy());
}

#[test]
fn a_new_close_wins_pending_withdrawal_and_never_accepts_a_new_admission_decision() {
    let mut controller = Controller::new(7, RunWorkers::default()).unwrap();
    let (send, receive) = mpsc::channel();
    controller.work.start_foreground(|| receive).unwrap();
    controller.stop_for_close();
    controller.cancel_close();
    assert!(controller.close_withdrawn);
    for request in [
        Request::Approve {
            offer: offer(),
            destination: destination(),
        },
        Request::Recovery(recovered::Request::Scan { id: id(2) }),
        Request::Recovery(recovered::Request::Save {
            id: id(2),
            entry: recovered_entry(1, true).id,
            destination: recovery_destination(),
        }),
    ] {
        assert!(controller.request(request).is_err());
    }
    controller.stop_for_close();
    assert!(!controller.close_withdrawn);
    send.send(Finished {
        view: lock(&controller.shared).engine.view(),
        completion: Completion::Succeeded,
    })
    .unwrap();
    controller.poll();
    assert!(lock(&controller.shared).closing);
    assert!(!controller.work.is_busy());
    assert!(lock(&controller.shared).queue.is_empty());
}
fn ready_receive() -> Engine {
    let mut engine = prepared_receive();
    receive_deliver(&mut engine, id(1), helper::ReceiveDetail::Ready(consent())).unwrap();
    engine
}
fn approved_receive() -> Engine {
    let mut engine = ready_receive();
    assert!(receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Offer(offer())
    )
    .unwrap()
    .is_empty());
    let commands = engine
        .request(Request::Approve {
            offer: offer(),
            destination: destination(),
        })
        .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Receive(helper::ReceiveAction::Approve { .. })
        )]
    ));
    engine
}

fn retained_receive() -> Engine {
    let mut engine = approved_receive();
    deliver_data(&mut engine, data(false)).unwrap();
    let ticket = engine.incoming[&incoming_id()].cleanup.unwrap().0;
    deliver_cleanup_retained(&mut engine, ticket.attempt, Ok(())).unwrap();
    engine
}
fn custody() -> protocol::RetainedDataReceipt {
    protocol::RetainedDataReceipt {
        transfer: offer().transfer,
        data: data(false),
        recovery: protocol::RecoveryId {
            launch: id(1),
            scope_device: scope().device,
            scope_inode: scope().inode,
            record: "kept-1.receipt".into(),
            payload_device: 8,
            payload_inode: 199,
            bytes: 10,
        },
    }
}
fn pending_keep() -> Engine {
    let mut engine = retained_receive();
    let commands = engine
        .request(Request::KeepReceivedData {
            transfer: offer().transfer,
            stage: data(false).stage,
        })
        .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Receive(helper::ReceiveAction::Keep { .. })
        )]
    ));
    engine
}
fn pending_adoption() -> Engine {
    let mut engine = pending_keep();
    let ticket = engine.incoming[&incoming_id()].keep.unwrap();
    let commands = receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Kept {
            transfer: offer().transfer,
            attempt: ticket.attempt,
            result: Box::new(Ok(custody())),
        },
    )
    .unwrap();
    assert!(
        matches!(&commands[..], [(_, helper::Action::Receive(helper::ReceiveAction::AdoptKept { attempt, receipt }))] if *attempt == ticket.attempt && *receipt == custody())
    );
    engine
}

fn shared(engine: Engine) -> Arc<Mutex<Shared>> {
    Arc::new(Mutex::new(Shared {
        notify: Arc::new(|| {}),
        engine,
        queue: VecDeque::new(),
        cancelled: BTreeSet::new(),
        wake: Arc::new(seeddesk_app_services::wait::Wake::new().unwrap()),
        running: true,
        closing: false,
    }))
}

#[derive(Default)]
struct FakeNative {
    commands: Vec<(RequestId, helper::Action)>,
    reaps: usize,
    terminations: usize,
    fail_reap: bool,
    fail_termination: bool,
    on_reap: Option<Box<dyn FnMut()>>,
    on_terminate: Option<Box<dyn FnMut()>>,
}
impl Native for FakeNative {
    fn command(&mut self, request: RequestId, action: helper::Action) -> Result<(), String> {
        self.commands.push((request, action));
        Ok(())
    }
    fn reap(&mut self) -> Result<(), String> {
        self.reaps += 1;
        if let Some(probe) = &mut self.on_reap {
            probe();
        }
        if self.fail_reap {
            Err("controlled reap failure".into())
        } else {
            Ok(())
        }
    }
    fn terminate(&mut self) -> Result<(), String> {
        self.terminations += 1;
        if let Some(probe) = &mut self.on_terminate {
            probe();
        }
        if self.fail_termination {
            Err("controlled termination failure".into())
        } else {
            Ok(())
        }
    }
}

#[test]
fn construction_and_unowned_choices_admit_no_worker_or_native_authority() {
    let workers = RunWorkers::default();
    assert!(Controller::new(0, workers.clone()).is_err());
    let mut controller = Controller::new(7, workers.clone()).unwrap();
    assert!(!controller.busy());
    assert!(controller.snapshot().send_unavailable.is_none());
    assert!(controller.snapshot().receive_unavailable.is_none());
    assert!(controller.snapshot().recovery_unavailable.is_none());
    assert!(controller.snapshot().snapshot.provider.is_none());
    assert!(controller.snapshot().snapshot.receive.is_none());
    assert!(!controller.snapshot().snapshot.receive_ready);
    assert!(controller
        .send_chosen(device(), "/chosen/file".into(), "chosen.txt".into())
        .is_err());
    assert!(controller
        .send(device(), "/chosen/file".into(), 2, 44, "chosen.txt".into())
        .is_err());
    assert!(controller
        .request(Request::Send {
            id: id(1),
            provider: provider(),
            device: device(),
            source: source()
        })
        .is_err());
    assert_eq!(workers.retained_for_test(), 0);
    let state = lock(&controller.shared);
    assert!(!state.running);
    assert!(state.queue.is_empty());
    assert!(state.engine.files.is_empty());
}

#[test]
fn actor_cleanup_retry_uses_the_retained_actor_without_transfer_rows() {
    // Admission can remain disabled while this exact already-owned cleanup
    // must still be reachable through the UI's retry action.
    let mut engine = Engine::new(domain::Support::default());
    let actor = id(11);
    engine.actor = Some(new_actor(actor));
    assert!(engine.view().actor_cleanup_request.is_none());
    deliver_for(
        &mut engine,
        actor,
        helper::Detail::ActorCleanupPending("partial launch cleanup retained".into()),
    )
    .unwrap();
    let view = engine.view();
    assert!(view.pending.is_empty());
    assert!(view.pending_receive.is_empty());
    assert!(view.pending_recovery.is_empty());
    assert!(view.snapshot.transfers.is_empty());
    assert!(view.send_unavailable.is_some());
    assert!(view.receive_unavailable.is_some());
    assert_eq!(view.actor_cleanup_request, Some(actor));
    assert_eq!(
        view.actor_cleanup.as_deref(),
        Some("partial launch cleanup retained")
    );
    assert!(engine
        .request(Request::RetryCleanup { request: id(12) })
        .is_err());
    let commands = engine
        .request(Request::RetryCleanup {
            request: view.actor_cleanup_request.unwrap(),
        })
        .unwrap();
    assert!(
        matches!(&commands[..], [(request, helper::Action::RetryCleanup)] if *request == actor)
    );
    assert_eq!(engine.model.snapshot(), view.snapshot);
    deliver_for(
        &mut engine,
        actor,
        helper::Detail::ProviderSettled(ProviderSettlement {
            actor,
            provider: None,
            profile: protocol::ProfileFinalization::NotAcquired,
        }),
    )
    .unwrap();
    assert!(engine.actor.is_some()); // Still retained through exact helper reap.
    assert!(engine.view().actor_cleanup_request.is_none());
    assert!(engine.view().actor_cleanup.is_none());
    deliver_for(&mut engine, actor, helper::Detail::ActorFinished).unwrap();
    engine.reaped().unwrap();
    assert!(engine.actor.is_none());
    assert!(engine.view().actor_cleanup_request.is_none());
}

#[test]
fn incoming_cleanup_messages_do_not_invent_or_retarget_an_actor_retry() {
    let mut engine = pending_adoption();
    engine
        .incoming
        .get_mut(&incoming_id())
        .unwrap()
        .adoption_error = Some("exact custody adoption still pending".into());
    assert!(engine.view().actor_cleanup.is_some());
    assert!(engine.view().actor_cleanup_request.is_none());
    deliver(
        &mut engine,
        helper::Detail::ActorCleanupPending("owned actor cleanup".into()),
    )
    .unwrap();
    assert_eq!(engine.view().actor_cleanup_request, Some(id(1)));
    assert_eq!(
        engine.view().actor_cleanup.as_deref(),
        Some("owned actor cleanup")
    );
    engine.lost("controlled helper loss after custody result");
    assert!(engine.actor.is_none());
    assert!(engine.view().actor_cleanup.is_some());
    assert!(engine.view().actor_cleanup_request.is_none());
    assert!(engine
        .request(Request::RetryCleanup { request: id(1) })
        .is_err());
}

#[test]
fn on_request_recovery_discovery_queues_no_bluetooth_or_storage_authority() {
    let workers = RunWorkers::default();
    let mut controller = Controller::new(7, workers.clone()).unwrap();
    // Pause the mailbox at its existing worker boundary; never spawn a helper.
    controller.shared = shared(Engine::on_request());
    assert_eq!(controller.discover_recovered().unwrap(), id(1));
    let mut state = lock(&controller.shared);
    assert!(matches!(state.queue.front(), Some(Intent::RecoveryScan(scan)) if *scan == id(1)));
    assert_eq!(state.engine.pending_scan, Some(id(1)));
    assert!(state.engine.actor.is_none());
    assert!(state.engine.recovery.is_none());
    assert!(state.engine.model.snapshot().recovered.scans.is_empty());
    assert!(state.engine.model.snapshot().provider.is_none());
    assert!(state.engine.model.snapshot().receive.is_none());
    assert!(!state.engine.model.has_native_work());
    assert!(state.engine.model.retire_request_reservation(id(1)));
    assert_eq!(workers.retained_for_test(), 0);
}

#[test]
fn on_request_recovery_uses_scanner_custody_independently_of_bluetooth_admission() {
    let mut engine = Engine::new(domain::Support {
        send_unavailable: Some("controlled Bluetooth startup refusal".into()),
        receive_unavailable: Some("controlled Bluetooth startup refusal".into()),
    });
    engine.model.reserve_request(id(1)).unwrap();
    engine.pending_scan = Some(id(1));
    engine.begin_recovery(id(1)).unwrap();
    recovery_deliver(
        &mut engine,
        id(1),
        helper::RecoveryDetail::Entry(Box::new(recovered_entry(1, true))),
    )
    .unwrap();
    recovery_deliver(&mut engine, id(1), helper::RecoveryDetail::Scanned(Ok(()))).unwrap();
    assert!(engine
        .recovery_available(recovered_entry(1, true).id)
        .is_ok());
    let snapshot = engine.view();
    assert!(snapshot.send_unavailable.is_some());
    assert!(snapshot.receive_unavailable.is_some());
    assert!(snapshot.recovery_unavailable.is_none());
    assert!(snapshot.snapshot.provider.is_none());
    assert!(snapshot.snapshot.receive.is_none());
    assert!(snapshot.snapshot.transfers.is_empty());
    assert_eq!(snapshot.snapshot.recovered.scans[0].items.len(), 1);
    assert!(engine.actor.as_ref().unwrap().scope.is_none());
    assert!(engine.actor.as_ref().unwrap().settlement.is_none());
}

#[test]
fn on_request_bootstrap_refusal_preserves_pins_through_exact_cleanup_and_reap() {
    for receive in [false, true] {
        let mut engine = Engine::on_request();
        engine.model.reserve_request(id(1)).unwrap();
        engine.actor = Some(new_actor(id(1)));
        if receive {
            engine.add_receive(id(1), directory_selection(), device().bluez, 71);
        } else {
            engine.add(id(1), device(), admission());
        }
        let state = shared(engine);
        let (mut held, drops) = pins();
        let mut native = FakeNative::default();
        let refused = event(
            &lock(&state).engine,
            helper::Detail::Refused("controlled runtime admission refusal".into()),
        );
        let receipt = update(&state, &mut native, refused).unwrap();
        assert_eq!(receipt, Receipt::Observed);
        assert!(!release_pins(&mut held, receipt));
        assert_eq!(drops.get(), 0);
        if receive {
            assert!(matches!(&native.commands[..], [(request,
                helper::Action::Receive(helper::ReceiveAction::End { consent }))]
                if *request == id(1) && *consent == id(1)));
        } else {
            assert!(matches!(&native.commands[..], [(request,
                helper::Action::Stop { transfer: None })] if *request == id(1)));
        }
        {
            let mut state = lock(&state);
            assert_eq!(
                state.engine.notice.as_deref(),
                Some("controlled runtime admission refusal")
            );
            assert!(!state.engine.owned_work_finished());
            assert!(state.engine.model.snapshot().transfers.is_empty());
            assert!(state.engine.model.snapshot().receive.is_none());
            assert!(!state.engine.model.retire_request_reservation(id(1)));
        }
        let terminal = if receive {
            helper::Detail::Receive(helper::ReceiveDetail::Ended {
                consent: id(1),
                result: Ok(()),
            })
        } else {
            helper::Detail::Finished(helper::NativeResult::Failed {
                transferred: 0,
                reason: Failure::Refused,
            })
        };
        let observed = event(&lock(&state).engine, terminal);
        let receipt = update(&state, &mut native, observed).unwrap();
        assert!(!release_pins(&mut held, receipt));
        assert_eq!(drops.get(), 0);
        let settled = event(
            &lock(&state).engine,
            helper::Detail::ProviderSettled(ProviderSettlement {
                actor: id(1),
                provider: None,
                profile: protocol::ProfileFinalization::NotAcquired,
            }),
        );
        assert_eq!(
            update(&state, &mut native, settled).unwrap(),
            Receipt::Observed
        );
        assert_eq!(drops.get(), 0);
        assert_eq!(native.reaps, 0);
        let actor_finished = event(&lock(&state).engine, helper::Detail::ActorFinished);
        let receipt = update(&state, &mut native, actor_finished).unwrap();
        assert!(release_pins(&mut held, receipt));
        assert_eq!(drops.get(), 1);
        assert_eq!(native.reaps, 1);
        assert!(!lock(&state).engine.model.has_native_work());
    }
}

#[test]
fn serialized_admission_flags_never_grant_model_support() {
    let mut engine = Engine::new(domain::Support {
        send_unavailable: Some("local fence".into()),
        receive_unavailable: Some("local receive fence".into()),
    });
    engine.add(id(1), device(), admission());
    engine.actor = Some(new_actor(id(1)));
    admitted(&mut engine);
    deliver(&mut engine, helper::Detail::ProviderScope(scope())).unwrap();
    let commands = deliver(&mut engine, helper::Detail::Provider(provider())).unwrap();
    assert!(
        matches!(&commands[..], [(request, helper::Action::Stop { transfer: None })] if *request == id(1))
    );
    assert!(engine.model.snapshot().transfers.is_empty());
    assert!(!engine.files[&id(1)].domain_admitted);
    assert_eq!(
        engine.view().send_unavailable.as_deref(),
        Some("local fence")
    );
}

#[test]
fn admission_support_strings_cannot_replace_scope_readiness_or_native_refusal() {
    for diagnostic in ["", "legacy unavailable diagnostic"] {
        let mut engine = engine();
        deliver(
            &mut engine,
            helper::Detail::Admitted {
                source: source(),
                send_unavailable: diagnostic.into(),
                receive_unavailable: diagnostic.into(),
            },
        )
        .unwrap();
        assert!(engine.model.snapshot().transfers.is_empty());
        assert!(engine.actor.as_ref().unwrap().scope.is_none());
        assert!(deliver(&mut engine, helper::Detail::Provider(provider())).is_err());
        deliver(&mut engine, helper::Detail::ProviderScope(scope())).unwrap();
        let commands = deliver(&mut engine, helper::Detail::Provider(provider())).unwrap();
        assert!(
            matches!(&commands[..], [(request, helper::Action::Begin { .. })] if *request == id(1))
        );
        let commands = deliver(
            &mut engine,
            helper::Detail::Refused("actual deliberate native open refused".into()),
        )
        .unwrap();
        assert!(
            matches!(&commands[..], [(request, helper::Action::Stop { transfer: None })] if *request == id(1))
        );
        assert_eq!(engine.model.snapshot().transfers[0].phase, Phase::Starting);
        assert!(engine.model.snapshot().transfers[0].stop_requested);
        assert_eq!(
            engine.notice.as_deref(),
            Some("actual deliberate native open refused")
        );
        assert!(!engine.files[&id(1)].finished);
    }
}

#[test]
fn begin_follows_actual_source_provider_and_model_admission() {
    let mut engine = engine();
    assert!(engine.model.snapshot().transfers.is_empty());
    admitted(&mut engine);
    assert!(engine.model.snapshot().transfers.is_empty());
    assert!(engine.files[&id(1)].source.is_some());
    deliver(&mut engine, helper::Detail::ProviderScope(scope())).unwrap();
    let commands = deliver(&mut engine, helper::Detail::Provider(provider())).unwrap();
    assert!(matches!(&commands[..], [(_, helper::Action::Begin { .. })]));
    assert_eq!(engine.model.snapshot().transfers[0].phase, Phase::Starting);
    assert!(engine.files[&id(1)].domain_admitted);
}

#[test]
fn helper_open_of_a_replaced_inode_cannot_reach_begin() {
    let mut engine = engine();
    let mut wrong = source();
    wrong.inode += 1;
    assert!(deliver(
        &mut engine,
        helper::Detail::Admitted {
            source: wrong,
            send_unavailable: String::new(),
            receive_unavailable: String::new()
        }
    )
    .is_err());
    assert!(engine.model.snapshot().transfers.is_empty());
    assert!(engine.files[&id(1)].source.is_none());
}

#[test]
fn event_sequence_foreign_requests_and_foreign_transfer_identity_are_refused() {
    let mut engine = bound();
    let before = engine.model.snapshot();
    let mut stale = event(&engine, helper::Detail::StopRequested);
    stale.serial -= 1;
    assert!(engine.event(stale).is_err());
    let mut foreign = event(&engine, helper::Detail::StopRequested);
    foreign.request = id(2);
    assert!(engine.event(foreign).is_err());
    let mut wrong = transfer();
    wrong.incarnation += 1;
    assert!(deliver(
        &mut engine,
        helper::Detail::Progress {
            transfer: wrong,
            progress: Progress {
                transferred: 1,
                total: Some(10)
            }
        }
    )
    .is_err());
    assert_eq!(engine.model.snapshot(), before);
}

#[test]
fn provider_identity_cannot_change_within_an_actor() {
    let mut engine = starting();
    engine.add(id(2), device(), admission());
    let mut second = source();
    second.lease = 2;
    let serial = engine.actor.as_ref().unwrap().serial + 1;
    engine
        .event(helper::Event {
            version: 1,
            request: id(2),
            serial,
            detail: helper::Detail::Admitted {
                source: second,
                send_unavailable: String::new(),
                receive_unavailable: String::new(),
            },
        })
        .unwrap();
    let mut wrong = provider();
    wrong.bus_epoch += 1;
    assert!(engine
        .event(helper::Event {
            version: 1,
            request: id(2),
            serial: serial + 1,
            detail: helper::Detail::Provider(wrong)
        })
        .is_err());
    assert_eq!(engine.model.snapshot().transfers.len(), 1);
}

#[test]
fn cancellation_acknowledgement_is_not_a_terminal_or_cleanup_receipt() {
    let mut engine = bound();
    let commands = engine
        .request(Request::Stop {
            transfer: transfer(),
        })
        .unwrap();
    assert!(
        matches!(&commands[..], [(_, helper::Action::Stop { transfer: Some(t) })] if *t == transfer())
    );
    deliver(&mut engine, helper::Detail::CancelAcknowledged(transfer())).unwrap();
    assert_eq!(engine.model.snapshot().transfers[0].phase, Phase::Stopping);
    assert!(engine.files[&id(1)].result.is_none());
    assert!(engine.files[&id(1)].cleanup.is_none());
    let cancelled = helper::NativeResult::Cancelled { transferred: 2 };
    deliver(&mut engine, helper::Detail::Settling(cancelled.clone())).unwrap();
    assert!(matches!(
        engine.model.snapshot().transfers[0].phase,
        Phase::Cleaning { .. }
    ));
    deliver(&mut engine, helper::Detail::Finished(cancelled)).unwrap();
    assert_eq!(
        engine.model.snapshot().transfers[0].phase,
        Phase::Finished(Outcome::Cancelled { transferred: 2 })
    );
}

#[test]
fn close_stops_starting_work_and_a_late_bound_receives_its_exact_stop() {
    let mut engine = starting();
    let commands = engine.stop_all().unwrap();
    assert!(
        matches!(&commands[..], [(request, helper::Action::Stop { transfer: None })] if *request == id(1))
    );
    let commands = deliver(&mut engine, helper::Detail::Bound(transfer())).unwrap();
    assert!(
        matches!(&commands[..], [(_, helper::Action::Stop { transfer: Some(t) })] if *t == transfer())
    );
    assert_eq!(engine.model.snapshot().transfers[0].phase, Phase::Stopping);
}

#[test]
fn complete_report_keeps_advertised_size_separate_from_observed_progress() {
    let engine = finished();
    assert_eq!(
        engine.model.snapshot().transfers[0].phase,
        Phase::Finished(Outcome::SentReported {
            advertised_size: 10,
            observed_transferred: 4
        })
    );
    assert!(engine.actor.is_some());
    assert!(engine.files[&id(1)].finished);
}

#[test]
fn receive_directory_acquisition_is_exact_and_preparation_cannot_substitute_for_it() {
    let mut engine = receive_engine();
    deliver(&mut engine, helper::Detail::ProviderScope(scope())).unwrap();
    let state = shared(engine);
    let (mut held, drops) = pins();
    let mut wrong = directory();
    wrong.inode += 1;
    for detail in [
        helper::ReceiveDetail::DirectoryAcquired { directory: wrong },
        helper::ReceiveDetail::Prepared {
            provider: provider(),
            bluez: device().bluez,
            directory: directory(),
            incoming_owner: 71,
        },
    ] {
        let observed = event(&lock(&state).engine, helper::Detail::Receive(detail));
        assert!(update(&state, &mut FakeNative::default(), observed).is_err());
        assert_eq!(drops.get(), 0);
    }
    let observed = event(
        &lock(&state).engine,
        helper::Detail::Receive(helper::ReceiveDetail::DirectoryAcquired {
            directory: directory(),
        }),
    );
    let receipt = update(&state, &mut FakeNative::default(), observed).unwrap();
    assert_eq!(receipt, Receipt::Acquired(id(1)));
    assert!(!release_pins(&mut held, receipt));
    assert_eq!(drops.get(), 1);
    assert!(lock(&state).engine.model.snapshot().receive.is_none());
}

#[test]
fn provider_scope_is_actor_bound_and_never_grants_model_support() {
    let mut wrong_actor = scope();
    wrong_actor.actor = id(2);
    let mut wrong_inode = scope();
    wrong_inode.inode = 0;
    let mut wrong_provider = scope();
    wrong_provider.provider.unique_owner = "unverified".into();
    for scope in [wrong_actor, wrong_inode, wrong_provider] {
        let mut engine = receive_engine();
        assert!(deliver(&mut engine, helper::Detail::ProviderScope(scope)).is_err());
        assert!(engine.actor.as_ref().unwrap().scope.is_none());
        assert!(engine.model.snapshot().provider.is_none());
    }
    let mut engine = receive_engine();
    engine.support.receive_unavailable = Some("local native fence".into());
    deliver(&mut engine, helper::Detail::ProviderScope(scope())).unwrap();
    assert!(engine.model.snapshot().provider.is_none());
    assert!(engine.model.snapshot().receive.is_none());
    assert_eq!(
        engine.view().receive_unavailable.as_deref(),
        Some("local native fence")
    );
    assert!(deliver(&mut engine, helper::Detail::ProviderScope(scope())).is_err());
}

#[test]
fn receive_prepared_and_ready_have_separate_exact_authority() {
    let mut engine = prepared_receive();
    assert_eq!(engine.model.snapshot().receive, Some(consent()));
    assert!(!engine.model.snapshot().receive_ready);
    let mut wrong = consent();
    wrong.directory.inode += 1;
    assert!(receive_deliver(&mut engine, id(1), helper::ReceiveDetail::Ready(wrong)).is_err());
    assert!(!engine.model.snapshot().receive_ready);
    receive_deliver(&mut engine, id(1), helper::ReceiveDetail::Ready(consent())).unwrap();
    assert!(engine.model.snapshot().receive_ready);
    assert!(receive_deliver(&mut engine, id(1), helper::ReceiveDetail::Ready(consent())).is_err());
}

#[test]
fn serialized_receive_metadata_cannot_remove_the_local_native_fence() {
    let mut engine = receive_engine();
    engine.support.receive_unavailable = Some("local receive fence".into());
    deliver(&mut engine, helper::Detail::ProviderScope(scope())).unwrap();
    receive_deliver(
        &mut engine,
        id(1),
        helper::ReceiveDetail::DirectoryAcquired {
            directory: directory(),
        },
    )
    .unwrap();
    let commands = receive_deliver(
        &mut engine,
        id(1),
        helper::ReceiveDetail::Prepared {
            provider: provider(),
            bluez: device().bluez,
            directory: directory(),
            incoming_owner: 71,
        },
    )
    .unwrap();
    assert!(
        matches!(&commands[..], [(_, helper::Action::Receive(helper::ReceiveAction::End { consent: actual }))] if *actual == id(1))
    );
    assert!(engine.model.snapshot().receive.is_none());
    assert_eq!(
        engine.view().receive_unavailable.as_deref(),
        Some("local receive fence")
    );
}

#[test]
fn receive_owner_header_and_bluetooth_identity_cannot_be_retargeted() {
    let mut engine = ready_receive();
    let before = engine.model.snapshot();
    let mut wrong_owner = offer();
    wrong_owner.transfer.request.owner += 1;
    let mut wrong_provider = offer();
    wrong_provider.transfer.provider.bus_epoch += 1;
    let mut wrong_bluez = offer();
    wrong_bluez.transfer.device.bluez.bus_epoch += 1;
    for offer in [wrong_owner, wrong_provider, wrong_bluez] {
        let request = offer.transfer.request;
        assert!(
            receive_deliver(&mut engine, request, helper::ReceiveDetail::Offer(offer)).is_err()
        );
        assert_eq!(engine.model.snapshot(), before);
    }
    assert!(receive_deliver(&mut engine, id(1), helper::ReceiveDetail::Offer(offer())).is_err());
    receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Offer(offer()),
    )
    .unwrap();
    assert!(receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Offer(offer())
    )
    .is_err());
    assert_eq!(engine.model.snapshot().transfers.len(), 1);
}

#[test]
fn stop_before_receive_begin_waits_for_actual_retirement_without_fabricating_ready() {
    let mut engine = receive_engine();
    let commands = engine
        .request(Request::StopStarting { request: id(1) })
        .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Receive(helper::ReceiveAction::End { .. })
        )]
    ));
    deliver(&mut engine, helper::Detail::ProviderScope(scope())).unwrap();
    receive_deliver(
        &mut engine,
        id(1),
        helper::ReceiveDetail::DirectoryAcquired {
            directory: directory(),
        },
    )
    .unwrap();
    assert!(receive_deliver(
        &mut engine,
        id(1),
        helper::ReceiveDetail::Prepared {
            provider: provider(),
            bluez: device().bluez,
            directory: directory(),
            incoming_owner: 71,
        }
    )
    .unwrap()
    .is_empty());
    assert!(engine.model.snapshot().receive.is_none());
    deliver_ended(&mut engine, Ok(())).unwrap();
    assert!(engine.receiving[&id(1)].ended);
    assert!(engine.owned_work_finished());
    assert!(!engine.model.has_native_work());
}

#[test]
fn failed_receive_retirement_remains_owned_until_an_exact_retry_receipt() {
    let mut engine = ready_receive();
    engine
        .request(Request::DisableReceive { consent: id(1) })
        .unwrap();
    receive_deliver(
        &mut engine,
        id(1),
        helper::ReceiveDetail::Ended {
            consent: id(1),
            result: Err("controlled unregister failure".into()),
        },
    )
    .unwrap();
    assert!(!engine.receiving[&id(1)].ended);
    assert!(engine.model.has_native_work());
    assert!(deliver(
        &mut engine,
        helper::Detail::ProviderSettled(settlement(Some(provider())))
    )
    .is_err());
    let commands = engine
        .request(Request::RetryReceiveCleanup { consent: id(1) })
        .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Receive(helper::ReceiveAction::End { .. })
        )]
    ));
    deliver_ended(&mut engine, Ok(())).unwrap();
    assert!(engine.receiving[&id(1)].ended);
    assert!(!engine.model.has_native_work());
}

#[test]
fn received_data_retention_is_not_disposition_or_actor_finalization() {
    let mut engine = approved_receive();
    let commands = receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Data {
            transfer: offer().transfer,
            data: data(false),
            provider_failed: false,
        },
    )
    .unwrap();
    let (ticket, retained) = engine.incoming[&incoming_id()].cleanup.unwrap();
    assert!(retained);
    assert!(
        matches!(&commands[..], [(_, helper::Action::Receive(helper::ReceiveAction::Cleanup { retain: true, stage: Some(stage), attempt, .. }))] if *stage == data(false).stage && *attempt == ticket.attempt)
    );
    for (attempt, retained) in [(ticket.attempt + 1, true), (ticket.attempt, false)] {
        assert!(receive_deliver(
            &mut engine,
            incoming_id(),
            helper::ReceiveDetail::Cleanup {
                transfer: offer().transfer,
                attempt,
                retained,
                result: Ok(()),
            }
        )
        .is_err());
    }
    deliver_cleanup_retained(&mut engine, ticket.attempt, Ok(())).unwrap();
    assert!(matches!(
        engine.model.snapshot().transfers[0].phase,
        Phase::Retained { .. }
    ));
    assert!(!engine.incoming[&incoming_id()].finished);
    assert!(!engine.owned_work_finished());
    assert!(engine.model.has_native_work());
    assert!(deliver(
        &mut engine,
        helper::Detail::ProviderSettled(settlement(Some(provider())))
    )
    .is_err());
}

#[test]
fn stock_provider_complete_claim_is_refused_without_normalizing_its_receipt() {
    for failed in [false, true] {
        let mut engine = approved_receive();
        let before = engine.model.snapshot();
        assert!(receive_deliver(
            &mut engine,
            incoming_id(),
            helper::ReceiveDetail::Data {
                transfer: offer().transfer,
                data: data(true),
                provider_failed: failed,
            }
        )
        .is_err());
        assert_eq!(engine.model.snapshot(), before);
        assert!(engine.actor.is_some());
        assert!(!engine.incoming[&incoming_id()].finished);
        assert!(engine.incoming[&incoming_id()].cleanup.is_none());
    }
}

#[test]
fn failure_after_authorization_cannot_discard_an_unclosed_stage() {
    let mut engine = approved_receive();
    let before = engine.model.snapshot();
    assert!(engine.view().receive_cleanup_requests.is_empty());
    let commands = receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Failed {
            transfer: offer().transfer,
            reason: "The stage could not yet be quiesced.".into(),
        },
    )
    .unwrap();
    assert!(commands.is_empty());
    assert_eq!(engine.model.snapshot(), before);
    assert!(engine.incoming[&incoming_id()].cleanup.is_none());
    assert!(engine.incoming[&incoming_id()].close_error.is_some());
    assert_eq!(engine.view().receive_cleanup_requests, vec![incoming_id()]);
    assert!(engine.model.has_native_work());
    let commands = engine
        .request(Request::RetryCleanup {
            request: incoming_id(),
        })
        .unwrap();
    assert!(
        matches!(&commands[..], [(request, helper::Action::RetryCleanup)] if *request == incoming_id())
    );
    deliver_data_after_failure(&mut engine, data(false)).unwrap();
    assert!(engine.incoming[&incoming_id()].close_error.is_none());
    assert!(engine.view().receive_cleanup_requests.is_empty());
    assert!(matches!(
        engine.model.snapshot().transfers[0].phase,
        Phase::Retaining { .. }
    ));
}

#[test]
fn approval_expiry_race_cancels_exact_work_and_waits_for_actual_data() {
    let mut engine = approved_receive();
    let commands = receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::OfferEnded {
            offer: offer(),
            reason: "The pending callback expired while approval was in flight.".into(),
        },
    )
    .unwrap();
    assert!(
        matches!(&commands[..], [(_, helper::Action::Receive(helper::ReceiveAction::Cancel { transfer }))] if *transfer == offer().transfer)
    );
    assert!(engine.incoming[&incoming_id()].cleanup.is_none());
    assert!(matches!(
        engine.model.snapshot().transfers[0].phase,
        Phase::Stopping
    ));
    let commands = receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Data {
            transfer: offer().transfer,
            data: data(false),
            provider_failed: true,
        },
    )
    .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Receive(helper::ReceiveAction::Cleanup { retain: true, .. })
        )]
    ));
    assert!(matches!(
        engine.model.snapshot().transfers[0].phase,
        Phase::Retaining {
            reason: protocol::RetainedReason::Stopped,
            ..
        }
    ));
}

#[test]
fn only_exact_never_granted_proof_can_clean_an_approved_empty_reservation() {
    let mut engine = approved_receive();
    let mut wrong = offer();
    wrong.authorization_serial += 1;
    assert!(receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::AuthorizationFailed {
            offer: wrong,
            reason: "not this callback".into(),
        }
    )
    .is_err());
    assert!(engine.incoming[&incoming_id()].cleanup.is_none());
    let commands = receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::AuthorizationFailed {
            offer: offer(),
            reason: "Native proof: filename reply was never attempted.".into(),
        },
    )
    .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Receive(helper::ReceiveAction::Cleanup {
                stage: None,
                retain: false,
                ..
            })
        )]
    ));
    assert!(!engine.incoming[&incoming_id()].finished);
    let mut observed = approved_receive();
    receive_deliver(
        &mut observed,
        incoming_id(),
        helper::ReceiveDetail::Progress {
            transfer: offer().transfer,
            progress: Progress {
                transferred: 1,
                total: Some(10),
            },
        },
    )
    .unwrap();
    assert!(receive_deliver(
        &mut observed,
        incoming_id(),
        helper::ReceiveDetail::AuthorizationFailed {
            offer: offer(),
            reason: "contradicts observed data".into(),
        }
    )
    .is_err());
    assert!(observed.incoming[&incoming_id()].cleanup.is_none());
}

#[test]
fn receive_cleanup_retry_keeps_an_exact_attempt_and_retention_disposition() {
    let mut engine = approved_receive();
    deliver_data(&mut engine, data(false)).unwrap();
    let (old, _) = engine.incoming[&incoming_id()].cleanup.unwrap();
    receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Cleanup {
            transfer: offer().transfer,
            attempt: old.attempt,
            retained: true,
            result: Err("controlled stage removal failure".into()),
        },
    )
    .unwrap();
    let commands = engine
        .request(Request::RetryCleanup {
            request: incoming_id(),
        })
        .unwrap();
    let (current, _) = engine.incoming[&incoming_id()].cleanup.unwrap();
    assert_ne!(current, old);
    assert!(
        matches!(&commands[..], [(_, helper::Action::Receive(helper::ReceiveAction::Cleanup { attempt, retain: true, .. }))] if *attempt == current.attempt)
    );
    assert!(receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Cleanup {
            transfer: offer().transfer,
            attempt: old.attempt,
            retained: true,
            result: Ok(())
        }
    )
    .is_err());
    assert!(!engine.incoming[&incoming_id()].finished);
    receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Cleanup {
            transfer: offer().transfer,
            attempt: current.attempt,
            retained: true,
            result: Ok(()),
        },
    )
    .unwrap();
    assert!(!engine.incoming[&incoming_id()].finished);
    assert!(matches!(
        engine.model.snapshot().transfers[0].phase,
        Phase::Retained { .. }
    ));
}

#[test]
fn a_rejected_callback_needs_explicit_watch_release_before_final_accounting() {
    let mut engine = ready_receive();
    let mut rejected = offer();
    rejected.remote_name = "../unapproved".into();
    let commands = receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Offer(rejected.clone()),
    )
    .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Receive(helper::ReceiveAction::Reject { .. })
        )]
    ));
    assert!(engine.model.snapshot().transfers.is_empty());
    assert!(receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::RejectedReleased(rejected.clone())
    )
    .is_err());
    let commands = receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::OfferEnded {
            offer: rejected.clone(),
            reason: "explicit rejection retired".into(),
        },
    )
    .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Receive(helper::ReceiveAction::ReleaseRejected { .. })
        )]
    ));
    assert!(!engine.incoming[&incoming_id()].finished);
    receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::RejectedReleased(rejected),
    )
    .unwrap();
    assert!(engine.incoming[&incoming_id()].finished);
}

#[test]
fn expired_admitted_offer_requires_cleanup_without_rejecting_the_callback_twice() {
    let mut engine = ready_receive();
    receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Offer(offer()),
    )
    .unwrap();
    let commands = receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::OfferEnded {
            offer: offer(),
            reason: "authorization expired".into(),
        },
    )
    .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Receive(helper::ReceiveAction::Cleanup {
                stage: None,
                retain: false,
                ..
            })
        )]
    ));
    assert!(!engine.incoming[&incoming_id()].finished);
    assert!(matches!(
        engine.model.snapshot().transfers[0].phase,
        Phase::Cleaning { .. }
    ));
}

#[test]
fn saved_ambiguous_data_preserves_its_original_completeness_and_directory() {
    let mut engine = approved_receive();
    deliver_data(&mut engine, data(false)).unwrap();
    let ticket = engine.incoming[&incoming_id()].cleanup.unwrap().0;
    deliver_cleanup_retained(&mut engine, ticket.attempt, Ok(())).unwrap();
    let before = engine.model.snapshot();
    let mut wrong = destination();
    wrong.directory.inode += 1;
    assert!(engine
        .request(Request::SaveReceivedData {
            transfer: offer().transfer,
            stage: data(false).stage,
            destination: wrong
        })
        .is_err());
    assert_eq!(engine.model.snapshot(), before);
    let commands = engine
        .request(Request::SaveReceivedData {
            transfer: offer().transfer,
            stage: data(false).stage,
            destination: destination(),
        })
        .unwrap();
    assert!(
        matches!(&commands[..], [(_, helper::Action::Receive(helper::ReceiveAction::Publish { data: actual, .. }))] if *actual == data(false))
    );
    receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Publication {
            transfer: offer().transfer,
            result: helper::NativePublication::Published { bytes: 10 },
        },
    )
    .unwrap();
    let ticket = engine.incoming[&incoming_id()].cleanup.unwrap().0;
    deliver_cleanup_discarded(&mut engine, ticket.attempt, Ok(())).unwrap();
    assert!(
        matches!(&engine.model.snapshot().transfers[0].phase, Phase::Finished(Outcome::SavedReceivedData { completeness: protocol::Completeness::Unconfirmed { .. }, bytes: 10, destination: actual }) if *actual == destination())
    );
}

#[test]
fn committed_explicit_save_wins_a_stop_without_claiming_early_cleanup() {
    let mut engine = retained_receive();
    let commands = engine
        .request(Request::SaveReceivedData {
            transfer: offer().transfer,
            stage: data(false).stage,
            destination: destination(),
        })
        .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Receive(helper::ReceiveAction::Publish { .. })
        )]
    ));
    let commands = engine
        .request(Request::Stop {
            transfer: offer().transfer,
        })
        .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Receive(helper::ReceiveAction::CancelPublication { .. })
        )]
    ));
    receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Publication {
            transfer: offer().transfer,
            result: helper::NativePublication::Published { bytes: 10 },
        },
    )
    .unwrap();
    assert!(matches!(
        &engine.model.snapshot().transfers[0].phase,
        Phase::Cleaning {
            outcome: Outcome::SavedReceivedData {
                bytes: 10,
                completeness: protocol::Completeness::Unconfirmed { .. },
                ..
            },
            ..
        }
    ));
    assert!(!engine.incoming[&incoming_id()].finished);
    let ticket = engine.incoming[&incoming_id()].cleanup.unwrap().0;
    deliver_cleanup_discarded(&mut engine, ticket.attempt, Ok(())).unwrap();
    assert!(matches!(
        &engine.model.snapshot().transfers[0].phase,
        Phase::Finished(Outcome::SavedReceivedData {
            bytes: 10,
            completeness: protocol::Completeness::Unconfirmed { .. },
            ..
        })
    ));
}

#[test]
fn close_revokes_receive_before_a_late_ready_observation() {
    let mut engine = prepared_receive();
    let commands = engine.stop_all().unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Receive(helper::ReceiveAction::End { .. })
        )]
    ));
    assert!(engine.model.snapshot().receive.is_none());
    assert!(!engine.model.snapshot().receive_ready);
    assert!(
        receive_deliver(&mut engine, id(1), helper::ReceiveDetail::Ready(consent()))
            .unwrap()
            .is_empty()
    );
    assert!(!engine.model.snapshot().receive_ready);
    assert!(!engine.receiving[&id(1)].ended);
    deliver_ended(&mut engine, Ok(())).unwrap();
    assert!(engine.model.snapshot().retiring_receive.is_none());
    assert!(engine.owned_work_finished());
}

#[test]
fn early_agent_retirement_error_is_retained_until_the_model_requests_its_receipt() {
    let mut engine = approved_receive();
    let commands = engine
        .request(Request::DisableReceive { consent: id(1) })
        .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Receive(helper::ReceiveAction::End { .. })
        )]
    ));
    assert!(!engine.receiving[&id(1)].unregister_waiting);
    receive_deliver(
        &mut engine,
        id(1),
        helper::ReceiveDetail::Ended {
            consent: id(1),
            result: Err("registration still owned".into()),
        },
    )
    .unwrap();
    assert!(!engine.receiving[&id(1)].ended);
    assert!(engine.receiving[&id(1)]
        .end_result
        .as_ref()
        .unwrap()
        .is_err());
    deliver_data(&mut engine, data(false)).unwrap();
    let ticket = engine.incoming[&incoming_id()].cleanup.unwrap().0;
    assert!(receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Cleanup {
            transfer: offer().transfer,
            attempt: ticket.attempt,
            retained: true,
            result: Ok(())
        }
    )
    .unwrap()
    .is_empty());
    assert_eq!(
        engine.model.snapshot().agent_error.as_deref(),
        Some("registration still owned")
    );
    assert!(!engine.receiving[&id(1)].ended);
    let commands = engine
        .request(Request::RetryReceiveCleanup { consent: id(1) })
        .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Receive(helper::ReceiveAction::End { .. })
        )]
    ));
}

#[test]
fn chosen_directory_keeps_its_original_fd_after_rename_and_path_replacement() {
    use seeddesk_app_services::{file_question::SelectedFiles, test_support::Directory};
    let fixture = Directory::new("obex-held-receive-worker");
    let chosen = fixture.join("chosen");
    std::fs::create_dir(&chosen).unwrap();
    let selected =
        SelectedFiles::capture(std::slice::from_ref(&chosen), SelectionKind::Directory, 0).unwrap();
    let (receipt, file) = selected.into_opened().pop().unwrap();
    let moved = fixture.join("moved");
    std::fs::rename(&chosen, &moved).unwrap();
    std::fs::create_dir(&chosen).unwrap();
    assert_eq!(
        directory_for_held(&receipt, &file).unwrap(),
        file.as_raw_fd()
    );
    let replacement = ReadFile::open(&chosen).unwrap();
    assert!(directory_for_held(&receipt, &replacement).is_err());
    std::fs::remove_dir(&moved).unwrap();
    assert!(directory_for_held(&receipt, &file).is_ok());
}

#[test]
fn receive_terminal_model_and_provider_observation_precede_exact_actor_reap() {
    let mut engine = ready_receive();
    engine
        .request(Request::DisableReceive { consent: id(1) })
        .unwrap();
    deliver_ended(&mut engine, Ok(())).unwrap();
    deliver(
        &mut engine,
        helper::Detail::ProviderSettled(settlement(Some(provider()))),
    )
    .unwrap();
    let state = shared(engine);
    let observed = Arc::clone(&state);
    let mut native = FakeNative {
        on_reap: Some(Box::new(move || {
            let state = observed
                .try_lock()
                .expect("receive actor reap must not hold model lock");
            assert!(state.engine.model.snapshot().retiring_receive.is_none());
            assert_eq!(state.engine.model.snapshot().provider_settlements.len(), 1);
            assert!(state.engine.owned_work_finished());
        })),
        ..FakeNative::default()
    };
    let observed = event(&lock(&state).engine, helper::Detail::ActorFinished);
    assert_eq!(
        update(&state, &mut native, observed).unwrap(),
        Receipt::Reaped
    );
    assert!(lock(&state).engine.receiving.is_empty());
    assert!(!lock(&state).engine.model.has_native_work());
}

#[test]
fn kept_result_is_applied_before_adoption_without_releasing_the_native_ledger() {
    let mut engine = pending_adoption();
    assert!(
        matches!(&engine.model.snapshot().transfers[0].phase, Phase::Finished(Outcome::KeptReceivedData { data: actual, recovery }) if *actual == data(false) && *recovery == custody().recovery)
    );
    assert!(!engine.incoming[&incoming_id()].finished);
    // A kept model outcome does not itself authorize retry while the exact
    // adoption is still pending and no native error has been observed.
    assert!(engine.view().receive_cleanup_requests.is_empty());
    assert!(engine
        .request(Request::Acknowledge {
            request: incoming_id()
        })
        .is_err());
    assert!(deliver(
        &mut engine,
        helper::Detail::ProviderSettled(settlement(Some(provider())))
    )
    .is_err());
    let attempt = engine.incoming[&incoming_id()]
        .adoption
        .as_ref()
        .unwrap()
        .0
        .attempt;
    receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::KeptAdopted {
            attempt,
            receipt: custody(),
            result: Ok(()),
        },
    )
    .unwrap();
    assert!(engine.incoming[&incoming_id()].finished);
    assert!(engine.incoming[&incoming_id()].adoption.is_none());
}

#[test]
fn close_then_late_data_retains_and_keeps_the_original_received_bytes() {
    let mut engine = approved_receive();
    let commands = engine.stop_all().unwrap();
    assert!(commands.iter().any(|(_, action)| matches!(action,
        helper::Action::Receive(helper::ReceiveAction::Cancel { transfer }) if *transfer == offer().transfer)));
    deliver_data_after_failure(&mut engine, data(false)).unwrap();
    assert!(matches!(
        engine.model.snapshot().transfers[0].phase,
        Phase::Retaining {
            reason: protocol::RetainedReason::Stopped,
            ..
        }
    ));
    let ticket = engine.incoming[&incoming_id()].cleanup.unwrap().0;
    let commands = receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Cleanup {
            transfer: offer().transfer,
            attempt: ticket.attempt,
            retained: true,
            result: Ok(()),
        },
    )
    .unwrap();
    assert!(commands.iter().any(|(_, action)| matches!(
        action,
        helper::Action::Receive(helper::ReceiveAction::Keep { .. })
    )));
    assert_eq!(
        engine.model.snapshot().transfers[0].received,
        Some(data(false))
    );
    assert!(matches!(
        engine.model.snapshot().transfers[0].phase,
        Phase::Keeping { .. }
    ));
    assert!(!engine.incoming[&incoming_id()].finished);
}

#[test]
fn zero_byte_unconfirmed_receipt_remains_exact_through_keep_after_size_conflict() {
    let mut engine = approved_receive();
    let mut original = data(false);
    original.stage.bytes = 0;
    receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Data {
            transfer: offer().transfer,
            data: original.clone(),
            provider_failed: true,
        },
    )
    .unwrap();
    let snapshot = engine.model.snapshot();
    assert!(snapshot.transfers[0].receive_size_conflict);
    assert_eq!(snapshot.transfers[0].received, Some(original.clone()));
    let ticket = engine.incoming[&incoming_id()].cleanup.unwrap().0;
    deliver_cleanup_retained(&mut engine, ticket.attempt, Ok(())).unwrap();
    engine
        .request(Request::KeepReceivedData {
            transfer: offer().transfer,
            stage: original.stage.clone(),
        })
        .unwrap();
    let ticket = engine.incoming[&incoming_id()].keep.unwrap();
    let mut receipt = custody();
    receipt.data = original.clone();
    receipt.recovery.bytes = 0;
    receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Kept {
            transfer: offer().transfer,
            attempt: ticket.attempt,
            result: Box::new(Ok(receipt)),
        },
    )
    .unwrap();
    assert!(matches!(&engine.model.snapshot().transfers[0].phase,
        Phase::Finished(Outcome::KeptReceivedData { data, .. }) if *data == original));
    assert!(!engine.incoming[&incoming_id()].finished);
}

#[test]
fn kept_receipt_cannot_change_its_actor_scope_payload_or_completeness() {
    let mut wrong_launch = custody();
    wrong_launch.recovery.launch = id(2);
    let mut wrong_scope = custody();
    wrong_scope.recovery.scope_inode += 1;
    let mut wrong_bytes = custody();
    wrong_bytes.recovery.bytes += 1;
    let mut wrong_data = custody();
    wrong_data.data.completeness = protocol::Completeness::Confirmed;
    let mut wrong_record = custody();
    wrong_record.recovery.record = "../record".into();
    for receipt in [
        wrong_launch,
        wrong_scope,
        wrong_bytes,
        wrong_data,
        wrong_record,
    ] {
        let mut engine = pending_keep();
        let before = engine.model.snapshot();
        let attempt = engine.incoming[&incoming_id()].keep.unwrap().attempt;
        assert!(receive_deliver(
            &mut engine,
            incoming_id(),
            helper::ReceiveDetail::Kept {
                transfer: offer().transfer,
                attempt,
                result: Box::new(Ok(receipt))
            }
        )
        .is_err());
        assert_eq!(engine.model.snapshot(), before);
        assert!(!engine.incoming[&incoming_id()].finished);
        assert!(engine.incoming[&incoming_id()].adoption.is_none());
    }
}

#[test]
fn failed_durable_keep_requires_a_fresh_exact_model_ticket() {
    let mut engine = pending_keep();
    let old = engine.incoming[&incoming_id()].keep.unwrap();
    receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Kept {
            transfer: offer().transfer,
            attempt: old.attempt,
            result: Box::new(Err("controlled custody failure".into())),
        },
    )
    .unwrap();
    assert!(matches!(
        engine.model.snapshot().transfers[0].phase,
        Phase::Keeping { error: Some(_) }
    ));
    assert!(engine.incoming[&incoming_id()].adoption.is_none());
    let commands = engine
        .request(Request::RetryCleanup {
            request: incoming_id(),
        })
        .unwrap();
    let current = engine.incoming[&incoming_id()].keep.unwrap();
    assert_ne!(old, current);
    assert!(
        matches!(&commands[..], [(_, helper::Action::Receive(helper::ReceiveAction::Keep { attempt, .. }))] if *attempt == current.attempt)
    );
    assert!(receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Kept {
            transfer: offer().transfer,
            attempt: old.attempt,
            result: Box::new(Ok(custody()))
        }
    )
    .is_err());
    assert!(!engine.incoming[&incoming_id()].finished);
}

#[test]
fn failed_adoption_retries_its_original_receipt_without_reversing_the_model_result() {
    let mut engine = pending_adoption();
    let before = engine.model.snapshot();
    assert!(engine.view().receive_cleanup_requests.is_empty());
    let attempt = engine.incoming[&incoming_id()]
        .adoption
        .as_ref()
        .unwrap()
        .0
        .attempt;
    receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::KeptAdopted {
            attempt,
            receipt: custody(),
            result: Err("controlled adoption failure".into()),
        },
    )
    .unwrap();
    assert_eq!(engine.model.snapshot(), before);
    assert!(!engine.incoming[&incoming_id()].finished);
    assert_eq!(engine.view().receive_cleanup_requests, vec![incoming_id()]);
    let commands = engine
        .request(Request::RetryCleanup {
            request: incoming_id(),
        })
        .unwrap();
    assert!(engine.view().receive_cleanup_requests.is_empty());
    assert!(
        matches!(&commands[..], [(_, helper::Action::Receive(helper::ReceiveAction::AdoptKept { attempt: actual, receipt }))] if *actual == attempt && *receipt == custody())
    );
    assert!(receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::KeptAdopted {
            attempt: attempt + 1,
            receipt: custody(),
            result: Ok(())
        }
    )
    .is_err());
    assert_eq!(engine.model.snapshot(), before);
    receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::KeptAdopted {
            attempt,
            receipt: custody(),
            result: Ok(()),
        },
    )
    .unwrap();
    assert!(engine.incoming[&incoming_id()].finished);
    assert!(engine.view().receive_cleanup_requests.is_empty());
}

#[test]
fn close_keeps_retained_received_data_before_releasing_actual_ownership() {
    let mut engine = retained_receive();
    let commands = engine.stop_all().unwrap();
    assert!(commands.iter().any(|(_, action)| matches!(
        action,
        helper::Action::Receive(helper::ReceiveAction::Keep { .. })
    )));
    assert!(matches!(
        engine.model.snapshot().transfers[0].phase,
        Phase::Keeping { error: None }
    ));
    assert!(!engine.incoming[&incoming_id()].finished);
    assert!(!engine.owned_work_finished());
    assert!(engine.actor.as_ref().unwrap().settlement.is_none());
}

#[test]
fn ipc_loss_during_kept_adoption_retains_unconfirmed_accounting_after_helper_reap() {
    let mut controller = Controller::new(7, RunWorkers::default()).unwrap();
    lock(&controller.shared).engine = pending_adoption();
    let before = lock(&controller.shared).engine.model.snapshot();
    assert!(ipc_failed(
        &controller.shared,
        &mut FakeNative::default(),
        "controlled adoption IPC loss".into()
    ));
    assert!(lock(&controller.shared).engine.actor.is_none());
    assert!(lock(&controller.shared)
        .engine
        .view()
        .receive_cleanup_requests
        .is_empty());
    assert_eq!(
        lock(&controller.shared).engine.model.snapshot().transfers,
        before.transfers
    );
    assert!(lock(&controller.shared)
        .engine
        .model
        .snapshot()
        .provider_settlements
        .is_empty());
    assert!(lock(&controller.shared).engine.incoming[&incoming_id()]
        .adoption
        .is_some());
    assert!(lock(&controller.shared)
        .engine
        .request(Request::RetryCleanup {
            request: incoming_id()
        })
        .is_err());
    assert!(lock(&controller.shared)
        .engine
        .request(Request::Acknowledge {
            request: incoming_id()
        })
        .is_err());
    assert!(controller.busy());
    controller.stop_for_close();
}

#[test]
fn provider_settlement_requires_actual_finished_file_cleanup() {
    let mut active = bound();
    let mut cleaning = bound();
    deliver(&mut cleaning, helper::Detail::Settling(reported())).unwrap();
    for engine in [&mut active, &mut cleaning] {
        let before = engine.model.snapshot();
        assert!(deliver(
            engine,
            helper::Detail::ProviderSettled(settlement(Some(provider())))
        )
        .is_err());
        assert_eq!(engine.model.snapshot(), before);
        assert!(engine.actor.as_ref().unwrap().settlement.is_none());
    }
}

#[test]
fn provider_settlement_refuses_foreign_actor_provider_and_empty_reason() {
    let mut wrong_actor = settlement(Some(provider()));
    wrong_actor.actor = id(2);
    let mut other_provider = provider();
    other_provider.bus_epoch += 1;
    let mut empty_reason = settlement(Some(provider()));
    empty_reason.profile = protocol::ProfileFinalization::Unconfirmed {
        reason: String::new(),
    };
    for receipt in [
        wrong_actor,
        settlement(Some(other_provider)),
        settlement(None),
        empty_reason,
    ] {
        let mut engine = file_finished();
        let before = engine.model.snapshot();
        assert!(deliver(&mut engine, helper::Detail::ProviderSettled(receipt)).is_err());
        assert_eq!(engine.model.snapshot(), before);
        assert!(engine.actor.as_ref().unwrap().settlement.is_none());
    }
}

#[test]
fn profile_uncertainty_is_terminal_without_changing_the_file_outcome() {
    let mut engine = file_finished();
    let outcome = engine.model.snapshot().transfers[0].phase.clone();
    deliver(
        &mut engine,
        helper::Detail::ActorCleanupPending("earlier actual cleanup failure".into()),
    )
    .unwrap();
    let receipt = settlement(Some(provider()));
    assert!(deliver(
        &mut engine,
        helper::Detail::ProviderSettled(receipt.clone())
    )
    .unwrap()
    .is_empty());
    let snapshot = engine.model.snapshot();
    assert_eq!(snapshot.provider_settlements, vec![receipt.clone()]);
    assert_eq!(snapshot.transfers[0].phase, outcome);
    assert_eq!(snapshot.provider, None);
    assert!(!engine.model.has_native_work());
    assert!(engine.actor.as_ref().unwrap().cleanup_error.is_none());
    assert!(engine.actor.is_some(), "helper reap is still owned");
    assert!(deliver(&mut engine, helper::Detail::ProviderSettled(receipt)).is_err());
    assert_eq!(engine.model.snapshot(), snapshot);
}

#[test]
fn file_finished_alone_cannot_authorize_actor_reap() {
    let state = shared(file_finished());
    let mut native = FakeNative::default();
    let final_event = event(&lock(&state).engine, helper::Detail::ActorFinished);
    assert!(update(&state, &mut native, final_event).is_err());
    assert_eq!(native.reaps, 0);
    assert!(lock(&state).engine.actor.is_some());
    assert!(!lock(&state).engine.files.is_empty());
}

#[test]
fn settlement_and_reap_never_clear_a_replacement_provider() {
    let mut engine = file_finished();
    let mut replacement = provider();
    replacement.bus_epoch += 1;
    assert!(engine
        .model
        .provider_changed(Some(replacement.clone()))
        .unwrap()
        .is_empty());
    let receipt = settlement(Some(provider()));
    deliver(
        &mut engine,
        helper::Detail::ProviderSettled(receipt.clone()),
    )
    .unwrap();
    let state = shared(engine);
    let final_event = event(&lock(&state).engine, helper::Detail::ActorFinished);
    assert_eq!(
        update(&state, &mut FakeNative::default(), final_event).unwrap(),
        Receipt::Reaped
    );
    let snapshot = lock(&state).engine.model.snapshot();
    assert_eq!(snapshot.provider, Some(replacement));
    assert_eq!(snapshot.provider_settlements, vec![receipt]);
}

#[test]
fn provider_observation_acknowledgement_is_exact_and_needs_no_native_work() {
    let mut engine = finished();
    engine.reaped().unwrap();
    let before = engine.model.snapshot();
    for (actor, provider) in [(id(2), Some(provider())), (id(1), None)] {
        assert!(engine
            .request(Request::AcknowledgeProvider { actor, provider })
            .is_err());
        assert_eq!(engine.model.snapshot(), before);
    }
    assert!(engine
        .request(Request::AcknowledgeProvider {
            actor: id(1),
            provider: Some(provider()),
        })
        .unwrap()
        .is_empty());
    let snapshot = engine.model.snapshot();
    assert!(snapshot.provider_settlements.is_empty());
    assert_eq!(snapshot.transfers, before.transfers);
    assert!(!engine.model.has_native_work());
    assert!(engine
        .model
        .provider_settled(settlement(Some(provider())))
        .is_err());
}

#[test]
fn final_helper_failure_preserves_a_valid_owned_resource_settlement() {
    let mut engine = finished();
    let mut replacement = provider();
    replacement.bus_epoch += 1;
    engine
        .model
        .provider_changed(Some(replacement.clone()))
        .unwrap();
    let before = engine.model.snapshot();
    let state = shared(engine);
    let mut native = FakeNative {
        fail_termination: true,
        ..FakeNative::default()
    };
    assert!(!ipc_failed(
        &state,
        &mut native,
        "helper wait failed".into()
    ));
    assert!(lock(&state).engine.actor.is_some());
    assert_eq!(lock(&state).engine.model.snapshot(), before);
    native.fail_termination = false;
    assert!(ipc_failed(&state, &mut native, "helper wait retry".into()));
    assert!(lock(&state).engine.actor.is_none());
    assert_eq!(lock(&state).engine.model.snapshot(), before);
    assert!(!lock(&state).engine.model.has_native_work());
}

#[test]
fn cleanup_result_and_ticket_remain_exact_across_retry() {
    let mut engine = bound();
    deliver(&mut engine, helper::Detail::Settling(reported())).unwrap();
    let old = engine.files[&id(1)].cleanup.unwrap();
    deliver(
        &mut engine,
        helper::Detail::CleanupPending("controlled cleanup failure".into()),
    )
    .unwrap();
    let commands = engine
        .request(Request::RetryCleanup { request: id(1) })
        .unwrap();
    assert!(matches!(&commands[..], [(_, helper::Action::RetryCleanup)]));
    let current = engine.files[&id(1)].cleanup.unwrap();
    assert_ne!(current, old);
    assert!(engine.model.cleaned(old, Ok(())).is_err());
    assert!(deliver(
        &mut engine,
        helper::Detail::Finished(helper::NativeResult::Cancelled { transferred: 4 })
    )
    .is_err());
    assert!(!engine.files[&id(1)].finished);
    deliver(&mut engine, helper::Detail::Finished(reported())).unwrap();
    assert!(matches!(
        engine.model.snapshot().transfers[0].phase,
        Phase::Finished(Outcome::SentReported { .. })
    ));
}

#[test]
fn actor_reap_follows_final_model_application_and_keeps_the_controller_lock_free() {
    let state = shared(finished());
    let observed = Arc::clone(&state);
    let mut native = FakeNative {
        on_reap: Some(Box::new(move || {
            let state = observed
                .try_lock()
                .expect("reap must run outside the model lock");
            assert!(matches!(
                state.engine.model.snapshot().transfers[0].phase,
                Phase::Finished(_)
            ));
            assert!(state.engine.actor.is_some());
            assert_eq!(state.engine.model.snapshot().provider_settlements.len(), 1);
        })),
        ..FakeNative::default()
    };
    let final_event = event(&lock(&state).engine, helper::Detail::ActorFinished);
    assert_eq!(
        update(&state, &mut native, final_event).unwrap(),
        Receipt::Reaped
    );
    assert_eq!(native.reaps, 1);
    assert!(lock(&state).engine.actor.is_none());
    assert!(lock(&state).engine.files.is_empty());
}

#[test]
fn premature_actor_completion_and_failed_reap_cannot_release_ownership() {
    let state = shared(bound());
    let mut native = FakeNative::default();
    let final_event = event(&lock(&state).engine, helper::Detail::ActorFinished);
    assert!(update(&state, &mut native, final_event).is_err());
    assert_eq!(native.reaps, 0);
    assert!(lock(&state).engine.actor.is_some());
    let state = shared(finished());
    let mut native = FakeNative {
        fail_reap: true,
        ..FakeNative::default()
    };
    let final_event = event(&lock(&state).engine, helper::Detail::ActorFinished);
    assert!(update(&state, &mut native, final_event).is_err());
    assert_eq!(native.reaps, 1);
    assert!(lock(&state).engine.actor.is_some());
    assert!(!lock(&state).engine.files.is_empty());
}

#[test]
fn ipc_failure_terminates_exact_helper_first_and_never_confirms_native_cleanup() {
    let state = shared(bound());
    let observed = Arc::clone(&state);
    let mut native = FakeNative {
        on_terminate: Some(Box::new(move || {
            let state = observed
                .try_lock()
                .expect("termination must run outside the model lock");
            assert_eq!(state.engine.model.snapshot().provider, Some(provider()));
        })),
        ..FakeNative::default()
    };
    assert!(ipc_failed(
        &state,
        &mut native,
        "controlled IPC loss".into()
    ));
    assert_eq!(native.terminations, 1);
    let mut state = lock(&state);
    assert!(state.engine.actor.is_none());
    assert!(matches!(&state.engine.model.snapshot().transfers[0].phase,
        Phase::Cleaning { outcome: Outcome::Failed { reason: Failure::ProviderLost, .. }, error: Some(error) } if error == IPC_UNCONFIRMED));
    assert!(state
        .engine
        .request(Request::RetryCleanup { request: id(1) })
        .is_err());
}

#[test]
fn failed_helper_termination_retains_exact_actor_until_a_real_reap_receipt() {
    let state = shared(bound());
    let mut native = FakeNative {
        fail_termination: true,
        ..FakeNative::default()
    };
    assert!(!ipc_failed(
        &state,
        &mut native,
        "controlled IPC loss".into()
    ));
    assert!(lock(&state).engine.actor.is_some());
    assert!(!lock(&state).engine.files.is_empty());
    native.fail_termination = false;
    assert!(ipc_failed(&state, &mut native, "controlled retry".into()));
    assert!(lock(&state).engine.actor.is_none());
    assert!(matches!(
        lock(&state).engine.model.snapshot().transfers[0].phase,
        Phase::Cleaning { error: Some(_), .. }
    ));
    assert_eq!(native.terminations, 2);
}

#[test]
fn a_preparation_stop_is_identity_scoped_without_creating_a_transfer() {
    let mut engine = engine();
    engine.model.reserve_request(id(2)).unwrap();
    engine.preparing.insert(
        id(2),
        Pending {
            request: id(2),
            device: device(),
            display_name: "second.txt".into(),
            source_pinned: false,
            problem: None,
        },
    );
    assert!(engine
        .request(Request::StopStarting { request: id(2) })
        .unwrap()
        .is_empty());
    assert!(engine.preparing[&id(2)].problem.is_some());
    assert!(!engine.model.retire_request_reservation(id(2)));
    assert_eq!(
        engine.model.reserve_request(id(2)),
        Err(domain::Refusal::DuplicateRequest)
    );
    assert!(engine.model.snapshot().transfers.is_empty());
    assert!(engine
        .request(Request::StopStarting { request: id(3) })
        .is_err());
    assert!(!engine.files[&id(1)].stopped);
}

#[test]
fn final_view_is_applied_before_the_delivered_completion_token_releases_admission() {
    let mut controller = Controller::new(7, RunWorkers::default()).unwrap();
    let (sender, receiver) = mpsc::channel();
    controller.work.start_foreground(|| receiver).unwrap();
    let final_view = {
        let mut state = lock(&controller.shared);
        state.engine = finished();
        state.engine.reaped().unwrap();
        state.running = false;
        state.engine.view()
    };
    sender
        .send(Finished {
            view: final_view.clone(),
            completion: Completion::Succeeded,
        })
        .ok()
        .unwrap();
    let received = controller.work.try_receive().unwrap();
    assert!(controller.work.is_busy());
    assert!(controller.snapshot().snapshot.transfers.is_empty());
    controller.accept(received.token, received.reply);
    assert_eq!(controller.snapshot(), &final_view);
    assert!(!controller.work.is_busy());
    assert!(!controller.busy());
}

struct Pin(std::rc::Rc<std::cell::Cell<usize>>);

fn metadata_choices(
    count: usize,
) -> (
    seeddesk_app_services::test_support::Directory,
    VecDeque<Intent>,
) {
    use seeddesk_app_services::{file_question::SelectedFiles, test_support::Directory};
    let fixture = Directory::new("obex-metadata-turn");
    fixture.write("chosen.txt", b"held choice");
    let selected =
        SelectedFiles::capture(&[fixture.join("chosen.txt")], SelectionKind::File, 0).unwrap();
    let (selection, file) = selected.into_opened().pop().unwrap();
    let queue = (0..count)
        .map(|offset| {
            Intent::Selected(Box::new(ChosenSend {
                request: id(100 + offset as u64),
                device: device(),
                binding: ServiceBinding {
                    bus_id: "a".repeat(32),
                    owner: device().bluez.unique_owner,
                },
                selection: selection.clone(),
                file: file.try_clone().unwrap(),
                name: "chosen.txt".into(),
            }))
        })
        .collect();
    (fixture, queue)
}

fn chosen_ids(queue: &VecDeque<Intent>) -> Vec<RequestId> {
    queue
        .iter()
        .map(|intent| match intent {
            Intent::Selected(chosen) => chosen.request,
            _ => panic!("controlled selected-file mailbox"),
        })
        .collect()
}

#[test]
fn metadata_turn_retains_extra_choices_and_exposes_a_native_event_opportunity() {
    let (_fixture, queue) = metadata_choices(DISPATCH_TURN + 9);
    let state = shared(bound());
    lock(&state).queue = queue;
    let turn = take_metadata_turn(&mut lock(&state).queue);
    assert_eq!(turn.len(), DISPATCH_TURN);
    assert_eq!(lock(&state).queue.len(), 9);
    assert_eq!(chosen_ids(&turn)[0], id(100));
    let remaining = chosen_ids(&lock(&state).queue);
    assert_eq!(remaining[0], id(100 + DISPATCH_TURN as u64));
    let observed = event(
        &lock(&state).engine,
        helper::Detail::Progress {
            transfer: transfer(),
            progress: Progress {
                transferred: 2,
                total: Some(10),
            },
        },
    );
    assert_eq!(
        update(&state, &mut FakeNative::default(), observed).unwrap(),
        Receipt::Observed
    );
    assert_eq!(
        lock(&state).engine.model.snapshot().transfers[0]
            .progress
            .transferred,
        2
    );
    assert_eq!(chosen_ids(&lock(&state).queue), remaining);
    let next = take_metadata_turn(&mut lock(&state).queue);
    assert_eq!(chosen_ids(&next), remaining);
}

#[test]
fn a_finalized_actor_defers_choices_ahead_of_the_untouched_fifo_tail() {
    let (_fixture, mut queue) = metadata_choices(DISPATCH_TURN + 9);
    let before = chosen_ids(&queue);
    let mut turn = take_metadata_turn(&mut queue);
    let first = turn.pop_front().unwrap();
    turn.push_front(first);
    restore_metadata_turn(&mut queue, turn);
    assert_eq!(chosen_ids(&queue), before);
    assert_eq!(queue.len(), DISPATCH_TURN + 9);
}

#[test]
fn close_revocation_precedes_a_large_unopened_queue_without_reordering_choices() {
    let (_fixture, queue) = metadata_choices(DISPATCH_TURN + 9);
    let before = chosen_ids(&queue);
    let mut controller = Controller::new(7, RunWorkers::default()).unwrap();
    controller.shared = shared(bound());
    lock(&controller.shared).queue = queue;
    controller.stop_for_close();
    let mut turn = take_metadata_turn(&mut lock(&controller.shared).queue);
    assert!(matches!(turn.pop_front(), Some(Intent::StopForClose)));
    let actions = lock(&controller.shared).engine.stop_all().unwrap();
    assert!(actions.iter().any(|(_, action)| matches!(action, helper::Action::Stop { transfer: Some(actual) } if *actual == transfer())));
    let mut choices = chosen_ids(&turn);
    choices.extend(chosen_ids(&lock(&controller.shared).queue));
    assert_eq!(choices, before);
}

impl Drop for Pin {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}
fn pins() -> (
    BTreeMap<RequestId, Pin>,
    std::rc::Rc<std::cell::Cell<usize>>,
) {
    let drops = std::rc::Rc::new(std::cell::Cell::new(0));
    (BTreeMap::from([(id(1), Pin(drops.clone()))]), drops)
}

#[test]
fn an_exact_acquisition_releases_only_its_published_pin() {
    let state = shared(engine());
    let (mut held, drops) = pins();
    held.insert(id(2), Pin(drops.clone()));
    let admitted = event(
        &lock(&state).engine,
        helper::Detail::Admitted {
            source: source(),
            send_unavailable: String::new(),
            receive_unavailable: String::new(),
        },
    );
    let receipt = update(&state, &mut FakeNative::default(), admitted).unwrap();
    assert_eq!(receipt, Receipt::Acquired(id(1)));
    assert!(!release_pins(&mut held, receipt));
    assert_eq!(drops.get(), 1);
    assert!(!held.contains_key(&id(1)));
    assert!(held.contains_key(&id(2)));
    assert!(lock(&state).engine.actor.is_some());
}

fn inspection_engine() -> Engine {
    let mut engine = engine();
    engine.model.retire_request_reservation(id(1));
    engine.checking = Some(id(1));
    engine.files.get_mut(&id(1)).unwrap().device = None;
    engine
}

#[test]
fn source_inspection_releases_only_exact_acquisition_and_waits_for_reap_without_a_send() {
    let state = shared(inspection_engine());
    let (mut held, drops) = pins();
    let mut native = FakeNative::default();
    let acquired = event(
        &lock(&state).engine,
        helper::Detail::Admitted {
            source: source(),
            send_unavailable: String::new(),
            receive_unavailable: String::new(),
        },
    );
    let receipt = update(&state, &mut native, acquired).unwrap();
    assert_eq!(receipt, Receipt::Acquired(id(1)));
    release_pins(&mut held, receipt);
    assert_eq!(drops.get(), 1);
    let inspected = event(
        &lock(&state).engine,
        helper::Detail::SourceInspected {
            context: serde_json::json!({"fixture": true}),
        },
    );
    assert_eq!(
        update(&state, &mut native, inspected).unwrap(),
        Receipt::Observed
    );
    assert!(lock(&state).engine.view().snapshot.transfers.is_empty());
    assert!(lock(&state).engine.exchange_admission().is_err());
    let settled = event(
        &lock(&state).engine,
        helper::Detail::ProviderSettled(ProviderSettlement {
            actor: id(1),
            provider: None,
            profile: protocol::ProfileFinalization::NotAcquired,
        }),
    );
    update(&state, &mut native, settled).unwrap();
    let finished = event(&lock(&state).engine, helper::Detail::ActorFinished);
    assert_eq!(
        update(&state, &mut native, finished).unwrap(),
        Receipt::Reaped
    );
    assert_eq!(native.reaps, 1);
    assert!(lock(&state).engine.checking.is_none());
    assert!(lock(&state).engine.exchange_admission().is_ok());
    assert_eq!(
        lock(&state).engine.view().notice.as_deref(),
        Some("Settings confirmed file access. No data was sent.")
    );
    assert!(
        native.commands.is_empty(),
        "an inspection must never emit Begin or any radio command"
    );
}

#[test]
fn source_inspection_refuses_unacquired_completion_stale_ack_and_provider_admission() {
    for detail in [
        helper::Detail::SourceInspected {
            context: serde_json::Value::Null,
        },
        helper::Detail::Admitted {
            source: SourceId {
                inode: 45,
                ..source()
            },
            send_unavailable: String::new(),
            receive_unavailable: String::new(),
        },
        helper::Detail::Provider(provider()),
    ] {
        let state = shared(inspection_engine());
        let (held, drops) = pins();
        let observed = event(&lock(&state).engine, detail);
        assert!(update(&state, &mut FakeNative::default(), observed).is_err());
        assert_eq!(held.len(), 1);
        assert_eq!(drops.get(), 0);
        assert!(lock(&state).engine.model.snapshot().transfers.is_empty());
    }
}

#[test]
fn source_inspection_never_reports_success_from_completion_without_exact_reap() {
    let state = shared(inspection_engine());
    let mut native = FakeNative {
        fail_reap: true,
        ..FakeNative::default()
    };
    for detail in [
        helper::Detail::Admitted {
            source: source(),
            send_unavailable: String::new(),
            receive_unavailable: String::new(),
        },
        helper::Detail::SourceInspected {
            context: serde_json::Value::Null,
        },
        helper::Detail::ProviderSettled(ProviderSettlement {
            actor: id(1),
            provider: None,
            profile: protocol::ProfileFinalization::NotAcquired,
        }),
    ] {
        let frame = event(&lock(&state).engine, detail);
        update(&state, &mut native, frame).unwrap();
    }
    let finished = event(&lock(&state).engine, helper::Detail::ActorFinished);
    assert!(update(&state, &mut native, finished).is_err());
    assert_eq!(native.reaps, 1);
    assert_eq!(lock(&state).engine.checking, Some(id(1)));
    assert!(lock(&state).engine.view().notice.is_none());
    assert!(native.commands.is_empty());
}

#[test]
fn an_unrelated_acquisition_cannot_release_the_chosen_file() {
    let state = shared(engine());
    let (held, drops) = pins();
    let mut wrong = source();
    wrong.lease += 1;
    let admitted = event(
        &lock(&state).engine,
        helper::Detail::Admitted {
            source: wrong,
            send_unavailable: String::new(),
            receive_unavailable: String::new(),
        },
    );
    assert!(update(&state, &mut FakeNative::default(), admitted).is_err());
    assert_eq!(drops.get(), 0);
    assert!(held.contains_key(&id(1)));
}

#[test]
fn finished_without_acquisition_keeps_the_fd_slot_until_helper_reap() {
    let state = shared(engine());
    let (mut held, drops) = pins();
    let failed = event(
        &lock(&state).engine,
        helper::Detail::Finished(helper::NativeResult::Failed {
            transferred: 0,
            reason: Failure::Refused,
        }),
    );
    let mut native = FakeNative::default();
    let receipt = update(&state, &mut native, failed).unwrap();
    assert_eq!(receipt, Receipt::Observed);
    assert!(!release_pins(&mut held, receipt));
    assert_eq!(drops.get(), 0);
    let settled = event(
        &lock(&state).engine,
        helper::Detail::ProviderSettled(ProviderSettlement {
            actor: id(1),
            provider: None,
            profile: protocol::ProfileFinalization::NotAcquired,
        }),
    );
    assert_eq!(
        update(&state, &mut native, settled).unwrap(),
        Receipt::Observed
    );
    assert_eq!(drops.get(), 0);
    let final_event = event(&lock(&state).engine, helper::Detail::ActorFinished);
    let receipt = update(&state, &mut native, final_event).unwrap();
    assert_eq!(native.reaps, 1);
    assert!(release_pins(&mut held, receipt));
    assert_eq!(drops.get(), 1);
}

#[test]
fn failed_constructor_cleanup_retains_pins_until_real_termination_receipt() {
    // Exercise the same error boundary used for a typed SpawnFailure owner.
    // The fake owns no subprocess; failed termination retains its authority.
    let state = shared(engine());
    let (mut held, drops) = pins();
    let mut native = FakeNative {
        fail_termination: true,
        ..FakeNative::default()
    };
    assert!(!reap_after_error(
        &state,
        &mut native,
        &mut held,
        "partial helper startup".into()
    ));
    assert_eq!(drops.get(), 0);
    assert!(lock(&state).engine.actor.is_some());
    assert!(held.contains_key(&id(1)));
    native.fail_termination = false;
    assert!(reap_after_error(
        &state,
        &mut native,
        &mut held,
        "exact startup cleanup retry".into()
    ));
    assert_eq!(native.terminations, 2);
    assert_eq!(drops.get(), 1);
    assert!(held.is_empty());
    assert!(lock(&state).engine.actor.is_none());
}

#[test]
fn admitted_pin_retirement_does_not_wait_for_transfer_completion() {
    let (mut held, drops) = pins();
    assert!(!release_pins(&mut held, Receipt::Acquired(id(1))));
    assert_eq!(drops.get(), 1);
    assert!(!release_pins(&mut held, Receipt::Observed));
    assert_eq!(drops.get(), 1);
    assert!(release_pins(&mut held, Receipt::Reaped));
    assert_eq!(drops.get(), 1);
}

#[test]
fn actual_chooser_file_survives_rename_replacement_and_unlink_without_reopening() {
    use seeddesk_app_services::{file_question::SelectedFiles, test_support::Directory};
    let fixture = Directory::new("obex-held-worker");
    fixture.write("chosen.txt", b"actual chosen data");
    let chosen = fixture.join("chosen.txt");
    let selected =
        SelectedFiles::capture(std::slice::from_ref(&chosen), SelectionKind::File, 0).unwrap();
    let (receipt, file) = selected.into_opened().pop().unwrap();
    let moved = fixture.join("moved.txt");
    std::fs::rename(&chosen, &moved).unwrap();
    fixture.write("chosen.txt", b"replacement");
    let admitted = admission_for_held(receipt.clone(), &file, "approved.txt".into()).unwrap();
    assert_eq!(admitted.descriptor, file.as_raw_fd());
    assert_eq!(admitted.selection, receipt);
    std::fs::remove_file(moved).unwrap();
    assert!(admission_for_held(receipt, &file, "approved.txt".into()).is_ok());
}

#[test]
fn actual_chooser_receipt_refuses_a_different_held_file() {
    use seeddesk_app_services::{file_question::SelectedFiles, test_support::Directory};
    let fixture = Directory::new("obex-held-worker-mismatch");
    fixture.write("first.txt", b"first");
    fixture.write("second.txt", b"second");
    let selected =
        SelectedFiles::capture(&[fixture.join("first.txt")], SelectionKind::File, 0).unwrap();
    let (receipt, _selected_file) = selected.into_opened().pop().unwrap();
    let wrong = ReadFile::open(fixture.join("second.txt")).unwrap();
    assert!(admission_for_held(receipt, &wrong, "approved.txt".into()).is_err());
}

#[test]
fn worker_unwind_reaps_the_helper_before_dropping_published_pins() {
    let state = shared(engine());
    let (held, drops) = pins();
    let observed = drops.clone();
    let terminations = std::rc::Rc::new(std::cell::Cell::new(0));
    let counted = terminations.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _retained = RetainedHelper {
            shared: state,
            native: Some(FakeNative {
                on_terminate: Some(Box::new(move || {
                    assert_eq!(
                        observed.get(),
                        0,
                        "published FD was released before helper reap"
                    );
                    counted.set(counted.get() + 1);
                })),
                ..FakeNative::default()
            }),
            held,
        };
        panic!("controlled worker unwind");
    }));
    assert!(result.is_err());
    assert_eq!(terminations.get(), 1);
    assert_eq!(drops.get(), 1);
}

#[test]
fn unwind_cleanup_retains_ownership_across_an_error_and_controlled_retry() {
    struct StepNative(VecDeque<Result<(), String>>);
    impl Native for StepNative {
        fn command(&mut self, _: RequestId, _: helper::Action) -> Result<(), String> {
            panic!("an interrupted worker cannot admit another native command")
        }
        fn reap(&mut self) -> Result<(), String> {
            panic!("no ActorFinished was received")
        }
        fn terminate(&mut self) -> Result<(), String> {
            self.0.pop_front().unwrap()
        }
    }
    let state = shared(engine());
    let (held, drops) = pins();
    let mut retained = RetainedHelper {
        shared: Arc::clone(&state),
        native: Some(StepNative(VecDeque::from([
            Err("controlled reap failure".into()),
            Ok(()),
        ]))),
        held,
    };
    let mut retries = 0;
    retained.settle_on_drop(|held| {
        retries += 1;
        assert_eq!(held.len(), 1);
        assert_eq!(drops.get(), 0);
        let state = state
            .try_lock()
            .expect("retry wait must be outside the model lock");
        assert!(state.engine.actor.as_ref().unwrap().cleanup_error.is_some());
    });
    assert_eq!(retries, 1);
    assert!(retained.native.is_none());
    assert!(retained.held.is_empty());
    assert_eq!(drops.get(), 1);

    // A close queued while the first termination was in progress must not
    // disappear into the wake drain before the finite owner can retry it.
    let state = shared(engine());
    lock(&state).queue.push_back(Intent::StopForClose);
    let (held, drops) = pins();
    let mut retained = RetainedHelper {
        shared: state,
        native: Some(StepNative(VecDeque::from([
            Err("first failure".into()),
            Ok(()),
        ]))),
        held,
    };
    retained.settle_on_drop(|_| panic!("queued close already authorized an exact retry"));
    assert!(retained.native.is_none());
    assert_eq!(drops.get(), 1);
}

#[test]
fn incoming_data_past_the_announced_size_cancels_like_stop_and_keeps_the_helper() {
    let mut person = approved_receive();
    let stop = person
        .request(Request::Stop {
            transfer: offer().transfer,
        })
        .unwrap();
    let mut engine = approved_receive();
    let commands = receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Progress {
            transfer: offer().transfer,
            progress: Progress {
                transferred: 11,
                total: None,
            },
        },
    )
    .unwrap();
    assert_eq!(commands, stop);
    assert!(
        matches!(&commands[..], [(_, helper::Action::Receive(helper::ReceiveAction::Cancel { transfer }))] if *transfer == offer().transfer)
    );
    assert!(engine.notice.is_none());
    let snapshot = engine.model.snapshot();
    assert_eq!(snapshot.transfers[0].phase, Phase::Stopping);
    assert!(snapshot.transfers[0].exceeded_announced_size);
    let commands = receive_deliver(
        &mut engine,
        incoming_id(),
        helper::ReceiveDetail::Data {
            transfer: offer().transfer,
            data: data(false),
            provider_failed: false,
        },
    )
    .unwrap();
    assert!(matches!(
        &commands[..],
        [(
            _,
            helper::Action::Receive(helper::ReceiveAction::Cleanup { retain: true, .. })
        )]
    ));
    assert!(matches!(
        engine.model.snapshot().transfers[0].phase,
        Phase::Retaining {
            reason: protocol::RetainedReason::Stopped,
            ..
        }
    ));
}

#[test]
fn inconsistent_incoming_progress_is_named_as_such_rather_than_an_older_request() {
    let mut engine = approved_receive();
    assert_eq!(
        receive_deliver(
            &mut engine,
            incoming_id(),
            helper::ReceiveDetail::Progress {
                transfer: offer().transfer,
                progress: Progress {
                    transferred: 4,
                    total: Some(12),
                },
            },
        ),
        Err("The Bluetooth service returned inconsistent file progress.".into())
    );
}
