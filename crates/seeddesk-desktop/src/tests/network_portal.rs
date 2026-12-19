// Exercise the real NM derivation -> generation dispatch/clock -> opaque
// event decoder -> PortalService dispatch/poll path, without a host provider.
fn network_portal_options(entries: Vec<(&str, crate::dbus::Value)>) -> crate::dbus::Value {
    use crate::dbus::Value;
    Value::Array {
        element: "{sv}".to_owned(),
        items: entries
            .into_iter()
            .map(|(name, value)| {
                Value::DictEntry(
                    Box::new(Value::Str(name.to_owned())),
                    Box::new(Value::Variant(Box::new(value))),
                )
            })
            .collect(),
    }
}

fn network_portal_status(
    state: Option<u32>,
    connectivity: Option<u32>,
    metered: Option<u32>,
    checks: bool,
) -> crate::system_status::NetworkStatus {
    use crate::dbus::Value;
    let mut properties = vec![
        ("NetworkingEnabled", Value::Bool(true)),
        ("ConnectivityCheckAvailable", Value::Bool(checks)),
        ("ConnectivityCheckEnabled", Value::Bool(checks)),
    ];
    if let Some(state) = state {
        properties.push(("State", Value::Uint32(state)));
    }
    if let Some(connectivity) = connectivity {
        properties.push(("Connectivity", Value::Uint32(connectivity)));
    }
    if let Some(metered) = metered {
        properties.push(("Metered", Value::Uint32(metered)));
    }
    crate::system_status::network_status(&crate::system_status::Objects::of(&[(
        "/org/freedesktop/NetworkManager",
        &[(
            "org.freedesktop.NetworkManager",
            network_portal_options(properties),
        )],
    )]))
}

fn network_portal_stand_in(network: crate::system_status::NetworkStatus) {
    crate::system_status::stand_in(crate::system_status::SystemStatus {
        network,
        ..Default::default()
    });
}

fn network_portal_subscribe(state: &mut DesktopState, request: u64) -> DesktopAction {
    handle_desktop_service_request(
        state,
        request,
        DesktopServiceRequestSource::Application,
        "network-reader".to_owned(),
        DesktopApplicationInstance::Launch { serial: 7 },
        asking_program("/usr/bin/network-reader", 4242),
        br#"{"service":"network_monitor","version":1}"#.to_vec(),
        false,
    )
}

fn network_portal_call(member: &str, serial: u32) -> crate::dbus::Message {
    let mut call = crate::dbus::Message::call(
        "org.freedesktop.portal.Desktop",
        crate::portal_dbus::PORTAL_PATH,
        crate::portal_dbus::network::INTERFACE,
        member,
    );
    call.serial = serial;
    call.sender = Some(":1.7".to_owned());
    call
}

fn network_portal_events(action: &DesktopAction) -> Vec<(u64, Vec<u8>)> {
    match action {
        DesktopAction::EstablishDesktopServiceSubscription { request, body } => {
            vec![(*request, body.clone())]
        }
        DesktopAction::Batch { actions } => {
            actions.iter().flat_map(network_portal_events).collect()
        }
        _ => Vec::new(),
    }
}

fn network_portal_feed(
    service: &crate::portal_dbus::PortalService,
    action: &DesktopAction,
) -> usize {
    let events = network_portal_events(action);
    for (_, body) in &events {
        service.receive_network_for_test(body).unwrap();
    }
    events.len()
}

fn network_portal_reply(
    service: &mut crate::portal_dbus::PortalService,
    member: &str,
) -> crate::dbus::Message {
    use seeddesk_core::socket_end::EndOnDrop;
    use std::os::unix::net::UnixStream;

    let mut answers = service.handle(&network_portal_call(member, 99)).unwrap();
    assert_eq!(answers.len(), 1);
    let mut expected = answers.remove(0);
    assert_eq!(expected.reply_serial, Some(99));
    let (sender, recipient) = UnixStream::pair().unwrap();
    let mut sender = EndOnDrop::new(crate::dbus::Connection::from_peer(sender).unwrap());
    let mut recipient = EndOnDrop::new(crate::dbus::Connection::from_peer(recipient).unwrap());
    expected.serial = sender.send_from_peer(expected.clone()).unwrap();
    // Exercise the public incremental codec, including explicit bus Sender,
    // without assuming that a complete frame fits in one socket write/read.
    loop {
        sender.flush().unwrap();
        let mut received = recipient.receive().unwrap();
        if !received.is_empty() {
            assert_eq!(received.len(), 1);
            assert!(!sender.wants_write());
            let reply = received.remove(0);
            assert_eq!(reply, expected);
            assert!(recipient.receive().unwrap().is_empty());
            assert!(!recipient.has_buffered_message());
            return reply;
        }
        assert!(!sender.is_closed() && !recipient.is_closed());
        if !sender.wants_write() {
            recipient.wait(None);
        }
    }
}

