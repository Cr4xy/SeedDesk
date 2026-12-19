use super::*;
use crate::{model::Adapter, test_support as fixture};

#[derive(Default)]
struct FakeBus {
    sent: Vec<Message>,
    incoming: Vec<Message>,
    attempts: usize,
    send_error: Option<(usize, dbus::Error)>,
}
impl Wire for FakeBus {
    fn receive(&mut self) -> dbus::Result<Vec<Message>> {
        Ok(std::mem::take(&mut self.incoming))
    }
    fn send(&mut self, mut message: Message) -> dbus::Result<u32> {
        self.attempts += 1;
        if self
            .send_error
            .as_ref()
            .is_some_and(|(at, _)| *at == self.attempts)
        {
            return Err(self.send_error.take().unwrap().1);
        }
        let serial = u32::try_from(self.sent.len() + 1).unwrap();
        message.serial = serial;
        self.sent.push(message);
        Ok(serial)
    }
    fn flush(&mut self) -> dbus::Result<()> {
        Ok(())
    }
}
impl FakeBus {
    fn answer(&mut self, at: usize, error: Option<&str>) {
        let request = &self.sent[at];
        let mut reply = error.map_or_else(
            || Message::reply_to(request),
            |name| Message::error_to(request, name, "controlled refusal"),
        );
        reply.sender = Some(":1.4".into());
        self.incoming.push(reply);
    }
}
fn machine() -> Machine {
    let mut snapshot = fixture::app().snapshot;
    snapshot.owner = ":1.4".into();
    snapshot.adapters.push(Adapter {
        path: "/org/bluez/hci1".into(),
        powered: true,
        ..Adapter::default()
    });
    Machine::new(":1.4".into(), snapshot, true)
}
fn ticket(id: u64, ask: Ask) -> Ticket {
    Ticket {
        id,
        owner: ":1.4".into(),
        binding: None,
        ask,
    }
}
fn search(on: bool) -> Ask {
    Ask::Search {
        adapter: "/org/bluez/hci0".into(),
        label: "radio".into(),
        on,
    }
}
fn power(on: bool) -> Ask {
    Ask::Power {
        adapter: "/org/bluez/hci1".into(),
        label: "other radio".into(),
        on,
    }
}
fn trust(on: bool) -> Ask {
    Ask::Trust {
        device: fixture::MOUSE.into(),
        address: "77:88:99:AA:BB:CC".into(),
        label: "mouse".into(),
        on,
    }
}

