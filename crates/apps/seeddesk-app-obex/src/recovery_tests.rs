//! Deterministic custody fixtures. No process, bus, provider or radio starts.
use super::*;
use crate::test_harness::{destination as make_destination, provider_id, req, server_offer};
use seeddesk_app_services::test_support::Directory;
use std::os::unix::fs::symlink;

struct Fixture {
    _temporary: Directory,
    base: File,
    directory: File,
    root: File,
    staging: File,
    stage: File,
    payload: File,
    scope: Option<Arc<RecoveryScope>>,
    ticket: Option<Ticket>,
    record: Record,
}

fn offer() -> IncomingOffer {
    let provider = provider_id(8, ":1.4");
    server_offer(
        req(70, 2),
        provider.clone(),
        provider,
        req(70, 1),
        "received.txt",
    )
}

fn destination() -> Destination {
    make_destination(8, 9, 10, "approved.txt")
}

fn stage_id(lease: u64, id: FileIdentity, bytes: u64) -> StageId {
    StageId {
        lease,
        device: id.device,
        inode: id.inode,
        bytes,
    }
}

impl Fixture {
    fn new(closed: bool) -> Self {
        let temporary = Directory::new("obex-recovery");
        let base = File::open(&temporary.path).unwrap();
        base.set_permissions(Permissions::from_mode(0o700)).unwrap();
        mkdirat(&base, "obex-46-1", Mode::from_raw_mode(0o700)).unwrap();
        let uid = base.metadata().unwrap().uid();
        let directory = directory_at(&base, "obex-46-1", 0o700, uid).unwrap();
        mkdirat(&directory, "root", Mode::from_raw_mode(0o700)).unwrap();
        let root = directory_at(&directory, "root", 0o700, uid).unwrap();
        mkdirat(&root, "staging", Mode::from_raw_mode(0o700)).unwrap();
        let staging = directory_at(&root, "staging", 0o700, uid).unwrap();
        mkdirat(&staging, "stage-one", Mode::from_raw_mode(0o700)).unwrap();
        let stage = directory_at(&staging, "stage-one", 0o700, uid).unwrap();
        let mut payload = regular_new(&stage, PAYLOAD).unwrap();
        payload.write_all(b"received bytes").unwrap();
        root.set_permissions(Permissions::from_mode(0o500)).unwrap();
        let launch = req(70, 1);
        let scope = RecoveryScope::create(&base, &directory, launch).unwrap();
        let record = Record {
            launch,
            offer: offer(),
            destination: destination(),
            scope: identity(&directory).unwrap(),
            root: identity(&root).unwrap(),
            staging: identity(&staging).unwrap(),
            original: Location {
                name: "stage-one".into(),
                directory: identity(&stage).unwrap(),
                payload: identity(&payload).unwrap(),
            },
            closed: closed.then(|| Closed {
                bytes: 14,
                reason: "Fixture close receipt; completeness unconfirmed.".into(),
                witness: CloseWitness::Terminal {
                    authorization_serial: 19,
                    failed: false,
                },
            }),
            retention: None,
            disposition: Disposition::Retained,
            stage: None,
        };
        let ticket = Ticket(Arc::new(TicketInner {
            scope: Arc::clone(&scope),
            name: "stage-one.json".into(),
            initial: record.clone(),
            state: Mutex::new(TicketState {
                committed: None,
                pending: None,
                cleanup_directories: Vec::new(),
            }),
        }));
        ticket.store(record.clone()).unwrap();
        Self {
            _temporary: temporary,
            base,
            directory,
            root,
            staging,
            stage,
            payload,
            scope: Some(scope),
            ticket: Some(ticket),
            record,
        }
    }
    fn abandon(&mut self) {
        self.ticket = None;
        self.scope = None;
    }
    fn payload_stage(&self, lease: u64, bytes: u64) -> StageId {
        stage_id(lease, self.record.original.payload, bytes)
    }
    fn one_recovered(&mut self) -> Recovered {
        self.abandon();
        let mut scan = scan_orphans(&self.base).unwrap();
        assert!(scan.notices.is_empty());
        assert_eq!(scan.scopes.len(), 1);
        assert!(scan.scopes[0].notices.is_empty());
        scan.scopes[0].entries.remove(0)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.root.set_permissions(Permissions::from_mode(0o700));
    }
}

#[test]
fn a_live_scope_is_excluded_without_inspecting_or_adopting_its_records() {
    let fixture = Fixture::new(false);
    let scan = scan_orphans(&fixture.base).unwrap();
    assert!(scan.scopes.is_empty());
    assert!(scan.notices.is_empty());
    assert_eq!(fixture.payload.metadata().unwrap().len(), 14);
}

#[test]
fn admitted_orphan_is_quarantined_and_cannot_fabricate_writer_closure() {
    let mut fixture = Fixture::new(false);
    let recovered = fixture.one_recovered();
    assert!(matches!(recovered.state(), RecoveredState::ClosureUnproven));
    assert!(recovered.into_closed().is_err());
    assert_eq!(fixture.payload.metadata().unwrap().len(), 14);
}

fn scan_id() -> RequestId {
    req(99, 1)
}

fn release_rows(scan: &mut Scan) -> Vec<ReleaseRow> {
    let mut rows = Vec::new();
    for scope in &mut scan.scopes {
        for source in scope.entries.drain(..) {
            let id = source.inventory_id().unwrap();
            match source.into_closed() {
                Ok(source) => rows.push(ReleaseRow::Closed { id, source }),
                Err(source) => rows.push(ReleaseRow::Quarantined {
                    id,
                    source: *source,
                }),
            }
        }
    }
    rows
}

