//! Tuple lifecycle and real wire ordering, independent of GIO presentation wrappers.
use super::*;
use crate::gvfs::{test_native_binding as fixture, tracker_protocol};
use endpoint::{Call, Kind};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
};
#[track_caller]
fn claim(
    registry: &mut lease_registry::Registry,
    epoch: u64,
    path: &str,
    transport: Transport,
    arrival: Option<&str>,
    baseline: &BTreeSet<tracker_protocol::Key>,
) -> Result<lease_registry::Lease, Failure> {
    registry.claim(fixture::handle(epoch), path, transport, arrival, baseline)
}
#[test]
fn complete_tuples_refuse_old_arrivals_unowned_baselines_and_ambiguous_selectors() {
    let first = fixture::record(":1.10", "/mount/1", "mtp");
    let mut registry = lease_registry::Registry::new();
    registry.reconcile(vec![first.clone()]).unwrap();
    let baseline = registry.keys();
    let empty = BTreeSet::new();
    assert!(claim(
        &mut registry,
        1,
        &first.advertised,
        Transport::Mtp,
        Some("arrival-a"),
        &baseline
    )
    .is_err());
    claim(
        &mut registry,
        1,
        &first.advertised,
        Transport::Mtp,
        Some("arrival-a"),
        &empty,
    )
    .unwrap();
    claim(
        &mut registry,
        2,
        &first.advertised,
        Transport::Mtp,
        Some("arrival-a"),
        &baseline,
    )
    .unwrap();
    assert_eq!(registry.members(&fixture::handle(1)).len(), 2);
    assert!(claim(
        &mut registry,
        3,
        &first.advertised,
        Transport::Mtp,
        Some("arrival-b"),
        &empty
    )
    .is_err());
    let gone = registry.retire_arrival("arrival-a").unwrap();
    assert_eq!(gone.len(), 2);
    // A complete older receipt cannot resurrect its quarantined registration.
    registry.reconcile(vec![first.clone()]).unwrap();
    assert!(claim(
        &mut registry,
        3,
        &first.advertised,
        Transport::Mtp,
        Some("arrival-b"),
        &empty
    )
    .is_err());
    let mut next = first.clone();
    next.key.path = "/mount/2".into();
    registry.reconcile(vec![next.clone()]).unwrap();
    claim(
        &mut registry,
        3,
        &next.advertised,
        Transport::Mtp,
        Some("arrival-b"),
        &empty,
    )
    .unwrap();
    assert!(registry.remove(&first.key).unwrap().is_empty());
    assert!(registry.current(&fixture::handle(3)));
    let mut ambiguous = next.clone();
    ambiguous.key.path = "/mount/3".into();
    registry.add(ambiguous).unwrap();
    assert!(claim(
        &mut registry,
        4,
        &next.advertised,
        Transport::Mtp,
        Some("arrival-b"),
        &empty
    )
    .is_err());
    assert_eq!(
        registry.owner_lost(":1.10").unwrap(),
        vec![fixture::handle(3)]
    );
    assert!(!registry.current(&fixture::handle(3)));

    let mut prefixed = fixture::record(":1.30", "/mount/1", "dav");
    prefixed.prefix = "/share".into();
    assert_eq!(
        prefixed
            .selected(&prefixed.advertised, Transport::Davs)
            .as_deref(),
        Some("/")
    );
    assert_eq!(
        prefixed
            .selected(&format!("{}/item", prefixed.advertised), Transport::Davs)
            .as_deref(),
        Some("/item")
    );
    assert_eq!(
        prefixed
            .selected(
                &format!("{}/folder/item", prefixed.advertised),
                Transport::Davs
            )
            .as_deref(),
        Some("/folder/item")
    );
    for suffix in ["-other", "/../item", "/folder/./item", "/folder/../item"] {
        assert!(prefixed
            .selected(&format!("{}{suffix}", prefixed.advertised), Transport::Davs)
            .is_none());
    }
    assert!(prefixed
        .selected(&prefixed.advertised, Transport::Smb)
        .is_none());
    let mut registry = lease_registry::Registry::new();
    registry.reconcile(vec![prefixed.clone()]).unwrap();
    let root = claim(
        &mut registry,
        4,
        &prefixed.advertised,
        Transport::Davs,
        None,
        &empty,
    )
    .unwrap();
    let keys = registry.keys();
    let child = claim(
        &mut registry,
        5,
        &format!("{}/item", prefixed.advertised),
        Transport::Davs,
        None,
        &keys,
    )
    .unwrap();
    assert_eq!(root.base, "/");
    assert_eq!(child.base, "/item");
    assert_eq!(root.key, child.key);
    assert_eq!(registry.members(&fixture::handle(4)).len(), 2);
}
#[test]
fn tracker_codec_rejects_partial_duplicate_and_foreign_tuple_shapes() {
    let record = fixture::record(":1.4", "/mount/1", "mtp");
    let value = fixture::value(&record);
    assert_eq!(tracker_protocol::record(&value).unwrap().key, record.key);
    let body = |items| {
        vec![Value::Array {
            element: tracker_protocol::RECORD.into(),
            items,
        }]
    };
    assert!(tracker_protocol::records(&body(vec![value.clone(), value.clone()])).is_err());
    let Value::Struct(mut fields) = value else {
        unreachable!()
    };
    fields.pop();
    assert!(tracker_protocol::record(&Value::Struct(fields)).is_err());
    for owner in ["org.gtk.vfs.Daemon", ":invalid", ":1."] {
        let mut invalid = record.clone();
        invalid.key.owner = owner.into();
        assert!(tracker_protocol::record(&fixture::value(&invalid)).is_err());
    }
    let mut invalid = record.clone();
    invalid.prefix = "/a/../b".into();
    assert!(tracker_protocol::record(&fixture::value(&invalid)).is_err());
    let mut registry = lease_registry::Registry::new();
    registry.add(record.clone()).unwrap();
    assert!(
        claim(
            &mut registry,
            1,
            &record.advertised,
            Transport::Mtp,
            None,
            &BTreeSet::new()
        )
        .is_err(),
        "incomplete observation cannot authorize a lease"
    );
}
#[test]
fn actual_unmounted_before_original_reply_preserves_exact_retirement_and_failure() {
    for mode in ["unmount-success", "unmount-error"] {
        let bus = crate::SessionBus::start(None, None).unwrap();
        let mut backend = fixture::Fixture::start(&bus, mode);
        let bound = endpoint::bound("gvfs.fixture", 120);
        let mut actor =
            Actor::bootstrap(fixture::connection(&bus), backend.daemon.clone(), &*bound).unwrap();
        actor.register_fuse(&*bound).unwrap();
        let handle = fixture::handle(1);
        let lease = actor
            .registry
            .lock()
            .unwrap()
            .claim(
                handle.clone(),
                "/advertised/gvfs/source",
                Transport::Mtp,
                Some("arrival"),
                &BTreeSet::new(),
            )
            .unwrap();
        let (tx, rx) = mpsc::sync_channel(1).unwrap();
        actor
            .operations
            .admit(
                Call {
                    lease,
                    member: "Unmount",
                    body: vec![
                        Value::Str(String::new()),
                        Value::ObjectPath("/".into()),
                        Value::Uint32(0),
                    ],
                    kind: Kind::Simple,
                    callback: None,
                    handle: None,
                    bound: Arc::clone(&bound),
                    answer: tx,
                    parts: None,
                },
                &mut actor.connection,
            )
            .unwrap();
        let mut saw_retirement = false;
        while !actor.operations.pending.is_empty() {
            for message in fixture::next(&mut actor.connection) {
                actor.signal(&message).unwrap();
                if message.member.as_deref() == Some("Unmounted") {
                    saw_retirement = true;
                    backend.control.write_all(b"U").unwrap();
                    assert!(!actor.registry.lock().unwrap().current(&handle));
                    assert_eq!(
                        actor.operations.pending.len(),
                        1,
                        "retirement does not discharge the original native call"
                    );
                }
                if message.reply_serial.is_some() {
                    assert!(message.path.is_none() && message.interface.is_none());
                }
                actor
                    .operations
                    .observe(message, &mut actor.connection)
                    .unwrap();
            }
        }
        assert!(saw_retirement);
        let response = rx.recv().unwrap().unwrap();
        let api = native::api::Api::load().unwrap();
        if mode == "unmount-error" {
            let (failure, fact) = api.reply_failure(&response.message);
            assert_eq!(failure.kind, FailureKind::Permission);
            assert_eq!(failure.native.unwrap().code, 14);
            assert_eq!(fact.unwrap().code, 14);
        } else {
            api.check_reply(&response.message).unwrap();
        }
        assert!(!actor.registry.lock().unwrap().current(&handle));
        backend.finish();
    }
}
#[test]
fn one_cumulative_scan_and_probe_budget_never_resets_for_intermediate_work() {
    use seeddesk_core::clock::{harness::HarnessClock, Watchdog};
    let directory = tempfile::tempdir().unwrap();
    let clock = HarnessClock::install(directory.path());
    for name in [
        "gvfs.enumerate",
        "gvfs.stream_probe",
        "gvfs.tracker_control",
        "gvfs.native_pull",
        "gvfs.query",
    ] {
        clock.opt_in_watchdog(Watchdog::named(name));
    }
    let outer = endpoint::bound("gvfs.enumerate", 60);
    clock.advance(std::time::Duration::from_secs(59));
    let inner = endpoint::bound("gvfs.tracker_control", 5);
    let combined = Combined {
        outer: &*inner,
        operation: Some(&*outer),
    };
    assert_eq!(
        combined.remaining(),
        Some(std::time::Duration::from_secs(1))
    );
    clock.advance(std::time::Duration::from_secs(1));
    assert!(combined.remaining().is_none());
    let probe = endpoint::bound("gvfs.stream_probe", 60);
    clock.advance(std::time::Duration::from_secs(60));
    let (mut stream, peer) = std::os::unix::net::UnixStream::pair().unwrap();
    assert_eq!(
        stream_probe::close(&mut stream, &*probe)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::TimedOut
    );
    seeddesk_core::socket_end::end_socket(&stream);
    drop(peer);

    let outer = endpoint::bound("gvfs.native_pull", 1800);
    let terminal = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut operations = endpoint::Operations::new();
    operations
        .fences
        .push((Arc::clone(&outer), Arc::clone(&terminal)));
    clock.advance(std::time::Duration::from_secs(1799));
    let query = endpoint::bound("gvfs.query", 60);
    assert_eq!(
        Combined {
            outer: &*query,
            operation: Some(&*outer)
        }
        .remaining(),
        Some(std::time::Duration::from_secs(1))
    );
    clock.advance(std::time::Duration::from_secs(1));
    assert_eq!(query.remaining(), Some(std::time::Duration::from_secs(59)));
    let (socket, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut connection = crate::dbus::Connection::from_peer(socket).unwrap();
    let (answer, _reply) = mpsc::sync_channel(1).unwrap();
    assert!(operations
        .admit(
            Call {
                lease: lease_registry::Lease {
                    key: tracker_protocol::Key {
                        owner: ":1.5".into(),
                        path: "/mount/1".into()
                    },
                    base: "/item".into(),
                    incarnation: 1,
                },
                member: "QueryInfo",
                body: vec![],
                kind: Kind::Simple,
                callback: None,
                handle: None,
                bound: query,
                answer,
                parts: None,
            },
            &mut connection
        )
        .is_err());
    assert!(
        operations.pending.is_empty(),
        "no preflight dispatch after outer expiry"
    );
    terminal.store(true, std::sync::atomic::Ordering::Release);
    operations.check().unwrap();
    assert!(
        operations.fences.is_empty(),
        "actual terminal releases the envelope before local copy"
    );
}

#[test]
fn backend_owner_death_retires_all_aliases_while_tracker_and_bridge_scope_stay_live() {
    let bus = crate::SessionBus::start(None, None).unwrap();
    let mut backend = fixture::Fixture::start(&bus, "read");
    let bound = endpoint::bound("gvfs.fixture", 120);
    let mut actor =
        Actor::bootstrap(fixture::connection(&bus), backend.daemon.clone(), &*bound).unwrap();
    actor.register_fuse(&*bound).unwrap();
    for epoch in [1, 2] {
        actor
            .registry
            .lock()
            .unwrap()
            .claim(
                fixture::handle(epoch),
                "/advertised/gvfs/source",
                Transport::Mtp,
                Some("still-present-arrival"),
                &BTreeSet::new(),
            )
            .unwrap();
    }
    backend.control.write_all(b"E").unwrap();
    backend.witness(b'D');
    while actor.registry.lock().unwrap().current(&fixture::handle(1)) {
        for message in fixture::next(&mut actor.connection) {
            actor.signal(&message).unwrap();
            actor
                .operations
                .observe(message, &mut actor.connection)
                .unwrap();
        }
    }
    assert!(!actor.registry.lock().unwrap().current(&fixture::handle(2)));
    actor.refresh(&*bound).unwrap();
    let response = actor
        .control(
            BUS_SERVICE,
            BUS_PATH,
            BUS_INTERFACE,
            "GetConnectionUnixProcessID",
            vec![Value::Str(backend.daemon.clone())],
            &*bound,
        )
        .unwrap();
    assert_eq!(response.body, [Value::Uint32(backend.process.0.id())]);
    assert!(actor.registry.lock().unwrap().complete);
    backend.finish();
}
#[test]
fn tracker_bootstrap_register_fuse_and_refresh_share_the_original_budget() {
    let bus = crate::SessionBus::start(None, None).unwrap();
    let backend = fixture::Fixture::start(&bus, "expire");
    let control = std::cell::RefCell::new(backend.control.try_clone().unwrap());
    control.borrow().set_nonblocking(true).unwrap();
    let spent = std::cell::Cell::new(false);
    let original = || {
        let mut byte = [0];
        match control.borrow_mut().read(&mut byte) {
            Ok(1) => {
                assert_eq!(byte, [b'F']);
                spent.set(true);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            other => panic!("fixture gate failed: {other:?}"),
        }
        if spent.get() {
            None
        } else {
            Some(std::time::Duration::from_secs(5))
        }
    };
    let mut actor =
        Actor::bootstrap(fixture::connection(&bus), backend.daemon.clone(), &original).unwrap();
    assert!(actor.register_fuse(&original).is_err());
    assert!(spent.get());
    assert!(
        !actor.registry.lock().unwrap().complete,
        "expired bootstrap cannot certify a complete route receipt"
    );
    backend.finish();
}

#[test]
fn unknown_unmounted_tuples_cannot_resurrect_and_authority_overflow_fails_closed() {
    let record = fixture::record(":1.10", "/mount/1", "mtp");
    let mut registry = lease_registry::Registry::new();
    assert!(registry.remove(&record.key).unwrap().is_empty());
    registry.reconcile(vec![record.clone()]).unwrap();
    assert!(registry.keys().is_empty());
    assert!(registry
        .claim(
            fixture::handle(1),
            &record.advertised,
            Transport::Mtp,
            Some("arrival"),
            &BTreeSet::new()
        )
        .is_err());
    assert!(registry.add(record.clone()).is_err());
    // Releasing dead-owner history cannot affect a distinct current owner.
    registry.owner_lost(&record.key.owner).unwrap();
    let mut next = record.clone();
    next.key.owner = ":1.11".into();
    registry.reconcile(vec![next.clone()]).unwrap();
    registry
        .claim(
            fixture::handle(2),
            &next.advertised,
            Transport::Mtp,
            Some("fresh-arrival"),
            &BTreeSet::new(),
        )
        .unwrap();
    assert!(registry.remove(&record.key).unwrap().is_empty());
    assert!(registry.current(&fixture::handle(2)));

    let mut bounded = lease_registry::Registry::new();
    for index in 0..MAX_DEVICES + MAX_MOUNTS {
        let key = tracker_protocol::Key {
            owner: ":1.20".into(),
            path: format!("/mount/{index}"),
        };
        bounded.remove(&key).unwrap();
    }
    assert!(bounded.remove(&record.key).is_err());
    assert!(!bounded.complete);
    // Never evict an old tombstone or recover from a forgotten overflow key.
    bounded.owner_lost(":1.20").unwrap();
    assert!(bounded.reconcile(vec![record.clone()]).is_err());
    assert!(bounded.add(record).is_err());
}