#[test]
fn send_refusal_retires_sent_current_and_waiting_ids_once_without_replay() {
    for error in [
        dbus::Error::Protocol("the message bus output queue is full".into()),
        dbus::Error::Protocol("the message bus output queue is too large".into()),
        dbus::Error::Transport("controlled send failure".into()),
    ] {
        let now = Instant::now();
        let mut m = machine();
        let mut bus = FakeBus {
            send_error: Some((2, error)),
            ..FakeBus::default()
        };
        m.enqueue(ticket(1, search(true)));
        m.enqueue(ticket(2, power(false)));
        m.enqueue(ticket(3, trust(true)));
        let failure = dispatch(&mut bus, &mut m, now).unwrap_err();
        assert_eq!(bus.attempts, 2);
        assert_eq!(bus.sent.len(), 1);
        assert_eq!(m.active.get(&1).unwrap().ticket.id, 1);
        assert_eq!(m.waiting.values().next().unwrap().id, 3);
        // Production closes the connection before publishing finish's
        // terminal receipts. The removed but unsent admission must survive.
        m.finish(failure);
        let receipts = |machine: &Machine| {
            let mut ids = machine
                .updates
                .iter()
                .filter_map(|update| match update {
                    Update::OrdinarySettled { id, refusal, .. } => {
                        assert!(refusal.is_some());
                        Some(*id)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            ids.sort_unstable();
            ids
        };
        assert_eq!(receipts(&m), vec![1, 2, 3]);
        assert!(m.active.is_empty() && m.waiting.is_empty());
        // Even a late answer from the old transport cannot grant a lease or
        // repeat a receipt, and a recovered transport receives no old call.
        bus.answer(0, None);
        dispatch(&mut bus, &mut m, now).unwrap();
        let mut recovered = FakeBus::default();
        dispatch(&mut recovered, &mut m, now).unwrap();
        assert_eq!(bus.attempts, 2);
        assert!(recovered.sent.is_empty());
        assert!(m.owned.is_empty());
        assert_eq!(receipts(&m), vec![1, 2, 3]);
    }
}

#[test]
fn aggregate_discovery_never_grants_a_lease_and_failed_stop_keeps_actual_ownership() {
    let now = Instant::now();
    let mut m = machine();
    let mut bus = FakeBus::default();
    assert!(
        m.snapshot.adapters[0].discovering,
        "another connection is searching"
    );
    m.enqueue(ticket(1, search(false)));
    dispatch(&mut bus, &mut m, now).unwrap();
    assert!(
        bus.sent.is_empty(),
        "we cannot stop somebody else's session"
    );
    m.enqueue(ticket(2, search(true)));
    dispatch(&mut bus, &mut m, now).unwrap();
    assert_eq!(bus.sent[0].member.as_deref(), Some("StartDiscovery"));
    assert_eq!(bus.sent[0].destination.as_deref(), Some(":1.4"));
    bus.answer(0, Some("org.bluez.Error.InProgress"));
    dispatch(&mut bus, &mut m, now).unwrap();
    assert!(m.owned.is_empty(), "an error never grants a lease");
    assert!(m.updates.iter().any(|u| matches!(
        u,
        Update::OrdinarySettled {
            id: 2,
            refusal: Some(_),
            ..
        }
    )));
    m.enqueue(ticket(3, search(true)));
    dispatch(&mut bus, &mut m, now).unwrap();
    bus.answer(1, None);
    dispatch(&mut bus, &mut m, now).unwrap();
    assert!(m.owned.contains("/org/bluez/hci0"));
    m.enqueue(ticket(4, search(false)));
    dispatch(&mut bus, &mut m, now).unwrap();
    bus.answer(2, Some("org.bluez.Error.Failed"));
    dispatch(&mut bus, &mut m, now).unwrap();
    assert!(m.owned.contains("/org/bluez/hci0"));
    assert!(m.updates.iter().any(|u| matches!(
        u,
        Update::OrdinarySettled {
            id: 4,
            refusal: Some(_),
            ..
        }
    )));
    m.enqueue(ticket(5, search(false)));
    dispatch(&mut bus, &mut m, now).unwrap();
    bus.answer(3, None);
    dispatch(&mut bus, &mut m, now).unwrap();
    assert!(m.owned.is_empty());
    assert!(
        m.snapshot.adapters[0].discovering,
        "other connection's session continues"
    );
    assert!(
        machine().owned.is_empty(),
        "another window inherits no lease"
    );
}

#[test]
fn delayed_ordinary_reply_leaves_other_controls_and_new_status_observations_independent() {
    let now = Instant::now();
    let mut m = machine();
    let mut bus = FakeBus::default();
    m.enqueue(ticket(1, search(true)));
    dispatch(&mut bus, &mut m, now).unwrap();
    m.enqueue(ticket(2, power(false)));
    m.enqueue(ticket(3, trust(true)));
    dispatch(&mut bus, &mut m, now).unwrap();
    assert_eq!(bus.sent.len(), 3);
    let trust_at = bus
        .sent
        .iter()
        .position(|message| message.path.as_deref() == Some(fixture::MOUSE))
        .unwrap();
    bus.answer(trust_at, None);
    let mut observed = m.snapshot.clone();
    observed.devices[0].name = "newest status".into();
    m.observe(observed).unwrap();
    dispatch(&mut bus, &mut m, now).unwrap();
    assert_eq!(m.snapshot.devices[0].name, "newest status");
    assert!(m.active.contains_key(&1));
    assert!(m.updates.iter().any(|u| matches!(
        u,
        Update::OrdinarySettled {
            id: 3,
            refusal: None,
            ..
        }
    )));
    for id in 4..200 {
        m.enqueue(ticket(id, search(id % 2 == 0)));
    }
    assert_eq!(m.waiting.len(), 1);
    assert!(m.active.len() <= ACTIVE);
    bus.answer(0, None);
    dispatch(&mut bus, &mut m, now).unwrap();
    assert_eq!(
        m.active
            .values()
            .find(|f| matches!(f.ticket.ask, Ask::Search { .. }))
            .unwrap()
            .ticket
            .id,
        199
    );
    assert!(m
        .updates
        .iter()
        .any(|u| matches!(u, Update::Superseded(198))));
}

#[test]
fn hiding_a_pending_start_stops_its_late_lease_on_the_same_connection() {
    let now = Instant::now();
    let mut m = machine();
    let mut bus = FakeBus::default();
    m.enqueue(ticket(1, search(true)));
    dispatch(&mut bus, &mut m, now).unwrap();
    m.watch(false);
    bus.answer(0, None);
    dispatch(&mut bus, &mut m, now).unwrap();
    assert_eq!(bus.sent[1].member.as_deref(), Some("StopDiscovery"));
    assert_eq!(bus.sent[0].destination, bus.sent[1].destination);
    assert!(m.owned.contains("/org/bluez/hci0"));
    // Cleanup failure makes the dispatcher close the connection instead of
    // announcing an unproven stop. Closing releases all of its leases.
    bus.answer(1, Some("org.bluez.Error.Failed"));
    let failure = dispatch(&mut bus, &mut m, now).unwrap_err();
    m.finish(failure);
    assert!(m.owned.is_empty());
}

#[test]
fn manual_deadlines_owner_replacement_and_foreign_replies_do_not_replay_or_retarget() {
    let now = Instant::now();
    let mut m = machine();
    let mut bus = FakeBus::default();
    m.enqueue(ticket(1, search(true)));
    dispatch(&mut bus, &mut m, now).unwrap();
    bus.answer(0, None);
    bus.incoming[0].sender = Some(":1.5".into());
    dispatch(&mut bus, &mut m, now).unwrap();
    assert!(m.owned.is_empty());
    assert!(m.active.contains_key(&1));
    let failure = dispatch(&mut bus, &mut m, now + CALL_BUDGET).unwrap_err();
    m.finish(failure);
    assert!(m.active.is_empty() && m.waiting.is_empty());
    assert!(m.updates.iter().any(|u| matches!(
        u,
        Update::OrdinarySettled {
            id: 1,
            refusal: Some(_),
            ..
        }
    )));
    m.enqueue(Ticket {
        owner: ":1.old".into(),
        ..ticket(2, power(false))
    });
    dispatch(&mut bus, &mut m, now).unwrap();
    assert_eq!(bus.sent.len(), 1, "a stale owner receives no wire call");
    let mut replaced = m.snapshot.clone();
    replaced.owner = ":1.5".into();
    assert!(m.observe(replaced).is_err());
}

#[test]
fn a_known_bus_binding_cannot_be_reused_on_another_bus_with_the_same_owner_name() {
    let now = Instant::now();
    let mut m = machine();
    m.bus_id = Some("a".repeat(32));
    let mut bus = FakeBus::default();
    let mut request = ticket(1, power(false));
    request.binding = crate::model::ServiceBinding::new("b".repeat(32), ":1.4".into());
    m.enqueue(request);
    dispatch(&mut bus, &mut m, now).unwrap();
    assert!(bus.sent.is_empty());
}

#[test]
fn only_owning_connection_events_revoke_a_lease_and_object_aba_cannot_grant_a_late_one() {
    let now = Instant::now();
    let mut m = machine();
    let mut bus = FakeBus::default();
    m.enqueue(ticket(1, search(true)));
    dispatch(&mut bus, &mut m, now).unwrap();
    bus.answer(0, None);
    dispatch(&mut bus, &mut m, now).unwrap();
    let mut older = m.snapshot.clone();
    older.adapters[0].powered = false;
    older.adapters[0].discovering = false;
    m.observe(older).unwrap();
    assert!(
        m.owned.contains("/org/bluez/hci0"),
        "a read on the other connection can predate Start"
    );
    let mut changed = Message::call(
        "",
        "/org/bluez/hci0",
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
        vec![
            Value::Str(super::super::ADAPTER_INTERFACE.into()),
            Value::options(vec![("Discovering".into(), Value::Bool(false))]),
        ],
    );
    changed.kind = dbus::MESSAGE_TYPE_SIGNAL;
    changed.sender = Some(":1.4".into());
    m.receive(changed.clone(), now).unwrap();
    assert!(m.owned.is_empty());
    m.enqueue(ticket(2, search(true)));
    dispatch(&mut bus, &mut m, now).unwrap();
    assert_eq!(bus.sent.len(), 2);
    assert!(
        m.receive(changed, now).is_err(),
        "a vanished session cannot acquire a late lease"
    );
}

#[test]
fn hiding_releases_every_adapter_lease_even_after_selection_moved() {
    let now = Instant::now();
    let mut m = machine();
    let mut bus = FakeBus::default();
    m.owned
        .extend(["/org/bluez/hci0".into(), "/org/bluez/hci1".into()]);
    m.watch(false);
    dispatch(&mut bus, &mut m, now).unwrap();
    assert_eq!(bus.sent.len(), 2);
    assert!(bus
        .sent
        .iter()
        .all(|call| call.member.as_deref() == Some("StopDiscovery")));
    bus.answer(0, None);
    bus.answer(1, None);
    dispatch(&mut bus, &mut m, now).unwrap();
    assert!(m.owned.is_empty());
}

#[test]
fn each_owned_search_keeps_the_existing_two_minute_limit_without_selected_page_state() {
    let now = Instant::now();
    let mut m = machine();
    let mut bus = FakeBus::default();
    m.enqueue(ticket(1, search(true)));
    dispatch(&mut bus, &mut m, now).unwrap();
    bus.answer(0, None);
    dispatch(&mut bus, &mut m, now).unwrap();
    dispatch(&mut bus, &mut m, now + crate::SEARCH_LIMIT).unwrap();
    assert_eq!(bus.sent[1].member.as_deref(), Some("StopDiscovery"));
    bus.answer(1, Some("org.bluez.Error.Failed"));
    let failure = dispatch(&mut bus, &mut m, now + crate::SEARCH_LIMIT).unwrap_err();
    m.finish(failure);
    assert!(
        m.owned.is_empty(),
        "failed automatic cleanup closes the connection"
    );
}