#[test]
fn recovered_descriptor_uses_actual_copy_inode_and_keeps_old_stage_as_history() {
    let mut fixture = Fixture::new(true);
    let original_stage = fixture.payload_stage(401, 14);
    fixture
        .ticket
        .as_ref()
        .unwrap()
        .bind_stage(&original_stage)
        .unwrap();
    let copy = RetentionCopy::reserve(&fixture.staging).unwrap();
    copy.reservation
        .file()
        .write_all_at(b"received bytes", 0)
        .unwrap();
    let location = copy.location().unwrap();
    fixture
        .ticket
        .as_ref()
        .unwrap()
        .retention(location.clone(), true)
        .unwrap();
    drop(copy);
    let recovered = fixture.one_recovered();
    let descriptor = recovered.descriptor();
    assert_eq!(descriptor.original_stage, Some(original_stage));
    assert_eq!(descriptor.record.payload_inode, location.payload.inode);
    assert_ne!(
        descriptor.record.payload_inode,
        fixture.record.original.payload.inode
    );
    assert_eq!(descriptor.record.record, "stage-one.json");
    let id = recovered::Id {
        scan: scan_id(),
        serial: 7,
    };
    let entry = descriptor.entry(id).unwrap();
    let recovered::Data::Closed(data) = entry.data else {
        panic!("durable close witness exists")
    };
    assert_eq!(data.stage.lease, 7);
    assert_eq!(data.stage.inode, location.payload.inode);
    assert_eq!(data.stage.bytes, 14);
    assert!(matches!(
        data.completeness,
        Completeness::Unconfirmed { .. }
    ));
    assert_eq!(entry.historical_destination, destination());
    assert_eq!(entry.origin, offer());
}

#[test]
fn native_scan_release_preserves_quarantine_and_closed_data_before_releasing_leases() {
    for (closed, historical_discard) in [(false, false), (true, false), (false, true), (true, true)]
    {
        let mut fixture = Fixture::new(closed);
        if historical_discard {
            let mut record = fixture.record.clone();
            record.disposition = Disposition::Discarding;
            fixture.ticket.as_ref().unwrap().store(record).unwrap();
        }
        fixture.abandon();
        let mut scan = scan_orphans(&fixture.base).unwrap();
        let inventory = scan.inventory(scan_id()).unwrap();
        assert_eq!(scan.inventory(scan_id()).unwrap(), inventory);
        assert!(scan
            .inventory(RequestId {
                owner: 99,
                serial: 2
            })
            .is_err());
        assert_eq!(inventory.entries.len(), 1);
        assert_eq!(
            matches!(inventory.entries[0].data, recovered::Data::Closed(_)),
            closed
        );
        let retained = vec![inventory.entries[0].id];
        let rows = release_rows(&mut scan);
        let release = scan.prepare_release(rows, retained.clone());
        assert!(release.receipt().is_err());
        assert!(scan_orphans(&fixture.base).unwrap().scopes.is_empty());
        release.run().unwrap();
        assert_eq!(release.status(), NativeWorkStatus::Ready);
        assert!(release.0.lock().unwrap().resources.is_none());
        let receipt = release.receipt().unwrap();
        assert_eq!(
            receipt,
            recovered::Released {
                scan: scan_id(),
                retained
            }
        );
        assert_eq!(release.status(), NativeWorkStatus::Taken);
        assert_eq!(release.receipt().unwrap(), receipt);
        let next = scan_orphans(&fixture.base).unwrap();
        assert_eq!(next.scopes[0].entries.len(), 1);
        assert_eq!(fixture.payload.metadata().unwrap().len(), 14);
        assert_eq!(fixture.payload.metadata().unwrap().nlink(), 1);
    }
}

#[test]
fn release_refuses_replaced_or_unlinked_payload_without_dropping_original_fd() {
    for unlink_original in [false, true] {
        let mut fixture = Fixture::new(true);
        fixture.abandon();
        let mut scan = scan_orphans(&fixture.base).unwrap();
        let inventory = scan.inventory(scan_id()).unwrap();
        let rows = release_rows(&mut scan);
        let release = scan.prepare_release(rows, vec![inventory.entries[0].id]);
        if unlink_original {
            unlinkat(&fixture.stage, PAYLOAD, AtFlags::empty()).unwrap();
        } else {
            rustix::fs::renameat(&fixture.stage, PAYLOAD, &fixture.stage, "held-original").unwrap();
        }
        let mut replacement = regular_new(&fixture.stage, PAYLOAD).unwrap();
        replacement.write_all(b"replacement").unwrap();
        assert!(release.run().is_err());
        assert!(matches!(release.status(), NativeWorkStatus::Failed { .. }));
        {
            let job = release.0.lock().unwrap();
            let resources = job.resources.as_ref().unwrap();
            assert_eq!(resources.rows.len(), 1);
            let mut original = [0; 14];
            resources.rows[0]
                .payload()
                .read_exact_at(&mut original, 0)
                .unwrap();
            assert_eq!(&original, b"received bytes");
            assert_eq!(
                resources.rows[0].payload().metadata().unwrap().nlink(),
                if unlink_original { 0 } else { 1 }
            );
            assert!(release.receipt().is_err());
        }
        assert_eq!(replacement.metadata().unwrap().len(), 11);
        assert!(scan_orphans(&fixture.base).unwrap().scopes.is_empty());
        if !unlink_original {
            unlinkat(&fixture.stage, PAYLOAD, AtFlags::empty()).unwrap();
            rustix::fs::renameat(&fixture.stage, "held-original", &fixture.stage, PAYLOAD).unwrap();
            release.run().unwrap();
            assert_eq!(
                release.receipt().unwrap().retained,
                vec![inventory.entries[0].id]
            );
        }
        // The unlinked case deliberately retains its original FD in Failed;
        // only test-scratch teardown later drops these controlled bytes.
    }
}

