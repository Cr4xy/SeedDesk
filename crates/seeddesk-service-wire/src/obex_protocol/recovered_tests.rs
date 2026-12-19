use super::*;
use crate::obex_protocol::{
    domain::{Effect as DomainEffect, Model},
    Request as DomainRequest,
};

fn request(serial: u64) -> RequestId {
    RequestId { owner: 7, serial }
}
fn destination() -> Destination {
    Destination {
        directory: DirectoryId {
            lease: 77,
            device: 2,
            inode: 70,
        },
        name: "saved.txt".into(),
    }
}
fn entry(scan: RequestId, serial: u64, closed: bool) -> Entry {
    let provider = ProviderId {
        bus_epoch: 1,
        unique_owner: ":1.19".into(),
    };
    Entry {
        id: Id { scan, serial },
        record: RecoveryId {
            launch: RequestId {
                owner: 80,
                serial: 1,
            },
            scope_device: 2,
            scope_inode: 30,
            record: format!("attempt-{serial}.json"),
            payload_device: 2,
            payload_inode: 40 + serial,
            bytes: 5,
        },
        origin: IncomingOffer {
            transfer: TransferId {
                request: RequestId { owner: 81, serial },
                provider: provider.clone(),
                device: DeviceId {
                    bluez: provider,
                    adapter_path: "/org/bluez/hci0".into(),
                    device_path: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF".into(),
                    address: "AA:BB:CC:DD:EE:FF".into(),
                },
                session_path: "/org/bluez/obex/server/session1".into(),
                transfer_path: "/org/bluez/obex/server/session1/transfer1".into(),
                incarnation: serial,
            },
            authorization_serial: 3,
            consent: RequestId {
                owner: 80,
                serial: 2,
            },
            remote_name: "original.txt".into(),
            size: Some(12),
        },
        historical_destination: destination(),
        data: if closed {
            Data::Closed(ReceivedData {
                stage: StageId {
                    lease: serial,
                    device: 2,
                    inode: 40 + serial,
                    bytes: 5,
                },
                completeness: Completeness::Unconfirmed {
                    reason: "Recovered closed prefix; full transfer unconfirmed.".into(),
                },
            })
        } else {
            Data::ClosureUnproven { observed_bytes: 5 }
        },
    }
}
fn scan(model: &mut Model, entries: Vec<Entry>) {
    assert_eq!(
        model
            .request(DomainRequest::Recovery(Request::Scan { id: request(1) }))
            .unwrap(),
        vec![DomainEffect::Recovery(Effect::Scan { scan: request(1) })]
    );
    assert!(model
        .recovery_scanned(
            request(1),
            Ok(Inventory {
                entries,
                notices: vec![]
            })
        )
        .unwrap()
        .is_empty());
}
fn command(model: &mut Model, request: Request) -> Result<Vec<DomainEffect>, Refusal> {
    model.request(DomainRequest::Recovery(request))
}

#[test]
fn proved_no_start_retires_only_the_exact_pending_scan_without_native_release() {
    let mut model = Model::default();
    command(&mut model, Request::Scan { id: request(1) }).unwrap();
    assert!(model.has_native_work());
    assert_eq!(
        model.recovery_not_started(request(2), "not this scan".into()),
        Err(Refusal::Stale)
    );
    model
        .recovery_not_started(request(1), "No helper was started.".into())
        .unwrap();
    let snapshot = model.snapshot();
    assert_eq!(snapshot.recovered.scans[0].phase, ScanPhase::Released);
    assert_eq!(
        snapshot.recovered.scans[0].notices,
        ["No helper was started."]
    );
    assert!(snapshot.provider_settlements.is_empty());
    assert!(!model.has_native_work());
    assert_eq!(
        model.recovery_not_started(request(1), "duplicate".into()),
        Err(Refusal::WrongPhase)
    );
    command(&mut model, Request::Acknowledge { scan: request(1) }).unwrap();
    assert_eq!(
        command(&mut model, Request::Scan { id: request(1) }),
        Err(Refusal::DuplicateRequest)
    );
    command(&mut model, Request::Scan { id: request(2) }).unwrap();
    model
        .recovery_scanned(request(2), Ok(Inventory::default()))
        .unwrap();
    assert_eq!(
        model.recovery_not_started(request(2), "already started".into()),
        Err(Refusal::WrongPhase)
    );
    assert!(model.has_native_work());
}

