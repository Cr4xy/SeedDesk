use super::super::{
    discovery::{Bus, ProcessBirth},
    test_support::{
        daemon_error, daemon_reply, name_change, pair, peer_bus, read_fd_string, send_peer, temp_fd,
    },
};
use super::*;
use seeddesk_core::dbus::MessageKind;
use std::{
    fs,
    io::Read,
    os::unix::net::{UnixListener, UnixStream},
};

const SERVICE: &str = "org.example.ExactSource";

fn services(values: &[&str]) -> BTreeSet<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[track_caller]
fn send_and_pump(wire: &mut Bus, transport: &mut Transport, message: Message) -> Vec<SourceEvent> {
    send_peer(wire, message);
    transport.pump()
}

fn source(bus: &PeerIdentity) -> (Source, Bus) {
    let (mut connection, mock_bus) = pair();
    connection.unique_name = ":host.source".into();
    let recipients = BTreeMap::from([(
        SERVICE.into(),
        Recipient {
            bus: bus.clone(),
            service: SERVICE.into(),
            owner: ":target.1".into(),
            process: ProcessBirth {
                pid: 17,
                start_ticks: 55,
            },
        },
    )]);
    (
        Source::from_peer(
            Peer {
                identity: bus.clone(),
                connection,
                recipients,
                services: services(&[SERVICE]),
                publication: None,
            },
            services(&[SERVICE, ":target.1"]),
        ),
        mock_bus,
    )
}

#[test]
fn exact_lease_interests_union_without_domain_policy_and_pin_each_incarnation() {
    let directory = tempfile::tempdir().unwrap();
    let (bus, _listener) = peer_bus(directory.path(), "bus", "a");
    let mut registry = Registry::default();
    registry
        .register(
            LeaseId(1),
            bus.clone(),
            services(&["org.example.Native", "org.example.Shared"]),
        )
        .unwrap();
    registry
        .register(
            LeaseId(2),
            bus.clone(),
            services(&["org.example.Media", "org.example.Shared"]),
        )
        .unwrap();
    assert_eq!(
        registry.desired(),
        BTreeMap::from([(
            bus.clone(),
            services(&[
                "org.example.Native",
                "org.example.Media",
                "org.example.Shared"
            ])
        )])
    );
    registry
        .set_services(LeaseId(1), services(&["org.example.Replacement"]))
        .unwrap();
    assert_eq!(
        registry.desired()[&bus],
        services(&[
            "org.example.Replacement",
            "org.example.Media",
            "org.example.Shared"
        ])
    );
    assert!(registry.set_services(LeaseId(77), BTreeSet::new()).is_err());
    let mut replacement = bus.clone();
    replacement.guid = "b".repeat(32);
    assert!(registry
        .register(LeaseId(1), replacement.clone(), BTreeSet::new())
        .is_err());
    assert!(registry
        .register(LeaseId(3), replacement, BTreeSet::new())
        .is_err());
    registry.release(LeaseId(1));
    assert_eq!(
        registry.desired()[&bus],
        services(&["org.example.Media", "org.example.Shared"])
    );
    registry.release_bus(&bus);
    assert!(registry.desired().is_empty());
}

#[test]
fn domain_leases_share_one_source_connection_until_the_last_lease_ends() {
    let directory = tempfile::tempdir().unwrap();
    let (bus, _listener) = peer_bus(directory.path(), "bus", "a");
    let (source, mut mock_bus) = source(&bus);
    let fd = source.peer.connection.fd();
    let mut transport = Transport::new(0);
    transport.sources.insert(bus.clone(), source);
    let mut registry = Registry::default();
    registry
        .register(LeaseId(1), bus.clone(), services(&[SERVICE]))
        .unwrap();
    registry
        .register(LeaseId(2), bus.clone(), services(&[SERVICE]))
        .unwrap();
    assert!(transport.reconcile(&registry).unwrap().is_empty());
    assert_eq!(transport.poll_entries().len(), 1);
    assert_eq!(transport.poll_entries()[0].fd, fd);
    assert_eq!(transport.unique_name(&bus), Some(":host.source"));
    assert_eq!(
        transport.recipient(&bus, SERVICE).unwrap().owner,
        ":target.1"
    );
    registry.release(LeaseId(1));
    assert!(transport.reconcile(&registry).unwrap().is_empty());
    assert_eq!(transport.poll_entries().len(), 1);
    registry.release(LeaseId(2));
    assert!(
        matches!(transport.reconcile(&registry).unwrap().as_slice(), [SourceEvent::Removed { bus: removed }] if removed == &bus)
    );
    assert!(transport.poll_entries().is_empty());
    assert!(mock_bus.receive().is_err());
}