#[test]
fn release_waits_for_actual_ticket_jobs_and_preserves_unknown_records() {
    let mut fixture = Fixture::new(true);
    regular_new(&fixture.scope.as_ref().unwrap().records, "future-format")
        .unwrap()
        .write_all(b"unknown metadata")
        .unwrap();
    fixture.abandon();
    let mut scan = scan_orphans(&fixture.base).unwrap();
    let inventory = scan.inventory(scan_id()).unwrap();
    assert!(!inventory.notices.is_empty());
    let rows = release_rows(&mut scan);
    let outstanding = rows[0].ticket().unwrap().clone();
    let release = scan.prepare_release(rows, vec![inventory.entries[0].id]);
    assert!(release.run().is_err());
    assert!(release.0.lock().unwrap().resources.is_some());
    drop(outstanding);
    release.run().unwrap();
    release.receipt().unwrap();
    let records = directory_at(
        &fixture.directory,
        RECORDS,
        0o700,
        fixture.base.metadata().unwrap().uid(),
    )
    .unwrap();
    let mut bytes = Vec::new();
    regular_at(
        &records,
        "future-format",
        fixture.base.metadata().unwrap().uid(),
    )
    .unwrap()
    .read_to_end(&mut bytes)
    .unwrap();
    assert_eq!(bytes, b"unknown metadata");
}

#[test]
fn a_later_release_row_failure_keeps_the_entire_batch_for_retry() {
    let mut fixture = Fixture::new(true);
    mkdirat(&fixture.staging, "stage-two", Mode::from_raw_mode(0o700)).unwrap();
    let uid = fixture.base.metadata().unwrap().uid();
    let second = directory_at(&fixture.staging, "stage-two", 0o700, uid).unwrap();
    let mut payload = regular_new(&second, PAYLOAD).unwrap();
    payload.write_all(b"second payload").unwrap();
    let mut record = fixture.record.clone();
    record.offer.authorization_serial = 20;
    record.offer.transfer.incarnation = 2;
    record.closed.as_mut().unwrap().witness = CloseWitness::Terminal {
        authorization_serial: 20,
        failed: false,
    };
    record.original = Location {
        name: "stage-two".into(),
        directory: identity(&second).unwrap(),
        payload: identity(&payload).unwrap(),
    };
    let ticket = Ticket(Arc::new(TicketInner {
        scope: Arc::clone(fixture.scope.as_ref().unwrap()),
        name: "stage-two.json".into(),
        initial: record.clone(),
        state: Mutex::new(TicketState {
            committed: None,
            pending: None,
            cleanup_directories: Vec::new(),
        }),
    }));
    ticket.store(record).unwrap();
    drop(ticket);
    fixture.abandon();
    let mut scan = scan_orphans(&fixture.base).unwrap();
    let inventory = scan.inventory(scan_id()).unwrap();
    assert_eq!(inventory.entries.len(), 2);
    let rows = release_rows(&mut scan);
    // Break whichever row the native inventory checks last.
    let last = rows.last().unwrap().payload().metadata().unwrap().ino();
    let directory = if last == payload.metadata().unwrap().ino() {
        &second
    } else {
        &fixture.stage
    };
    rustix::fs::renameat(directory, PAYLOAD, directory, "held-original").unwrap();
    let release = scan.prepare_release(
        rows,
        inventory.entries.iter().map(|entry| entry.id).collect(),
    );
    assert!(release.run().is_err());
    {
        let job = release.0.lock().unwrap();
        let resources = job.resources.as_ref().unwrap();
        assert_eq!(resources.rows.len(), 2);
        for row in &resources.rows {
            assert_eq!(row.payload().metadata().unwrap().len(), 14);
        }
    }
    rustix::fs::renameat(directory, "held-original", directory, PAYLOAD).unwrap();
    release.run().unwrap();
    assert_eq!(release.receipt().unwrap().retained.len(), 2);
}

#[test]
fn disposed_recovered_row_releases_only_with_exact_native_cleanup_receipt() {
    let mut fixture = Fixture::new(true);
    fixture.abandon();
    let mut scan = scan_orphans(&fixture.base).unwrap();
    let inventory = scan.inventory(scan_id()).unwrap();
    let mut rows = release_rows(&mut scan);
    let ReleaseRow::Closed { source, .. } = &mut rows[0] else {
        panic!("closed fixture")
    };
    source.discard().unwrap();
    // No bind_recovery_stage: the historical StageId/lease is not rewritten
    // merely to publish or discard an already recovered held payload.
    let release = scan.prepare_release(rows, vec![]);
    release.run().unwrap();
    assert!(release.receipt().unwrap().retained.is_empty());
    let records = directory_at(
        &fixture.directory,
        RECORDS,
        0o700,
        fixture.base.metadata().unwrap().uid(),
    )
    .unwrap();
    let (_, record) = read_record(
        &records,
        &inventory.entries[0].record.record,
        fixture.base.metadata().unwrap().uid(),
    )
    .unwrap();
    assert!(record.stage.is_none());
    assert!(matches!(record.disposition, Disposition::Discarded));
}