#[test]
fn network_monitor_v2_advertises_only_implemented_methods_and_queues_initial_reads() {
    use crate::dbus::{
        Message, MessageKind, Value, INTROSPECTABLE_INTERFACE, PROPERTIES_INTERFACE,
    };
    let mut service =
        crate::portal_dbus::PortalService::new(crate::portal_dbus::test_service::endpoint());
    let properties = Message::call(
        "org.freedesktop.portal.Desktop",
        crate::portal_dbus::PORTAL_PATH,
        PROPERTIES_INTERFACE,
        "GetAll",
    )
    .with_body(vec![Value::Str(
        crate::portal_dbus::network::INTERFACE.to_owned(),
    )]);
    let properties = service.handle(&properties).unwrap().remove(0);
    assert_eq!(
        properties.body[0].entry("version").and_then(Value::as_i64),
        Some(2)
    );
    let xml = service
        .handle(&Message::call(
            "org.freedesktop.portal.Desktop",
            crate::portal_dbus::PORTAL_PATH,
            INTROSPECTABLE_INTERFACE,
            "Introspect",
        ))
        .unwrap()
        .remove(0);
    let xml = xml.body[0].as_str().unwrap();
    assert!(xml.contains(crate::portal_dbus::network::INTERFACE));
    for method in ["GetAvailable", "GetMetered", "GetConnectivity", "changed"] {
        assert!(xml.contains(method));
    }
    for method in ["GetStatus", "CanReach"] {
        assert!(!crate::portal_dbus::network::INTROSPECTION.contains(method));
        let answer = service
            .handle(&network_portal_call(method, 1))
            .unwrap()
            .remove(0);
        assert_eq!(
            answer.error_name.as_deref(),
            Some("org.freedesktop.DBus.Error.UnknownMethod")
        );
    }
    for (serial, member) in ["GetAvailable", "GetMetered", "GetConnectivity"]
        .into_iter()
        .enumerate()
    {
        assert!(service
            .handle(&network_portal_call(member, serial as u32 + 1))
            .unwrap()
            .is_empty());
    }
    assert!(
        service.poll().is_empty(),
        "unanswered provider is never manufactured as offline"
    );
    let mut state = desk_state();
    network_portal_stand_in(network_portal_status(Some(70), Some(4), Some(2), true));
    let first = network_portal_subscribe(&mut state, 701);
    assert_eq!(network_portal_feed(&service, &first), 1);
    let answers = service.poll();
    assert_eq!(
        answers
            .iter()
            .filter(|reply| reply.kind == MessageKind::MethodReturn)
            .count(),
        3
    );
    assert_eq!(answers[0].body, vec![Value::Bool(true)]);
    assert_eq!(answers[1].body, vec![Value::Bool(false)]);
    assert_eq!(answers[2].body, vec![Value::Uint32(4)]);
    assert_eq!(answers[3].member.as_deref(), Some("changed"));
    assert!(answers[3].body.is_empty());
    assert!(service.poll().is_empty());
}

#[test]
fn network_monitor_nm_transitions_relay_once_and_map_portal_connectivity() {
    seeddesk_test_seal::seal_test!();
    let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
        "network portal transition reply roundtrip",
        std::time::Duration::from_secs(30),
    );
    use crate::dbus::Value;
    let mut state = desk_state();
    let mut service =
        crate::portal_dbus::PortalService::new(crate::portal_dbus::test_service::endpoint());
    network_portal_stand_in(network_portal_status(Some(20), Some(1), Some(0), true));
    network_portal_feed(&service, &network_portal_subscribe(&mut state, 701));
    service.poll();
    assert_eq!(
        network_portal_reply(&mut service, "GetAvailable").body,
        vec![Value::Bool(false)]
    );
    assert_eq!(
        network_portal_reply(&mut service, "GetConnectivity").body,
        vec![Value::Uint32(1)]
    );
    for (nm_state, nm_connectivity, nm_metered, expected_connectivity, expected_metered) in [
        (60, 2, 1, 3, true), // Captive and limited differ from NM numbering.
        (60, 3, 3, 2, true),
        (70, 4, 2, 4, false),
        (70, 4, 4, 4, false), // Estimated-unmetered has the same public facts.
        (50, 1, 1, 1, true),  // A local link has no default route.
    ] {
        network_portal_stand_in(network_portal_status(
            Some(nm_state),
            Some(nm_connectivity),
            Some(nm_metered),
            true,
        ));
        let response = answered_event(
            state,
            DesktopEvent::Clock {
                time: evening_time(),
            },
        );
        let (next, action) = expect_updated(response);
        state = next;
        let count = network_portal_feed(&service, &action);
        let unchanged_public = nm_metered == 4;
        assert_eq!(count, usize::from(!unchanged_public));
        assert_eq!(service.poll().len(), usize::from(!unchanged_public));
        assert_eq!(
            network_portal_reply(&mut service, "GetAvailable").body,
            vec![Value::Bool(nm_state >= 60)]
        );
        assert_eq!(
            network_portal_reply(&mut service, "GetConnectivity").body,
            vec![Value::Uint32(expected_connectivity)]
        );
        assert_eq!(
            network_portal_reply(&mut service, "GetMetered").body,
            vec![Value::Bool(expected_metered)]
        );
        assert!(network_portal_events(&poll_network_monitor(&mut state)).is_empty());
    }
    let _ = portal_service_request_closed(&mut state, 701);
    network_portal_stand_in(network_portal_status(Some(70), Some(4), Some(2), true));
    assert!(
        network_portal_events(&poll_network_monitor(&mut state)).is_empty(),
        "closed consumers receive nothing"
    );
}