#[test]
fn service_replacement_emits_an_empty_batch_and_keeps_the_same_live_source() {
    let directory = tempfile::tempdir().unwrap();
    let (bus, _listener) = peer_bus(directory.path(), "bus", "a");
    let (source, mut mock_bus) = source(&bus);
    let fd = source.peer.connection.fd();
    let mut transport = Transport::new(0);
    transport.sources.insert(bus.clone(), source);
    let mut registry = Registry::default();
    registry
        .register(LeaseId(1), bus.clone(), BTreeSet::new())
        .unwrap();
    let events = transport.reconcile(&registry).unwrap();
    assert!(
        matches!(events.as_slice(), [SourceEvent::Batch { bus: changed, messages, owners, recipients }] if changed == &bus && messages.is_empty() && owners.is_empty() && recipients.is_empty())
    );
    assert_eq!(transport.poll_entries()[0].fd, fd);
    assert!(transport.recipient(&bus, SERVICE).is_none());
    assert!(transport.reconcile(&registry).unwrap().is_empty());
    assert!(
        mock_bus.receive().unwrap().is_empty(),
        "empty exact interests need no bus query or replacement connection"
    );
}

#[test]
fn shared_batches_preserve_original_descriptors_and_apply_owner_fences_before_fanout() {
    let directory = tempfile::tempdir().unwrap();
    let (bus_a, _a) = peer_bus(directory.path(), "a", "a");
    let (bus_b, _b) = peer_bus(directory.path(), "b", "a");
    let (source_a, mut mock_a) = source(&bus_a);
    let (source_b, mut mock_b) = source(&bus_b);
    let mut transport = Transport::new(0);
    transport.sources.insert(bus_a.clone(), source_a);
    transport.sources.insert(bus_b.clone(), source_b);
    let mut call = Message::call(
        ":host.source",
        "/org/example/Source",
        "org.example.Methods",
        "Invoke",
    );
    call.sender = Some(":caller.1".into());
    let fd = call
        .attach_unix_fd(temp_fd(b"shared native descriptor"))
        .unwrap();
    call.body = vec![fd];
    send_peer(&mut mock_a, call);
    let events = send_and_pump(
        &mut mock_b,
        &mut transport,
        name_change(":target.1", ":target.1", ""),
    );
    assert!(
        transport.recipient(&bus_b, SERVICE).is_none(),
        "every source cache is fenced before any adapter receives the earlier bus's batch"
    );
    let messages = events
        .iter()
        .find_map(|event| match event {
            SourceEvent::Batch { bus, messages, .. } if bus == &bus_a => Some(messages.clone()),
            _ => None,
        })
        .unwrap();
    let another_domain = messages.clone();
    assert!(Arc::ptr_eq(&messages, &another_domain));
    assert_eq!(another_domain[0].sender.as_deref(), Some(":caller.1"));
    assert_eq!(another_domain[0].unix_fd_count(), 1);
    assert_eq!(
        read_fd_string(another_domain[0].unix_fd(0).unwrap()),
        "shared native descriptor"
    );
    assert!(events.iter().any(|event| matches!(event, SourceEvent::Batch { bus, owners, messages, .. } if bus == &bus_b && owners.len() == 1 && messages[0].kind == MessageKind::Signal)));
    assert_eq!(
        transport.poll_entries().len(),
        2,
        "a registered live bus retains one common source even without recipients"
    );
}