fn cleanup(effects: &[DomainEffect]) -> (CleanupId, bool) {
    effects
        .iter()
        .find_map(|effect| match effect {
            DomainEffect::Recovery(Effect::Cleanup { ticket, retain, .. }) => {
                Some((*ticket, *retain))
            }
            _ => None,
        })
        .expect("exact recovery cleanup")
}
fn release(effects: &[DomainEffect]) -> CleanupId {
    effects
        .iter()
        .find_map(|effect| match effect {
            DomainEffect::Recovery(Effect::Release { ticket, .. }) => Some(*ticket),
            _ => None,
        })
        .expect("exact scan release")
}

#[test]
fn history_and_unproven_closure_never_create_radio_or_disposition_authority() {
    let mut model = Model::default();
    let closed = entry(request(1), 1, true);
    let quarantine = entry(request(1), 2, false);
    scan(&mut model, vec![closed.clone(), quarantine.clone()]);
    let snapshot = model.snapshot();
    assert!(snapshot.provider.is_none() && snapshot.receive.is_none());
    assert!(snapshot.transfers.is_empty());
    assert_eq!(
        snapshot.recovered.scans[0].items[1].phase,
        EntryPhase::Quarantined
    );
    assert_eq!(
        command(
            &mut model,
            Request::Discard {
                id: request(2),
                entry: quarantine.id
            }
        ),
        Err(Refusal::WrongPhase)
    );
    assert_eq!(
        command(
            &mut model,
            Request::Save {
                id: request(2),
                entry: quarantine.id,
                destination: destination()
            }
        ),
        Err(Refusal::WrongPhase)
    );
    let mut chosen = destination();
    chosen.directory.lease = 99;
    chosen.directory.inode = 90;
    let effects = command(
        &mut model,
        Request::Save {
            id: request(2),
            entry: closed.id,
            destination: chosen.clone(),
        },
    )
    .unwrap();
    assert!(
        matches!(&effects[..], [DomainEffect::Recovery(Effect::Publish { entry, destination, .. })] if **entry == closed && *destination == chosen)
    );
    assert!(model.snapshot().provider.is_none());
}

#[test]
fn publication_commit_wins_close_but_release_waits_for_exact_cleanup_and_custody() {
    let mut model = Model::default();
    let original = entry(request(1), 1, true);
    scan(&mut model, vec![original.clone()]);
    command(
        &mut model,
        Request::Save {
            id: request(2),
            entry: original.id,
            destination: destination(),
        },
    )
    .unwrap();
    let effects = command(&mut model, Request::Release { scan: request(1) }).unwrap();
    assert!(
        matches!(&effects[..], [DomainEffect::Recovery(Effect::CancelPublication { operation, .. })] if *operation == request(2))
    );
    assert_eq!(
        command(
            &mut model,
            Request::Discard {
                id: request(3),
                entry: original.id
            }
        ),
        Err(Refusal::WrongPhase)
    );
    let effects = model
        .recovery_publication_result(request(2), PublicationResult::Published { bytes: 5 })
        .unwrap();
    let (ticket, retained) = cleanup(&effects);
    assert!(!retained);
    assert!(model.has_native_work());
    assert_eq!(
        model.recovery_cleaned(
            CleanupId {
                attempt: ticket.attempt + 1,
                ..ticket
            },
            Ok(())
        ),
        Err(Refusal::Stale)
    );
    let effects = model.recovery_cleaned(ticket, Ok(())).unwrap();
    assert!(matches!(
        model.snapshot().recovered.operations[0].phase,
        Phase::Finished(Outcome::Saved {
            bytes: 5,
            completeness: Completeness::Unconfirmed { .. },
            ..
        })
    ));
    let ticket = release(&effects);
    assert_eq!(
        model.recovery_released(
            ticket,
            Ok(Released {
                scan: request(1),
                retained: vec![original.id]
            })
        ),
        Err(Refusal::Stale)
    );
    model
        .recovery_released(
            ticket,
            Ok(Released {
                scan: request(1),
                retained: vec![],
            }),
        )
        .unwrap();
    assert!(!model.has_native_work());
}

