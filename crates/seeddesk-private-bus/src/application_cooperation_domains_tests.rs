use super::*;
use crate::application_cooperation::{
    discovery::{ProcessBirth, Recipient},
    test_support::{daemon_reply, pair, peer_bus},
};
use std::{fs, os::unix::net::UnixListener};

#[test]
fn internal_lease_ids_are_checked_disjoint_and_registration_stays_pending_until_installation() {
    let directory = tempfile::tempdir().unwrap();
    let (bus, _listener) = peer_bus(directory.path(), "bus", "a");
    let mut domains = Domains::default();
    let mut registry = Registry::default();
    let mut transport = Transport::new(0);
    domains
        .register(
            LeaseId(7),
            bus.clone(),
            CooperationRegistry::default(),
            String::new(),
            &mut registry,
        )
        .unwrap();
    assert_eq!(
        Domains::ids(LeaseId(7)).unwrap(),
        (LeaseId(14), LeaseId(15))
    );
    assert!(!domains.ready(LeaseId(7), &transport).unwrap());
    assert!(domains
        .register(
            LeaseId(u64::MAX),
            bus.clone(),
            CooperationRegistry::default(),
            String::new(),
            &mut registry
        )
        .is_err());
    assert_eq!(domains.controllers.len(), 1);
    domains
        .register(
            LeaseId(7),
            bus,
            CooperationRegistry::default(),
            String::new(),
            &mut registry,
        )
        .unwrap();
    assert_eq!(domains.controllers.len(), 1);
    domains
        .deregister(LeaseId(7), &mut registry, &mut transport)
        .unwrap();
    assert!(transport.reconcile(&registry).unwrap().is_empty());
    assert!(!transport.has_pending_setups());
}

#[test]
fn a_failed_second_registry_reservation_unwinds_the_first_without_touching_another_controller() {
    let directory = tempfile::tempdir().unwrap();
    let (first, _a) = peer_bus(directory.path(), "a", "a");
    let (other, _b) = peer_bus(directory.path(), "b", "a");
    let mut registry = Registry::default();
    registry
        .register(LeaseId(15), other.clone(), BTreeSet::new())
        .unwrap();
    let mut domains = Domains::default();
    assert!(domains
        .register(
            LeaseId(7),
            first,
            CooperationRegistry::default(),
            String::new(),
            &mut registry
        )
        .is_err());
    assert!(domains.controllers.is_empty());
    let mut transport = Transport::new(0);
    transport.reconcile(&registry).unwrap();
    let setups = transport.take_setups();
    assert_eq!(setups.len(), 1, "only the prior registry lease remains");
    assert_eq!(setups[0].bus(), &other);
}

#[test]
fn a_failed_media_setup_returns_only_matching_controller_leases_and_keeps_a_healthy_controller_ready(
) {
    let directory = tempfile::tempdir().unwrap();
    let mut listeners = Vec::new();
    let mut buses = Vec::new();
    for name in ["a_failed", "b_pending", "c_healthy"] {
        let (identity, listener) = peer_bus(directory.path(), name, "a");
        listeners.push(listener);
        buses.push(identity);
    }
    let failed = buses[0].clone();
    let pending = buses[1].clone();
    let healthy = buses[2].clone();
    let mut domains = Domains::default();
    let mut registry = Registry::default();
    for (lease, bus) in [
        (LeaseId(1), &failed),
        (LeaseId(2), &pending),
        (LeaseId(3), &healthy),
        (LeaseId(4), &failed),
    ] {
        domains
            .register(
                lease,
                bus.clone(),
                CooperationRegistry::default(),
                String::new(),
                &mut registry,
            )
            .unwrap();
    }
    let service = "org.mpris.MediaPlayer2.example";
    let birth = ProcessBirth::read(std::process::id()).unwrap();
    let mut transport = Transport::new(0);
    let mut wires = Vec::new();
    let mut events = Vec::new();
    for (index, bus) in buses.iter().enumerate() {
        let (mut connection, wire) = pair();
        connection.unique_name = format!(":host.{index}");
        let (names, recipients) = if bus == &healthy {
            (
                vec![service.to_owned()],
                BTreeMap::from([(
                    service.to_owned(),
                    Recipient {
                        bus: bus.clone(),
                        service: service.to_owned(),
                        owner: ":player.1".into(),
                        process: birth,
                    },
                )]),
            )
        } else {
            (Vec::new(), BTreeMap::new())
        };
        events.push(SourceEvent::Added {
            bus: bus.clone(),
            unique_name: connection.unique_name.clone(),
            names: names.into(),
            recipients: Arc::new(recipients.clone()),
        });
        transport.insert_test_source(bus.clone(), connection, recipients);
        wires.push(wire);
    }
    for event in events {
        domains
            .source_event(&event, &mut registry, &mut transport)
            .unwrap();
    }
    assert!(
        !domains.ready(LeaseId(3), &transport).unwrap(),
        "signal observation is not acknowledged yet"
    );
    transport.pump();
    for (bus, wire) in buses.iter().zip(&mut wires) {
        let requests = wire.receive().unwrap();
        assert_eq!(requests.len(), 2);
        let messages = requests
            .into_iter()
            .map(|request| {
                assert_eq!(request.member.as_deref(), Some("AddMatch"));
                // SourceEvent is the driver's authenticated receive boundary;
                // ordinary client encoding deliberately strips sender headers.
                let mut reply = daemon_reply(&request, Vec::new());
                reply.destination = transport.unique_name(bus).map(str::to_owned);
                reply
            })
            .collect::<Vec<_>>();
        let recipients = transport
            .recipient(bus, service)
            .cloned()
            .map(|recipient| BTreeMap::from([(service.to_owned(), recipient)]))
            .unwrap_or_default();
        domains
            .source_event(
                &SourceEvent::Batch {
                    bus: bus.clone(),
                    messages: messages.into(),
                    owners: Arc::from([]),
                    recipients: Arc::new(recipients),
                },
                &mut registry,
                &mut transport,
            )
            .unwrap();
    }
    assert!(domains.ready(LeaseId(3), &transport).unwrap());
    assert!(!domains.ready(LeaseId(2), &transport).unwrap());
    let setup = domains
        .media
        .take_setups_up_to(usize::MAX)
        .into_iter()
        .find(|setup| setup.controller() == &failed)
        .unwrap();
    fs::remove_file(&failed.socket.path).unwrap();
    let _replacement = UnixListener::bind(&failed.socket.path).unwrap();
    // open refuses this exact ended socket before attempting authentication;
    // no daemon, scheduler or wall-clock deadline participates in the test.
    let result = Box::new(SetupResult::Media(setup.open()));
    let affected = domains.complete_setup(result, &mut registry, &mut transport);
    assert_eq!(affected, vec![LeaseId(1), LeaseId(4)]);
    assert!(domains.ready(LeaseId(1), &transport).is_err());
    assert!(domains.ready(LeaseId(4), &transport).is_err());
    assert!(!domains.ready(LeaseId(2), &transport).unwrap());
    assert!(domains.ready(LeaseId(3), &transport).unwrap());
    for lease in affected {
        domains
            .deregister(lease, &mut registry, &mut transport)
            .unwrap();
    }
    assert!(domains.ready(LeaseId(3), &transport).unwrap());
    assert_eq!(domains.controllers.len(), 2);
    drop(wires);
    drop(listeners);
}