#[test]
fn a_failed_source_is_removed_once_while_other_domains_share_assigned_serials() {
    let directory = tempfile::tempdir().unwrap();
    let (bus_a, _a) = peer_bus(directory.path(), "a", "a");
    let (bus_b, _b) = peer_bus(directory.path(), "b", "a");
    let (source_a, mut mock_a) = source(&bus_a);
    let (source_b, mock_b) = source(&bus_b);
    let mut transport = Transport::new(0);
    transport.sources.insert(bus_a.clone(), source_a);
    transport.sources.insert(bus_b.clone(), source_b);
    drop(mock_b);
    let events = transport.pump();
    assert!(matches!(events.as_slice(), [SourceEvent::Removed { bus }] if bus == &bus_b));
    assert!(transport.pump().is_empty());
    let request = || {
        Message::call(
            ":target.1",
            "/org/example/Source",
            "org.example.Methods",
            "Invoke",
        )
    };
    let first = transport.send(&bus_a, request()).unwrap();
    let second = transport.send(&bus_a, request()).unwrap();
    assert_ne!(first, second);
    transport.pump();
    let requests = mock_a.receive().unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|message| message.serial)
            .collect::<Vec<_>>(),
        vec![first, second]
    );
    assert!(transport.send(&bus_b, request()).is_err());
    assert!(transport.pump().is_empty());
}

#[test]
fn reconciliation_failure_retains_completed_events_and_never_reroutes_a_socket_replacement() {
    let directory = tempfile::tempdir().unwrap();
    let (bus, _listener) = peer_bus(directory.path(), "a", "a");
    let (source, mut mock_bus) = source(&bus);
    let mut transport = Transport::new(0);
    transport.sources.insert(bus.clone(), source);
    let mut registry = Registry::default();
    registry
        .register(LeaseId(1), bus.clone(), BTreeSet::new())
        .unwrap();
    let mut absent = bus.clone();
    absent.socket.path = directory.path().join("z-absent");
    registry
        .register(LeaseId(2), absent, BTreeSet::new())
        .unwrap();
    assert!(transport.reconcile(&registry).is_err());
    assert!(transport.has_buffered_messages());
    assert!(
        matches!(transport.pump().as_slice(), [SourceEvent::Batch { bus: changed, messages, owners, recipients }] if changed == &bus && messages.is_empty() && owners.is_empty() && recipients.is_empty())
    );
    assert!(!transport.has_buffered_messages());
    fs::remove_file(&bus.socket.path).unwrap();
    let _replacement = UnixListener::bind(&bus.socket.path).unwrap();
    assert!(transport
        .send(
            &bus,
            Message::call(":target.1", "/", "org.example.Methods", "Invoke")
        )
        .is_err());
    assert!(
        matches!(transport.pump().as_slice(), [SourceEvent::Removed { bus: removed }] if removed == &bus)
    );
    assert!(mock_bus.receive().is_err());
}

#[test]
fn source_setup_is_scheduled_without_connecting_and_stale_completions_cannot_replace_a_bus() {
    let directory = tempfile::tempdir().unwrap();
    let (bus, listener) = peer_bus(directory.path(), "bus", "a");
    listener.set_nonblocking(true).unwrap();
    let mut registry = Registry::default();
    registry
        .register(LeaseId(1), bus.clone(), services(&[SERVICE]))
        .unwrap();
    let mut transport = Transport::new(0);
    assert!(transport.reconcile(&registry).unwrap().is_empty());
    assert!(transport.has_pending_setups());
    assert!(!transport.ready(&bus));
    assert!(transport.poll_entries().is_empty());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let setup = transport.take_setups().pop().unwrap();
    assert_eq!(setup.bus(), &bus);
    let cancelled = setup.cancel_handle();
    registry.release_bus(&bus);
    assert!(
        matches!(transport.reconcile(&registry).unwrap().as_slice(), [SourceEvent::Removed { bus: ended }] if ended == &bus)
    );
    assert!(cancelled.is_cancelled());
    let (source, mut wire) = source(&bus);
    let result = SourceSetupResult {
        bus: bus.clone(),
        id: setup.id,
        cancel: cancelled,
        result: Ok(source),
    };
    assert!(transport
        .complete_setup(result, &registry)
        .unwrap()
        .is_empty());
    assert!(wire.receive().is_err());
    assert!(!transport.ready(&bus));
    assert!(!transport.has_pending_setups());
}