#[test]
fn cancellation_preserves_original_and_scan_release_retries_its_exact_ticket() {
    let mut model = Model::default();
    let original = entry(request(1), 1, true);
    scan(&mut model, vec![original.clone()]);
    command(
        &mut model,
        Request::Save {
            id: request(2),
            entry: original.id,
            destination: destination(),
        },
    )
    .unwrap();
    command(&mut model, Request::Release { scan: request(1) }).unwrap();
    let effects = model
        .recovery_publication_result(request(2), PublicationResult::Cancelled)
        .unwrap();
    let (first, retain) = cleanup(&effects);
    assert!(retain);
    model
        .recovery_cleaned(first, Err("Copy cleanup failed.".into()))
        .unwrap();
    let effects = command(
        &mut model,
        Request::RetryCleanup {
            operation: request(2),
        },
    )
    .unwrap();
    let (second, _) = cleanup(&effects);
    assert_eq!(model.recovery_cleaned(first, Ok(())), Err(Refusal::Stale));
    let effects = model.recovery_cleaned(second, Ok(())).unwrap();
    let first = release(&effects);
    model
        .recovery_released(first, Err("The exact scan handles are still held.".into()))
        .unwrap();
    let second = release(&command(&mut model, Request::RetryRelease { scan: request(1) }).unwrap());
    let receipt = Released {
        scan: request(1),
        retained: vec![original.id],
    };
    assert_eq!(
        model.recovery_released(first, Ok(receipt.clone())),
        Err(Refusal::Stale)
    );
    model.recovery_released(second, Ok(receipt)).unwrap();
    assert!(!model.has_native_work());
    assert_eq!(model.snapshot().recovered.scans[0].items[0].entry, original);
}

#[test]
fn partial_publication_or_collision_never_discards_original_data() {
    for result in [
        PublicationResult::Exists,
        PublicationResult::Failed("Disk full.".into()),
        PublicationResult::Published { bytes: 3 },
    ] {
        let mut model = Model::default();
        let original = entry(request(1), 1, true);
        scan(&mut model, vec![original.clone()]);
        command(
            &mut model,
            Request::Save {
                id: request(2),
                entry: original.id,
                destination: destination(),
            },
        )
        .unwrap();
        let effects = model
            .recovery_publication_result(request(2), result)
            .unwrap();
        let (ticket, retain) = cleanup(&effects);
        assert!(retain);
        model.recovery_cleaned(ticket, Ok(())).unwrap();
        assert_eq!(
            model.snapshot().recovered.scans[0].items[0].phase,
            EntryPhase::Available
        );
        assert_eq!(model.snapshot().recovered.scans[0].items[0].entry, original);
    }
}

#[test]
fn a_kept_file_once_given_a_hidden_name_is_saved_under_another() {
    let mut model = Model::default();
    let mut kept = entry(request(1), 1, true);
    kept.historical_destination.name = ".bash_login".into();
    scan(&mut model, vec![kept.clone()]);
    assert_eq!(
        model.snapshot().recovered.scans[0].items[0].phase,
        EntryPhase::Available
    );
    let mut save = |name: &str| {
        command(
            &mut model,
            Request::Save {
                id: request(2),
                entry: kept.id,
                destination: Destination {
                    name: name.into(),
                    ..destination()
                },
            },
        )
    };
    assert_eq!(save(".bash_login"), Err(Refusal::InvalidName));
    save("bash_login").unwrap();
}

#[test]
fn close_during_scan_preserves_late_inventory_and_quarantine_before_release() {
    let mut model = Model::default();
    command(&mut model, Request::Scan { id: request(1) }).unwrap();
    assert!(command(&mut model, Request::Release { scan: request(1) })
        .unwrap()
        .is_empty());
    let original = entry(request(1), 1, true);
    let quarantine = entry(request(1), 2, false);
    let effects = model
        .recovery_scanned(
            request(1),
            Ok(Inventory {
                entries: vec![original.clone(), quarantine.clone()],
                notices: vec!["An unknown format is retained.".into()],
            }),
        )
        .unwrap();
    let ticket = release(&effects);
    assert_eq!(
        model.recovery_released(
            ticket,
            Ok(Released {
                scan: request(1),
                retained: vec![original.id]
            })
        ),
        Err(Refusal::Stale)
    );
    model
        .recovery_released(
            ticket,
            Ok(Released {
                scan: request(1),
                retained: vec![quarantine.id, original.id],
            }),
        )
        .unwrap();
    command(&mut model, Request::Acknowledge { scan: request(1) }).unwrap();
    assert!(model.snapshot().recovered.scans.is_empty());
    assert_eq!(
        command(&mut model, Request::Scan { id: request(1) }),
        Err(Refusal::DuplicateRequest)
    );
}