#[test]
fn persisted_closed_stage_reopens_exact_inode_without_live_consent_or_destination() {
    let mut fixture = Fixture::new(true);
    let recovered = fixture.one_recovered();
    assert_eq!(recovered.historical_offer(), &offer());
    assert_eq!(recovered.historical_destination(), &destination());
    assert!(matches!(
        recovered.state(),
        RecoveredState::ClosedUnconfirmed { bytes: 14, .. }
    ));
    let mut stage = recovered.into_closed().ok().unwrap();
    assert_eq!(stage.identity(), fixture.record.original.payload);
    let id = stage_id(91, stage.identity(), 14);
    stage.bind_recovery_stage(&id).unwrap();
    match stage.retention_step().unwrap() {
        RetentionProgress::Durable(receipt) => assert_eq!(receipt.stage_id(), Some(&id)),
        _ => panic!("a named closed payload needs no content copy"),
    }
    stage.discard().unwrap();
    stage.discard().unwrap();
    assert!(matches!(
        stage.closure,
        ClosureEvidence::RecoveredCustody { .. }
    ));
    assert!(statat(&fixture.staging, "stage-one", AtFlags::SYMLINK_NOFOLLOW).is_err());
}

fn empty_alternate(fixture: &Fixture) -> (File, Location) {
    mkdirat(&fixture.staging, "alternate", Mode::from_raw_mode(0o700)).unwrap();
    let directory = directory_at(
        &fixture.staging,
        "alternate",
        0o700,
        fixture.base.metadata().unwrap().uid(),
    )
    .unwrap();
    let payload = regular_new(&directory, PAYLOAD).unwrap();
    let location = Location {
        name: "alternate".into(),
        directory: identity(&directory).unwrap(),
        payload: identity(&payload).unwrap(),
    };
    unlinkat(&directory, PAYLOAD, AtFlags::empty()).unwrap();
    fixture
        .ticket
        .as_ref()
        .unwrap()
        .retention(location.clone(), true)
        .unwrap();
    (directory, location)
}

#[test]
fn alternate_cleanup_retains_actual_anchor_through_failure_and_reused_name() {
    for moved in [false, true] {
        let fixture = Fixture::new(true);
        let (directory, location) = empty_alternate(&fixture);
        let ticket = fixture.ticket.as_ref().unwrap();
        let error = ticket
            .cleanup_other_locations_with(
                &fixture.staging,
                &fixture.record.original,
                None,
                |parent, name, flags| {
                    if moved {
                        rustix::fs::renameat(parent, name, parent, "held-alternate")?;
                        mkdirat(parent, name, Mode::from_raw_mode(0o700))?;
                        unlink_entry(parent, name, flags)
                    } else {
                        unlink_entry(parent, name, flags)?;
                        Err(io::Error::other(
                            "controlled interruption after directory unlink",
                        ))
                    }
                },
            )
            .unwrap_err();
        assert!(!error.to_string().is_empty());
        {
            let state = ticket.0.state.lock().unwrap();
            assert_eq!(state.cleanup_directories.len(), 1);
            let anchor = &state.cleanup_directories[0];
            assert_eq!(
                identity(anchor.file.as_ref().unwrap()).unwrap(),
                location.directory
            );
            assert!(!anchor.retired);
            assert_eq!(
                anchor.file.as_ref().unwrap().metadata().unwrap().nlink() != 0,
                moved
            );
        }
        assert_eq!(fixture.payload.metadata().unwrap().len(), 14);
        if moved {
            assert!(ticket
                .cleanup_other_locations(&fixture.staging, &fixture.record.original, None)
                .is_err());
            rustix::fs::renameat(
                &fixture.staging,
                "held-alternate",
                &fixture.staging,
                "alternate",
            )
            .unwrap();
        }
        ticket
            .cleanup_other_locations(&fixture.staging, &fixture.record.original, None)
            .unwrap();
        assert_eq!(directory.metadata().unwrap().nlink(), 0);
        assert!(ticket.0.state.lock().unwrap().cleanup_directories[0].retired);
        assert!(ticket.0.state.lock().unwrap().cleanup_directories[0]
            .file
            .is_none());
        mkdirat(&fixture.staging, "alternate", Mode::from_raw_mode(0o700)).unwrap();
        let replacement = directory_at(
            &fixture.staging,
            "alternate",
            0o700,
            fixture.base.metadata().unwrap().uid(),
        )
        .unwrap();
        ticket
            .cleanup_other_locations(&fixture.staging, &fixture.record.original, None)
            .unwrap();
        assert_ne!(identity(&replacement).unwrap(), location.directory);
        assert_ne!(replacement.metadata().unwrap().nlink(), 0);
        named(
            &fixture.staging,
            "alternate",
            identity(&replacement).unwrap(),
            FileType::Directory,
        )
        .unwrap();
    }
}

#[test]
fn missing_alternate_without_an_owned_anchor_is_unresolved() {
    let fixture = Fixture::new(true);
    let (directory, _) = empty_alternate(&fixture);
    unlinkat(&fixture.staging, "alternate", AtFlags::REMOVEDIR).unwrap();
    assert_eq!(directory.metadata().unwrap().nlink(), 0);
    let ticket = fixture.ticket.as_ref().unwrap();
    assert!(ticket
        .cleanup_other_locations(&fixture.staging, &fixture.record.original, None)
        .is_err());
    assert!(ticket
        .0
        .state
        .lock()
        .unwrap()
        .cleanup_directories
        .is_empty());
    assert!(matches!(
        ticket.current().unwrap().disposition,
        Disposition::Retained
    ));
    assert_eq!(fixture.payload.metadata().unwrap().len(), 14);
}