#[test]
fn delayed_owner_and_pid_replies_do_not_block_other_sources_or_resurrect_lost_unique_owners() {
    let directory = tempfile::tempdir().unwrap();
    let (bus_a, _a) = peer_bus(directory.path(), "a", "a");
    let (bus_b, _b) = peer_bus(directory.path(), "b", "a");
    let (source_a, mut wire_a) = source(&bus_a);
    let (source_b, mut wire_b) = source(&bus_b);
    let mut transport = Transport::new(0);
    transport.sources.insert(bus_a.clone(), source_a);
    transport.sources.insert(bus_b.clone(), source_b);
    let mut registry = Registry::default();
    registry
        .register(
            LeaseId(1),
            bus_a.clone(),
            services(&["org.example.Delayed"]),
        )
        .unwrap();
    registry
        .register(LeaseId(2), bus_b.clone(), services(&[SERVICE]))
        .unwrap();
    transport.reconcile(&registry).unwrap();
    transport.pump();
    let owner_query = wire_a.receive().unwrap().pop().unwrap();
    assert_eq!(owner_query.member.as_deref(), Some("GetNameOwner"));
    assert!(!transport.ready(&bus_a));
    let other = transport
        .send(
            &bus_b,
            Message::call(":target.1", "/", "org.example.Exact", "Probe"),
        )
        .unwrap();
    transport.pump();
    assert_eq!(wire_b.receive().unwrap()[0].serial, other);
    wire_a
        .send_from_peer(name_change(":new.1", "", ":new.1"))
        .unwrap();
    send_and_pump(
        &mut wire_a,
        &mut transport,
        daemon_reply(&owner_query, vec![Value::Str(":new.1".into())]),
    );
    let pid_query = wire_a.receive().unwrap().pop().unwrap();
    assert_eq!(
        pid_query.member.as_deref(),
        Some("GetConnectionUnixProcessID")
    );
    assert!(!transport.ready(&bus_a));
    wire_a
        .send_from_peer(daemon_reply(
            &pid_query,
            vec![Value::Uint32(std::process::id())],
        ))
        .unwrap();
    send_and_pump(
        &mut wire_a,
        &mut transport,
        name_change(":new.1", ":new.1", ""),
    );
    assert!(transport.ready(&bus_a));
    assert!(transport.recipient(&bus_a, "org.example.Delayed").is_none());
    assert!(transport.process(&bus_a, ":new.1").is_none());
    assert!(transport.owner(&bus_a, ":new.1").is_none());
    assert!(transport.pump().is_empty());
    assert!(
        wire_a.receive().unwrap().is_empty(),
        "loss does not start a recurring PID query"
    );
}

#[test]
fn cancelled_setup_shuts_the_published_raw_socket_before_authentication_can_wait() {
    let cancel = super::super::setup::SetupCancel::new().unwrap();
    let (raw, other) = UnixStream::pair().unwrap();
    cancel.publish_stream(&raw).unwrap();
    cancel.cancel();
    assert!(cancel.is_cancelled());
    assert!(cancel.check().is_err());
    let mut bytes = [0u8; 1];
    assert_eq!((&other).read(&mut bytes).unwrap(), 0);
    cancel.disarm();
}

#[test]
fn cancellation_before_and_during_publication_closes_the_exact_stream_without_a_race() {
    for interleaved in [false, true] {
        let cancel = super::super::setup::SetupCancel::new().unwrap();
        let (raw, other) = UnixStream::pair().unwrap();
        if !interleaved {
            cancel.cancel();
        }
        let result = cancel.publish_stream_before_lock(&raw, || {
            if interleaved {
                cancel.cancel();
            }
        });
        assert!(result.is_err());
        let mut bytes = [0u8; 1];
        assert_eq!((&other).read(&mut bytes).unwrap(), 0);
        cancel.disarm();
    }
}