#[test]
fn network_monitor_owner_loss_and_unavailable_checks_preserve_unknown_facts() {
    seeddesk_test_seal::seal_test!();
    let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
        "network portal unavailable reply roundtrip",
        std::time::Duration::from_secs(30),
    );
    use crate::dbus::{Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};
    let mut state = desk_state();
    let mut service =
        crate::portal_dbus::PortalService::new(crate::portal_dbus::test_service::endpoint());
    let mut status = network_portal_status(Some(70), Some(4), Some(1), true);
    network_portal_stand_in(status.clone());
    network_portal_feed(&service, &network_portal_subscribe(&mut state, 701));
    service.poll();
    let mut gone = Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
        Value::Str("org.freedesktop.NetworkManager".to_owned()),
        Value::Str(":1.3".to_owned()),
        Value::Str(String::new()),
    ]);
    gone.sender = Some(BUS_SERVICE.to_owned());
    assert!(crate::system_status::network_changed(&gone));
    assert!(crate::system_status::invalidate_network_owner(
        &gone,
        &mut status
    ));
    assert!(status.checked && !status.service);
    network_portal_stand_in(status);
    network_portal_feed(&service, &poll_network_monitor(&mut state));
    assert_eq!(service.poll().len(), 1);
    for member in ["GetAvailable", "GetMetered", "GetConnectivity"] {
        let reply = network_portal_reply(&mut service, member);
        assert_eq!(reply.kind, MessageKind::Error);
        assert_eq!(
            reply.error_name.as_deref(),
            Some("org.freedesktop.portal.Error.Failed")
        );
    }
    network_portal_stand_in(network_portal_status(Some(60), Some(4), Some(0), false));
    network_portal_feed(&service, &poll_network_monitor(&mut state));
    assert_eq!(service.poll().len(), 1);
    assert_eq!(
        network_portal_reply(&mut service, "GetAvailable").body,
        vec![Value::Bool(true)]
    );
    assert_eq!(
        network_portal_reply(&mut service, "GetConnectivity").kind,
        MessageKind::Error
    );
    assert_eq!(
        network_portal_reply(&mut service, "GetMetered").kind,
        MessageKind::Error
    );
    for nm_state in [None, Some(0), Some(999)] {
        let status = network_portal_status(nm_state, Some(999), Some(999), true);
        assert_eq!(status.available, None);
        assert_eq!(status.connectivity, None);
        assert_eq!(status.metered, None);
    }
    gone.body[0] = Value::Str("org.bluez".to_owned());
    assert!(!crate::system_status::network_changed(&gone));
}