#[test]
fn disposed_record_directory_and_lease_keep_their_actual_anchors_until_retired() {
    for target in ["stage-one.json", RECORDS, LEASE] {
        let mut fixture = Fixture::new(true);
        let recovered = fixture.one_recovered();
        let scope = Arc::clone(&recovered.ticket.0.scope);
        let mut source = recovered.into_closed().ok().unwrap();
        source.discard().unwrap();
        drop(source);
        let result = scope.cleanup_empty_with(|parent, name, flags| {
            if name == target {
                rustix::fs::renameat(parent, name, parent, "held-original")?;
                if flags.contains(AtFlags::REMOVEDIR) {
                    mkdirat(parent, name, Mode::from_raw_mode(0o700))?;
                } else {
                    drop(regular_new(parent, name)?);
                }
            }
            unlink_entry(parent, name, flags)
        });
        assert!(result.is_err());
        {
            let cleanup = scope.cleanup.lock().unwrap();
            assert_eq!(cleanup.records.len(), 1);
            if target == "stage-one.json" {
                assert!(!cleanup.records[0].retired);
                assert_eq!(
                    cleanup.records[0]
                        .file
                        .as_ref()
                        .unwrap()
                        .metadata()
                        .unwrap()
                        .nlink(),
                    1
                );
                assert!(!cleanup.records_removed);
            } else if target == RECORDS {
                assert!(cleanup.records[0].retired);
                assert_ne!(scope.records.metadata().unwrap().nlink(), 0);
                assert!(!cleanup.records_removed);
            } else {
                assert!(cleanup.records_removed);
                assert_eq!(scope.lease.file().metadata().unwrap().nlink(), 1);
            }
            assert!(!cleanup.lease_removed);
        }
        assert!(scope.cleanup_empty().is_err());
        let parent = if target == "stage-one.json" {
            &scope.records
        } else {
            &scope.directory
        };
        rustix::fs::renameat(parent, "held-original", parent, target).unwrap();
        scope.cleanup_empty().unwrap();
        {
            let cleanup = scope.cleanup.lock().unwrap();
            assert!(cleanup.records_removed && cleanup.lease_removed);
            assert!(cleanup
                .records
                .iter()
                .all(|anchor| anchor.retired && anchor.file.is_none()));
        }
        assert_eq!(scope.records.metadata().unwrap().nlink(), 0);
        assert_eq!(scope.lease.file().metadata().unwrap().nlink(), 0);
        let mut replacement = regular_new(&scope.directory, LEASE).unwrap();
        replacement.write_all(b"new entry").unwrap();
        scope.cleanup_empty().unwrap();
        assert_eq!(replacement.metadata().unwrap().nlink(), 1);
    }
}

#[test]
fn retired_cleanup_anchors_release_fds_but_never_readopt_reused_names() {
    let fixture = Fixture::new(true);
    let mut retired = Vec::new();
    for name in ["first", "second", "third"] {
        let file = regular_new(&fixture.stage, name).unwrap();
        let mut anchor = CleanupAnchor {
            name: name.into(),
            identity: identity(&file).unwrap(),
            kind: FileType::RegularFile,
            file: Some(file),
            retired: false,
        };
        anchor.retire(&fixture.stage, &mut unlink_entry).unwrap();
        assert!(anchor.retired && anchor.file.is_none());
        let replacement = regular_new(&fixture.stage, name).unwrap();
        anchor
            .retire(&fixture.stage, &mut |_, _, _| {
                panic!("cached retirement cannot unlink a reused name")
            })
            .unwrap();
        assert_eq!(replacement.metadata().unwrap().nlink(), 1);
        named(
            &fixture.stage,
            name,
            identity(&replacement).unwrap(),
            FileType::RegularFile,
        )
        .unwrap();
        retired.push(anchor);
    }
    assert_eq!(retired.len(), 3);
    assert!(retired
        .iter()
        .all(|anchor| anchor.retired && anchor.file.is_none()));
    let file = regular_new(&fixture.stage, "pending").unwrap();
    let identity = identity(&file).unwrap();
    std::fs::hard_link(
        held_path(&fixture.stage).join("pending"),
        held_path(&fixture.stage).join("still-linked"),
    )
    .unwrap();
    let mut pending = CleanupAnchor {
        name: "pending".into(),
        identity,
        kind: FileType::RegularFile,
        file: Some(file),
        retired: false,
    };
    assert!(pending.retire(&fixture.stage, &mut unlink_entry).is_err());
    assert!(!pending.retired);
    let held = pending.file.as_ref().unwrap();
    assert_eq!(super::identity(held).unwrap(), identity);
    assert_eq!(held.metadata().unwrap().nlink(), 1);
}

#[test]
fn transient_admission_read_failure_never_replaces_existing_history() {
    let fixture = Fixture::new(true);
    let ticket = fixture.ticket.as_ref().unwrap();
    ticket.bind_stage(&fixture.payload_stage(97, 14)).unwrap();
    let (_directory, _) = empty_alternate(&fixture);
    ticket.discarding().unwrap();
    let expected = ticket.current().unwrap();
    let before = read_record(&ticket.0.scope.records, &ticket.0.name, ticket.0.scope.uid).unwrap();
    let before_identity = identity(&before.0).unwrap();
    assert_ne!(expected, ticket.0.initial);
    let mut observations = 0;
    assert!(ticket
        .ensure_admitted_with(|_, state| {
            observations += 1;
            assert_eq!(state.committed.as_ref().unwrap().0, expected);
            Err(io::Error::other(
                "controlled one-shot metadata read failure",
            ))
        })
        .is_err());
    assert_eq!(observations, 1);
    assert_eq!(ticket.current().unwrap(), expected);
    ticket.ensure_admitted().unwrap();
    let after = read_record(&ticket.0.scope.records, &ticket.0.name, ticket.0.scope.uid).unwrap();
    assert_eq!(after.1, expected);
    assert_eq!(identity(&after.0).unwrap(), before_identity);
    assert_eq!(fixture.payload.metadata().unwrap().len(), 14);
}