#[test]
fn departed_name_churn_reclaims_epochs_and_process_attempts_after_each_reply() {
    let directory = tempfile::tempdir().unwrap();
    let (bus, _listener) = peer_bus(directory.path(), "bus", "a");
    let (mut source, mut wire) = source(&bus);
    let baseline = (
        source.names.len(),
        source.processes.len(),
        source.epochs.len(),
        source.process_attempts.len(),
    );
    for index in 0..64 {
        let owner = format!(":churn.{index}");
        let service = format!("org.example.Churn{index}");
        source
            .observe(&[
                name_change(&owner, "", &owner),
                name_change(&service, "", &owner),
            ])
            .unwrap();
        source.peer.connection.flush().unwrap();
        let query = wire.receive().unwrap().pop().unwrap();
        assert_eq!(query.member.as_deref(), Some("GetConnectionUnixProcessID"));
        source
            .observe(&[daemon_reply(
                &query,
                vec![Value::Uint32(std::process::id())],
            )])
            .unwrap();
        assert!(source.processes.contains_key(&owner));
        source
            .observe(&[
                name_change(&service, &owner, ""),
                name_change(&owner, &owner, ""),
            ])
            .unwrap();
        assert!(source.queries.is_empty());
        assert_eq!(
            (
                source.names.len(),
                source.processes.len(),
                source.epochs.len(),
                source.process_attempts.len()
            ),
            baseline
        );
    }
}

#[test]
fn departed_epochs_survive_exact_pending_queries_and_late_owner_replies_cannot_restore_membership()
{
    let directory = tempfile::tempdir().unwrap();
    let (bus, _listener) = peer_bus(directory.path(), "bus", "a");
    let (mut source, mut wire) = source(&bus);
    let owner = ":departed.1";
    source.observe(&[name_change(owner, "", owner)]).unwrap();
    source.query_owner(SERVICE).unwrap();
    source.peer.connection.flush().unwrap();
    let queries = wire.receive().unwrap();
    let pid = queries
        .iter()
        .find(|query| query.member.as_deref() == Some("GetConnectionUnixProcessID"))
        .unwrap();
    let lookup = queries
        .iter()
        .find(|query| query.member.as_deref() == Some("GetNameOwner"))
        .unwrap();
    source.observe(&[name_change(owner, owner, "")]).unwrap();
    assert!(
        !source.process_attempts.contains_key(owner),
        "owner loss removes attempted PID history immediately"
    );
    assert!(
        source.epochs.contains_key(owner),
        "the in-flight PID reply still needs its pre-loss fence"
    );
    source
        .observe(&[daemon_reply(pid, vec![Value::Uint32(std::process::id())])])
        .unwrap();
    assert!(!source.processes.contains_key(owner));
    assert!(
        !source.epochs.contains_key(owner),
        "the exact PID query retired, although a service query remains pending"
    );
    assert!(source.queries.contains_key(&lookup.serial));
    source
        .observe(&[daemon_reply(lookup, vec![Value::Str(owner.into())])])
        .unwrap();
    assert!(!source.names.contains(owner));
    assert!(!source.processes.contains_key(owner));
    assert!(!source.process_attempts.contains_key(owner));
    assert!(!source.epochs.contains_key(owner));
    assert!(source.queries.is_empty());

    // An observed replacement does not let an older service query overwrite
    // its current owner, even when the service disappears and returns.
    let other = ":other.1";
    source.names.insert(other.into());
    source.processes.insert(
        other.into(),
        ProcessBirth::read(std::process::id()).unwrap(),
    );
    source.query_owner(SERVICE).unwrap();
    source.peer.connection.flush().unwrap();
    let lookup = wire.receive().unwrap().pop().unwrap();
    source
        .observe(&[name_change(SERVICE, ":target.1", "")])
        .unwrap();
    assert!(source.epochs.contains_key(SERVICE));
    source
        .observe(&[name_change(SERVICE, "", ":target.1")])
        .unwrap();
    source
        .observe(&[daemon_reply(&lookup, vec![Value::Str(other.into())])])
        .unwrap();
    assert_eq!(
        source.owners.get(SERVICE).map(String::as_str),
        Some(":target.1")
    );
    source
        .observe(&[name_change(SERVICE, ":target.1", "")])
        .unwrap();
    assert!(!source.epochs.contains_key(SERVICE));
    assert!(source.queries.is_empty());
    source.peer.connection.flush().unwrap();
    assert!(
        wire.receive().unwrap().is_empty(),
        "retired replies create no recurring PID work"
    );
}