#[test]
fn network_monitor_validates_signals_and_subscription_lifecycle_and_public_arguments() {
    use crate::dbus::{Message, Value, PROPERTIES_INTERFACE};
    let mut signal = Message::signal(
        "/org/freedesktop/NetworkManager",
        PROPERTIES_INTERFACE,
        "PropertiesChanged",
    )
    .with_body(vec![
        Value::Str("org.freedesktop.NetworkManager".to_owned()),
        network_portal_options(vec![("Metered", Value::Uint32(1))]),
        Value::strings(std::iter::empty::<String>()),
    ]);
    signal.sender = Some(":1.3".to_owned());
    assert!(crate::system_status::network_changed(&signal));
    signal.body[1] = network_portal_options(vec![("Metered", Value::Str("invalid".to_owned()))]);
    assert!(!crate::system_status::network_changed(&signal));
    signal.body[1] = network_portal_options(Vec::new());
    signal.body[2] = Value::strings(["Connectivity".to_owned()]);
    assert!(crate::system_status::network_changed(&signal));
    signal.body[2] = Value::strings(["Version".to_owned()]);
    assert!(!crate::system_status::network_changed(&signal));
    signal.body[1] = Value::Bool(true);
    assert!(!crate::system_status::network_changed(&signal));

    let mut subscriptions = seeddesk_portal_policy::network::Subscriptions::default();
    let status = network_portal_status(Some(70), Some(4), Some(1), true);
    let status: crate::portal_dbus::network::Snapshot = (&status).into();
    let envelope = br#"{"service":"network_monitor","version":1}"#;
    for request in 1..=64 {
        assert!(matches!(
            subscriptions.subscribe(request, envelope, false, &status),
            DesktopAction::EstablishDesktopServiceSubscription { .. }
        ));
    }
    assert!(matches!(
        subscriptions.subscribe(0, envelope, false, &status),
        DesktopAction::AnswerDesktopServiceRequest { .. }
    ));
    subscriptions.closed(1);
    assert_eq!(subscriptions.restored(1, &status), DesktopAction::None);
    assert!(matches!(
        subscriptions.restored(2, &status),
        DesktopAction::EstablishDesktopServiceSubscription { request: 2, .. }
    ));
    assert!(matches!(
        subscriptions.subscribe(99, envelope, false, &status),
        DesktopAction::EstablishDesktopServiceSubscription { .. }
    ));
    assert!(subscriptions.valid());
    let migrated: seeddesk_portal_policy::network::Subscriptions =
        serde_json::from_slice(&serde_json::to_vec(&subscriptions).unwrap()).unwrap();
    assert_eq!(subscriptions, migrated);
    for body in [
        br#"{"service":"network_monitor","version":2}"#.as_slice(),
        br#"{"service":"network_monitor","version":1,"extra":1}"#,
    ] {
        assert!(matches!(
            subscriptions.subscribe(3, body, false, &status),
            DesktopAction::AnswerDesktopServiceRequest { .. }
        ));
    }
    assert!(matches!(
        subscriptions.subscribe(3, envelope, true, &status),
        DesktopAction::AnswerDesktopServiceRequest { .. }
    ));

    let mut service =
        crate::portal_dbus::PortalService::new(crate::portal_dbus::test_service::endpoint());
    let mut call = network_portal_call("GetAvailable", 1);
    call.body.push(Value::Bool(true));
    assert_eq!(
        service.handle(&call).unwrap()[0].error_name.as_deref(),
        Some("org.freedesktop.DBus.Error.InvalidArgs")
    );
    call.body.clear();
    assert!(service.handle(&call).unwrap().is_empty());
    service.sender_disconnected(":1.7");
    let DesktopAction::EstablishDesktopServiceSubscription { body, .. } =
        subscriptions.subscribe(1, envelope, false, &status)
    else {
        panic!("subscribe");
    };
    service.receive_network_for_test(&body).unwrap();
    let messages = service.poll();
    assert!(
        messages
            .iter()
            .all(|message| message.reply_serial.is_none()),
        "dead callers cannot receive deferred replies"
    );
    assert!(service
        .receive_network_for_test(
            br#"{"version":1,"snapshot":{"available":null,"metered":null,"connectivity":999}}"#
        )
        .is_err());
}

#[test]
fn network_monitor_restoration_reacknowledges_only_retained_ids_with_fresh_facts() {
    let mut state = desk_state();
    network_portal_stand_in(network_portal_status(Some(70), Some(4), Some(1), true));
    assert_eq!(
        network_portal_events(&network_portal_subscribe(&mut state, 701)).len(),
        1
    );
    network_portal_stand_in(Default::default());
    let response = answered_event(
        state,
        DesktopEvent::DesktopServiceSubscriptionRestored { request: 701 },
    );
    let (state, action) = expect_updated(response);
    let events = network_portal_events(&action);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, 701);
    let fresh: serde_json::Value = serde_json::from_slice(&events[0].1).unwrap();
    assert_eq!(
        fresh["snapshot"],
        serde_json::json!({"available": null, "metered": null, "connectivity": null})
    );
    let response = answered_event(
        state,
        DesktopEvent::DesktopServiceSubscriptionRestored { request: 999 },
    );
    let (mut state, action) = expect_updated(response);
    assert!(network_portal_events(&action).is_empty());
    let _ = portal_service_request_closed(&mut state, 701);
    let response = answered_event(
        state,
        DesktopEvent::DesktopServiceSubscriptionRestored { request: 701 },
    );
    let (_, action) = expect_updated(response);
    assert!(network_portal_events(&action).is_empty());
}