#[test]
fn swapped_payload_or_symlink_is_retained_without_following_or_deleting_it() {
    for link in [false, true] {
        let mut fixture = Fixture::new(true);
        unlinkat(&fixture.stage, PAYLOAD, AtFlags::empty()).unwrap();
        if link {
            symlink("/etc/passwd", held_path(&fixture.stage).join(PAYLOAD)).unwrap();
        } else {
            let mut replacement = regular_new(&fixture.stage, PAYLOAD).unwrap();
            replacement.write_all(b"foreign bytes").unwrap();
        }
        fixture.abandon();
        let scan = scan_orphans(&fixture.base).unwrap();
        assert!(scan.scopes[0].entries.is_empty());
        assert_eq!(scan.scopes[0].notices.len(), 1);
        assert!(statat(&fixture.stage, PAYLOAD, AtFlags::SYMLINK_NOFOLLOW).is_ok());
    }
}

#[test]
fn unknown_schema_and_unknown_record_are_preserved_without_replacement() {
    let mut fixture = Fixture::new(true);
    let records = &fixture.scope.as_ref().unwrap().records;
    let path = held_path(records).join("stage-one.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&saved::to_bytes(&fixture.record).unwrap()).unwrap();
    value["schema"] = serde_json::json!(999);
    seeddesk_atomic_file::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    let mut unknown = regular_new(records, "future-format").unwrap();
    unknown.write_all(b"untouched future record").unwrap();
    fixture.abandon();
    let scan = scan_orphans(&fixture.base).unwrap();
    assert!(scan.scopes[0].notices.len() >= 2);
    assert!(scan.scopes[0].entries.is_empty());
    let mut bytes = Vec::new();
    File::open(held_path(&scan.scopes[0].scope.records).join("future-format"))
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, b"untouched future record");
}

#[test]
fn atomic_post_rename_uncertainty_reconciles_only_the_exact_attempted_metadata() {
    let fixture = Fixture::new(true);
    let ticket = fixture.ticket.as_ref().unwrap();
    let mut attempted = fixture.record.clone();
    attempted.disposition = Disposition::Discarding;
    ticket.0.state.lock().unwrap().pending = Some(attempted.clone());
    // Controlled rename-before-sync result: leave the new inode at its name,
    // while the in-memory committed cache still names the old inode.
    seeddesk_atomic_file::write(
        held_path(&ticket.0.scope.records).join(&ticket.0.name),
        saved::to_bytes(&attempted).unwrap(),
    )
    .unwrap();
    assert_eq!(ticket.current().unwrap(), attempted);
    assert!(ticket.0.state.lock().unwrap().pending.is_none());
    let mut stranger = attempted.clone();
    stranger.offer.authorization_serial += 1;
    seeddesk_atomic_file::write(
        held_path(&ticket.0.scope.records).join(&ticket.0.name),
        saved::to_bytes(&stranger).unwrap(),
    )
    .unwrap();
    assert!(ticket.current().is_err());
    assert!(ticket.store(attempted).is_err());
}

#[test]
fn an_interrupted_retention_copy_is_preserved_as_unconfirmed_prefix() {
    let mut fixture = Fixture::new(true);
    let copy = RetentionCopy::reserve(&fixture.staging).unwrap();
    let location = copy.location().unwrap();
    copy.reservation.file().write_all_at(b"prefix", 0).unwrap();
    fixture
        .ticket
        .as_ref()
        .unwrap()
        .retention(location.clone(), false)
        .unwrap();
    unlinkat(&fixture.stage, PAYLOAD, AtFlags::empty()).unwrap();
    drop(copy);
    let recovered = fixture.one_recovered();
    assert!(matches!(
        recovered.state(),
        RecoveredState::ClosedUnconfirmed { bytes: 6, .. }
    ));
    let mut stage = recovered.into_closed().ok().unwrap();
    assert_eq!(stage.identity(), location.payload);
    assert!(stage.completeness.reason.contains("prefix"));
    let id = stage_id(92, stage.identity(), 6);
    stage.bind_recovery_stage(&id).unwrap();
    assert!(matches!(
        stage.retention_step().unwrap(),
        RetentionProgress::Durable(_)
    ));
    stage.discard().unwrap();
    assert!(statat(&fixture.staging, "stage-one", AtFlags::SYMLINK_NOFOLLOW).is_err());
}

#[test]
fn a_bounded_unlinked_copy_keeps_original_fd_and_never_claims_partial_durability() {
    let fixture = Fixture::new(true);
    let bytes = vec![7u8; COPY_BYTES + 3];
    fixture.payload.set_len(0).unwrap();
    fixture.payload.write_all_at(&bytes, 0).unwrap();
    let ticket = fixture.ticket.as_ref().unwrap();
    let mut record = fixture.record.clone();
    record.closed.as_mut().unwrap().bytes = bytes.len() as u64;
    ticket.store(record).unwrap();
    ticket
        .bind_stage(&fixture.payload_stage(93, bytes.len() as u64))
        .unwrap();
    unlinkat(&fixture.stage, PAYLOAD, AtFlags::empty()).unwrap();
    let mut copy = RetentionCopy::reserve(&fixture.staging).unwrap();
    assert!(
        matches!(copy.step(&fixture.payload, bytes.len() as u64, ticket, &fixture.staging).unwrap(), RetentionProgress::Pending { copied, .. } if copied == COPY_BYTES as u64)
    );
    assert!(!ticket.current().unwrap().retention.unwrap().complete);
    assert_eq!(fixture.payload.metadata().unwrap().nlink(), 0);
    assert!(matches!(
        copy.step(
            &fixture.payload,
            bytes.len() as u64,
            ticket,
            &fixture.staging
        )
        .unwrap(),
        RetentionProgress::Durable(_)
    ));
    assert!(ticket.current().unwrap().retention.unwrap().complete);
}