#[test]
fn service_readiness_waits_for_applied_interests_owner_and_process_then_shares_the_settled_union() {
    let directory = tempfile::tempdir().unwrap();
    let (bus, _listener) = peer_bus(directory.path(), "bus", "a");
    let requested = "org.example.DelayedService";
    let owner = ":known.1";
    let requested_services = services(&[requested]);
    let (mut source, mut wire) = source(&bus);
    // A name present in the initial snapshot still needs its owner and PID
    // resolved when a later domain first declares interest in that service.
    source.names.extend(services(&[requested, owner]));
    let mut transport = Transport::new(0);
    assert!(!transport.services_ready(&bus, &requested_services));
    transport.sources.insert(bus.clone(), source);
    assert!(transport.ready(&bus));
    assert!(!transport.services_ready(&bus, &requested_services));
    let mut registry = Registry::default();
    registry
        .register(LeaseId(1), bus.clone(), services(&[SERVICE, requested]))
        .unwrap();
    assert!(
        !transport.services_ready(&bus, &requested_services),
        "registered interests are not applied until reconciliation"
    );
    transport.reconcile(&registry).unwrap();
    assert!(!transport.services_ready(&bus, &requested_services));
    assert!(transport.services_ready(&bus, &services(&[SERVICE])));
    transport.pump();
    let lookup = wire.receive().unwrap().pop().unwrap();
    assert_eq!(lookup.member.as_deref(), Some("GetNameOwner"));
    assert_eq!(lookup.body, vec![Value::Str(requested.into())]);
    send_and_pump(
        &mut wire,
        &mut transport,
        daemon_reply(&lookup, vec![Value::Str(owner.into())]),
    );
    assert_eq!(transport.owner(&bus, requested), Some(owner));
    assert!(transport.recipient(&bus, requested).is_none());
    assert!(
        !transport.services_ready(&bus, &requested_services),
        "an owner reply starts the required process-discovery phase"
    );
    assert!(transport.services_ready(&bus, &services(&[SERVICE])));
    let pid = wire.receive().unwrap().pop().unwrap();
    assert_eq!(pid.member.as_deref(), Some("GetConnectionUnixProcessID"));
    assert_eq!(pid.body, vec![Value::Str(owner.into())]);
    send_and_pump(
        &mut wire,
        &mut transport,
        daemon_reply(&pid, vec![Value::Uint32(std::process::id())]),
    );
    assert!(transport.services_ready(&bus, &requested_services));
    assert_eq!(transport.recipient(&bus, requested).unwrap().owner, owner);
    assert_eq!(
        transport.process(&bus, owner),
        Some(ProcessBirth::read(std::process::id()).unwrap())
    );

    registry
        .register(LeaseId(2), bus.clone(), requested_services.clone())
        .unwrap();
    assert!(transport.services_ready(&bus, &requested_services));
    assert!(
        transport.reconcile(&registry).unwrap().is_empty(),
        "a second domain sharing the applied union needs no synthetic batch"
    );
    assert!(transport.services_ready(&bus, &requested_services));
    assert!(transport.pump().is_empty());
    assert!(wire.receive().unwrap().is_empty());
}