#[test]
fn malformed_inventory_is_atomic_and_reused_or_old_scan_handles_cannot_dispose() {
    for bad in 0..5 {
        let mut model = Model::default();
        command(&mut model, Request::Scan { id: request(1) }).unwrap();
        let original = entry(request(1), 1, true);
        let mut changed = original.clone();
        match bad {
            0 => changed.id.scan.serial += 1,
            1 => changed.record.record = "../record.json".into(),
            2 => changed.record.payload_inode += 1,
            3 => {
                if let Data::Closed(data) = &mut changed.data {
                    data.completeness = Completeness::Confirmed;
                }
            }
            _ => changed.record.bytes += 1,
        }
        assert_eq!(
            model.recovery_scanned(
                request(1),
                Ok(Inventory {
                    entries: vec![original, changed],
                    notices: vec![]
                })
            ),
            Err(Refusal::InvalidIdentity)
        );
        assert!(model.snapshot().recovered.scans[0].items.is_empty());
        assert_eq!(
            model.snapshot().recovered.scans[0].phase,
            ScanPhase::Scanning
        );
    }
}

#[test]
fn recovery_shares_ordered_reservations_and_never_restores_provider_or_consent() {
    let mut model = Model::default();
    model.reserve_request(request(1)).unwrap();
    model.reserve_request(request(2)).unwrap();
    command(&mut model, Request::Scan { id: request(2) }).unwrap();
    let item = entry(request(2), 1, true);
    model
        .recovery_scanned(
            request(2),
            Ok(Inventory {
                entries: vec![item.clone()],
                notices: vec![],
            }),
        )
        .unwrap();
    command(
        &mut model,
        Request::Discard {
            id: request(1),
            entry: item.id,
        },
    )
    .unwrap();
    let snapshot = model.snapshot();
    assert!(
        snapshot.provider.is_none() && snapshot.receive.is_none() && snapshot.transfers.is_empty()
    );
    assert_eq!(
        command(
            &mut model,
            Request::Discard {
                id: request(1),
                entry: item.id
            }
        ),
        Err(Refusal::WrongPhase)
    );
}

#[test]
fn a_new_scan_never_reactivates_old_handles_even_for_the_same_durable_record() {
    let mut model = Model::default();
    let original = entry(request(1), 1, true);
    scan(&mut model, vec![original.clone()]);
    let ticket = release(&command(&mut model, Request::Release { scan: request(1) }).unwrap());
    model
        .recovery_released(
            ticket,
            Ok(Released {
                scan: request(1),
                retained: vec![original.id],
            }),
        )
        .unwrap();
    command(&mut model, Request::Scan { id: request(2) }).unwrap();
    let mut reopened = original.clone();
    reopened.id.scan = request(2);
    model
        .recovery_scanned(
            request(2),
            Ok(Inventory {
                entries: vec![reopened.clone()],
                notices: vec![],
            }),
        )
        .unwrap();
    assert_eq!(
        command(
            &mut model,
            Request::Discard {
                id: request(3),
                entry: original.id
            }
        ),
        Err(Refusal::WrongPhase)
    );
    assert!(command(
        &mut model,
        Request::Discard {
            id: request(3),
            entry: reopened.id
        }
    )
    .is_ok());
    assert!(model.snapshot().provider.is_none());
}

#[test]
fn independent_recovered_entries_can_progress_together_but_release_waits_for_both() {
    let mut model = Model::default();
    let first = entry(request(1), 1, true);
    let second = entry(request(1), 2, true);
    scan(&mut model, vec![first.clone(), second.clone()]);
    command(
        &mut model,
        Request::Save {
            id: request(2),
            entry: first.id,
            destination: destination(),
        },
    )
    .unwrap();
    let (discard, retain) = cleanup(
        &command(
            &mut model,
            Request::Discard {
                id: request(3),
                entry: second.id,
            },
        )
        .unwrap(),
    );
    assert!(!retain);
    command(&mut model, Request::Release { scan: request(1) }).unwrap();
    assert!(model.recovery_cleaned(discard, Ok(())).unwrap().is_empty());
    assert!(matches!(
        model.snapshot().recovered.scans[0].phase,
        ScanPhase::Ready
    ));
    let effects = model
        .recovery_publication_result(request(2), PublicationResult::Exists)
        .unwrap();
    let (copy_cleanup, retain) = cleanup(&effects);
    assert!(retain);
    let ticket = release(&model.recovery_cleaned(copy_cleanup, Ok(())).unwrap());
    model
        .recovery_released(
            ticket,
            Ok(Released {
                scan: request(1),
                retained: vec![first.id],
            }),
        )
        .unwrap();
    assert!(!model.has_native_work());
}