#[test]
fn durable_handoff_requires_actual_closed_named_bytes_and_exact_reducer_lease() {
    let fixture = Fixture::new(true);
    let scope = fixture.scope.as_ref().unwrap();
    assert!(scope.handoff().is_err());
    let id = fixture.payload_stage(90, 14);
    fixture.ticket.as_ref().unwrap().bind_stage(&id).unwrap();
    let handoff = scope.handoff().unwrap();
    assert_eq!(handoff.stages()[0].stage_id(), Some(&id));
    assert_eq!(
        handoff.stages()[0].identity(),
        fixture.record.original.payload
    );
}

#[test]
fn copied_publication_keeps_its_actual_receipt_and_disposition_retry_is_idempotent() {
    let mut fixture = Fixture::new(true);
    let recovered = fixture.one_recovered();
    let ticket = recovered.ticket.clone();
    let mut source = recovered.into_closed().ok().unwrap();
    let id = stage_id(94, source.identity(), source.bytes);
    source.bind_recovery_stage(&id).unwrap();
    mkdirat(&fixture.base, "saved", Mode::from_raw_mode(0o700)).unwrap();
    let directory = directory_at(
        &fixture.base,
        "saved",
        0o700,
        fixture.base.metadata().unwrap().uid(),
    )
    .unwrap();
    let mut copy = PublishDirectory::from_file(directory)
        .unwrap()
        .stage()
        .unwrap();
    copy.file().write_all_at(b"received bytes", 0).unwrap();
    let published = copy.publish("received.txt").unwrap();
    source.accept_copied_publication(&id, &published).unwrap();
    source.discard().unwrap();
    let record = ticket.current().unwrap();
    assert!(
        matches!(record.disposition, Disposition::Published { file, bytes: 14, .. } if file.device == published.file.device && file.inode == published.file.inode)
    );
    ticket.0.scope.cleanup_empty().unwrap();
    // The exact disposition was already synced. A later retry must not try
    // to recreate metadata after intentional pruning of the old scope ledger.
    source.discard().unwrap();
    assert_eq!(source.bytes, 14);
}

#[test]
fn unrecorded_private_data_blocks_scope_handoff_without_deletion() {
    let fixture = Fixture::new(true);
    let id = fixture.payload_stage(95, 14);
    fixture.ticket.as_ref().unwrap().bind_stage(&id).unwrap();
    mkdirat(
        &fixture.staging,
        "unknown-stage",
        Mode::from_raw_mode(0o700),
    )
    .unwrap();
    assert!(fixture.scope.as_ref().unwrap().handoff().is_err());
    assert!(statat(&fixture.staging, "unknown-stage", AtFlags::SYMLINK_NOFOLLOW).is_ok());
}

#[test]
fn custody_receipt_matches_full_original_data_while_copy_inode_may_differ() {
    let fixture = Fixture::new(true);
    let id = fixture.payload_stage(101, 14);
    let ticket = fixture.ticket.as_ref().unwrap();
    ticket.bind_stage(&id).unwrap();
    let durable = ticket.receipt().unwrap();
    let data = ReceivedData {
        stage: id,
        completeness: Completeness::Unconfirmed {
            reason: fixture.record.closed.as_ref().unwrap().reason.clone(),
        },
    };
    let receipt = durable.receipt(&offer().transfer, &data).unwrap();
    assert_eq!(receipt.data, data);
    assert_eq!(receipt.recovery.record, "stage-one.json");
    let mut wrong = data.clone();
    wrong.completeness = Completeness::Confirmed;
    assert!(durable.receipt(&offer().transfer, &wrong).is_err());
    wrong = data.clone();
    wrong.stage.lease += 1;
    assert!(durable.receipt(&offer().transfer, &wrong).is_err());
    let mut transfer = offer().transfer;
    transfer.incarnation += 1;
    assert!(durable.receipt(&transfer, &data).is_err());
}

#[test]
fn historical_destination_is_persisted_but_never_recreates_its_directory_lease() {
    let mut fixture = Fixture::new(true);
    let recovered = fixture.one_recovered();
    assert_eq!(recovered.historical_destination(), &destination());
    let mut record = fixture.record.clone();
    record.destination.name = "../escape".into();
    assert!(record.settled().is_err());
    let mut record = fixture.record.clone();
    record.destination.directory.lease = 0;
    assert!(record.settled().is_err());
    assert!(recovered.into_closed().is_ok());
}

#[test]
fn unexpected_scope_and_root_data_prevent_global_custody_without_deletion() {
    let fixture = Fixture::new(true);
    fixture
        .ticket
        .as_ref()
        .unwrap()
        .bind_stage(&fixture.payload_stage(102, 14))
        .unwrap();
    let mut unknown = regular_new(&fixture.directory, "unknown-data").unwrap();
    unknown.write_all(b"keep me").unwrap();
    assert!(fixture.scope.as_ref().unwrap().handoff().is_err());
    assert_eq!(unknown.metadata().unwrap().len(), 7);
    unlinkat(&fixture.directory, "unknown-data", AtFlags::empty()).unwrap();
    fixture
        .root
        .set_permissions(Permissions::from_mode(0o700))
        .unwrap();
    let mut unknown = regular_new(&fixture.root, "foreign-payload").unwrap();
    unknown.write_all(b"keep me too").unwrap();
    fixture
        .root
        .set_permissions(Permissions::from_mode(0o500))
        .unwrap();
    assert!(fixture.scope.as_ref().unwrap().handoff().is_err());
    assert_eq!(unknown.metadata().unwrap().len(), 11);
}