#[test]
fn service_readiness_ignores_stale_and_unrelated_queries_and_allows_settled_absence() {
    let directory = tempfile::tempdir().unwrap();
    let (bus, _listener) = peer_bus(directory.path(), "bus", "a");
    let replacement = ":replacement.1";
    let unrelated = "org.example.Unrelated";
    let absent = "org.example.Absent";
    let requested = services(&[SERVICE]);
    let (mut source, mut wire) = source(&bus);
    source.names.insert(replacement.into());
    source.processes.insert(
        replacement.into(),
        ProcessBirth::read(std::process::id()).unwrap(),
    );
    source.query_owner(SERVICE).unwrap();
    source.processes.remove(":target.1");
    source.query_process(":target.1").unwrap();
    source
        .set_services(services(&[SERVICE, unrelated, absent]))
        .unwrap();
    let mut transport = Transport::new(0);
    transport.sources.insert(bus.clone(), source);
    assert!(!transport.services_ready(&bus, &requested));
    send_and_pump(
        &mut wire,
        &mut transport,
        name_change(SERVICE, ":target.1", replacement),
    );
    let queries = wire.receive().unwrap();
    assert_eq!(queries.len(), 4);
    let absence_query = queries
        .iter()
        .find(|query| query.body == vec![Value::Str(absent.into())])
        .unwrap();
    assert_eq!(transport.owner(&bus, SERVICE), Some(replacement));
    assert!(
        transport.services_ready(&bus, &requested),
        "the service's old Owner query and previous owner's PID query cannot hold its replacement back"
    );
    assert!(!transport.ready(&bus));
    assert!(!transport.services_ready(&bus, &services(&[unrelated])));

    // A snapshot can precede its queued unique-name gain. Its earlier PID
    // request remains in flight after the new epoch's PID answer settles.
    let source = transport.sources.get_mut(&bus).unwrap();
    source.processes.remove(replacement);
    source.query_process(replacement).unwrap();
    transport.pump();
    let old_pid = wire.receive().unwrap().pop().unwrap();
    assert!(!transport.services_ready(&bus, &requested));
    send_and_pump(
        &mut wire,
        &mut transport,
        name_change(replacement, "", replacement),
    );
    let current_pid = wire.receive().unwrap().pop().unwrap();
    assert_ne!(current_pid.serial, old_pid.serial);
    assert!(!transport.services_ready(&bus, &requested));
    send_and_pump(
        &mut wire,
        &mut transport,
        daemon_reply(&current_pid, vec![Value::Uint32(std::process::id())]),
    );
    assert!(transport.services_ready(&bus, &requested));
    assert!(transport.sources[&bus]
        .queries
        .contains_key(&old_pid.serial));

    assert!(!transport.services_ready(&bus, &services(&[absent])));
    send_and_pump(
        &mut wire,
        &mut transport,
        daemon_error(
            absence_query,
            "org.freedesktop.DBus.Error.NameHasNoOwner",
            "fixture service is absent",
        ),
    );
    assert!(transport.services_ready(&bus, &services(&[SERVICE, absent])));
    assert!(transport.recipient(&bus, absent).is_none());
    assert!(!transport.services_ready(&bus, &services(&[unrelated])));
    assert!(!transport.ready(&bus));
}

#[test]
fn service_readiness_requires_the_exact_live_attached_bus_even_for_empty_interests() {
    let directory = tempfile::tempdir().unwrap();
    let (bus, _listener) = peer_bus(directory.path(), "bus", "a");
    let requested = services(&[SERVICE]);
    let mut transport = Transport::new(0);
    assert!(!transport.services_ready(&bus, &BTreeSet::new()));
    let (first_source, _wire) = source(&bus);
    transport.sources.insert(bus.clone(), first_source);
    assert!(transport.services_ready(&bus, &requested));
    assert!(transport.services_ready(&bus, &BTreeSet::new()));
    let mut wrong_guid = bus.clone();
    wrong_guid.guid = "b".repeat(32);
    assert!(!transport.services_ready(&wrong_guid, &requested));
    transport
        .sources
        .get_mut(&bus)
        .unwrap()
        .peer
        .connection
        .close();
    assert!(!transport.services_ready(&bus, &requested));

    let (second_source, _wire) = source(&bus);
    transport.sources.insert(bus.clone(), second_source);
    assert!(transport.services_ready(&bus, &requested));
    fs::remove_file(&bus.socket.path).unwrap();
    let _replacement = UnixListener::bind(&bus.socket.path).unwrap();
    assert!(!transport.services_ready(&bus, &requested));
    assert!(!transport.services_ready(&bus, &BTreeSet::new()));
    assert!(transport.sources.contains_key(&bus));
    assert!(
        transport.pending.is_empty(),
        "the readiness check is read-only"
    );
    transport.remove(&bus);
    assert!(!transport.services_ready(&bus, &requested));
}