#[test]
fn actual_unlinked_publication_survives_disposition_failure_and_retries_without_republishing() {
    use crate::destination::{DirectoryLease, Publication};
    use seeddesk_app_services::obex_protocol::domain::PublicationResult;
    use std::sync::atomic::AtomicBool;
    let mut fixture = Fixture::new(true);
    let recovered = fixture.one_recovered();
    let ticket = recovered.ticket.clone();
    let mut source = recovered.into_closed().ok().unwrap();
    let id = stage_id(103, source.identity(), source.bytes);
    source.bind_recovery_stage(&id).unwrap();
    unlinkat(&fixture.stage, PAYLOAD, AtFlags::empty()).unwrap();
    assert_eq!(source.payload().metadata().unwrap().nlink(), 0);
    mkdirat(&fixture.base, "chosen", Mode::from_raw_mode(0o700)).unwrap();
    let chosen = directory_at(
        &fixture.base,
        "chosen",
        0o700,
        fixture.base.metadata().unwrap().uid(),
    )
    .unwrap();
    let chosen_identity = identity(&chosen).unwrap();
    let directory = DirectoryLease::from_held(
        chosen.try_clone().unwrap(),
        seeddesk_atomic_file::FileIdentity {
            device: chosen_identity.device,
            inode: chosen_identity.inode,
        },
        45,
    )
    .unwrap();
    let destination = Destination {
        directory: directory.identity().clone(),
        name: "saved.txt".into(),
    };
    let mut publication =
        Publication::new(source.offer().transfer.clone(), id, destination).unwrap();
    let stopped = AtomicBool::new(false);
    assert!(matches!(
        publication.attempt(&directory, &mut source, &stopped),
        PublicationResult::Published { bytes: 14 }
    ));
    let saved = regular_at(&chosen, "saved.txt", fixture.base.metadata().unwrap().uid()).unwrap();
    let saved_identity = identity(&saved).unwrap();
    // Move the exact metadata capability aside after commit, then restore it.
    // This refuses a disposition write without inventing a new record/file.
    renameat_with(
        &ticket.0.scope.directory,
        RECORDS,
        &ticket.0.scope.directory,
        "custody-held",
        RenameFlags::NOREPLACE,
    )
    .unwrap();
    assert!(publication.cleanup_published(&mut source).is_err());
    assert!(matches!(
        publication.attempt(&directory, &mut source, &stopped),
        PublicationResult::Published { bytes: 14 }
    ));
    assert_eq!(
        identity(
            &regular_at(&chosen, "saved.txt", fixture.base.metadata().unwrap().uid()).unwrap()
        )
        .unwrap(),
        saved_identity
    );
    let mut bytes = Vec::new();
    regular_at(&chosen, "saved.txt", fixture.base.metadata().unwrap().uid())
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, b"received bytes");
    renameat_with(
        &ticket.0.scope.directory,
        "custody-held",
        &ticket.0.scope.directory,
        RECORDS,
        RenameFlags::NOREPLACE,
    )
    .unwrap();
    publication.cleanup_published(&mut source).unwrap();
    publication.cleanup_published(&mut source).unwrap();
    assert!(
        matches!(ticket.current().unwrap().disposition, Disposition::Published { file, bytes: 14, .. } if file == saved_identity)
    );
    assert_eq!(saved.metadata().unwrap().len(), 14);
}

#[test]
fn adopted_unlinked_custody_survives_dropping_both_original_and_copy_descriptors() {
    let mut fixture = Fixture::new(true);
    let recovered = fixture.one_recovered();
    let ticket = recovered.ticket.clone();
    let mut source = recovered.into_closed().ok().unwrap();
    let original = source.identity();
    let id = stage_id(104, original, source.bytes);
    source.bind_recovery_stage(&id).unwrap();
    unlinkat(&fixture.stage, PAYLOAD, AtFlags::empty()).unwrap();
    // Release the fixture's extra payload FD too; source is the only original
    // payload authority until durable copy plus whole-scope handoff succeeds.
    fixture.payload = fixture.base.try_clone().unwrap();
    let RetentionProgress::Durable(durable) = source.retention_step().unwrap() else {
        panic!("fourteen bytes fit one retained worker step");
    };
    assert_ne!(durable.identity(), original);
    let data = ReceivedData {
        stage: id,
        completeness: Completeness::Unconfirmed {
            reason: source.completeness.reason.clone(),
        },
    };
    let receipt = durable.receipt(&source.offer().transfer, &data).unwrap();
    assert_eq!(receipt.data, data);
    assert_eq!(receipt.recovery.payload_inode, durable.identity().inode);
    let handoff = ticket.0.scope.handoff().unwrap();
    assert_eq!(handoff.stages(), &[*durable]);
    drop(source);
    drop(ticket);
    let mut scan = scan_orphans(&fixture.base).unwrap();
    assert!(scan.notices.is_empty());
    let recovered = scan.scopes[0].entries.remove(0);
    assert!(matches!(
        recovered.state(),
        RecoveredState::ClosedUnconfirmed { bytes: 14, .. }
    ));
    let mut reopened = recovered.into_closed().ok().unwrap();
    let mut bytes = Vec::new();
    reopened
        .held_file()
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, b"received bytes");
    reopened.discard().unwrap();
}
