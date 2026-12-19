//! Real private buses, explicit held replies/setup results and positive wire
//! receipts. The watchdog catches hangs; elapsed time decides no assertion.

use super::*;
use crate::application_cooperation::{
    discovery::{ProcessBirth, SocketIdentity},
    test_support::{daemon_reply, name_change, pair, peer_bus, send_peer},
};
use crate::media_relay::{PATH, PLAYER, ROOT};
use seeddesk_core::dbus::{Connection, PROPERTIES_INTERFACE};
use seeddesk_test_seal::hang_guard::StallGuard;
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};

fn uid() -> u32 {
    // SAFETY: this reads only the sealed test's account identity.
    unsafe { libc::getuid() }
}

struct Daemon {
    child: Child,
    directory: tempfile::TempDir,
    bus: PeerIdentity,
}

impl Daemon {
    fn start() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("bus");
        // The daemon and clients must share this sealed PID namespace: its
        // GetConnectionUnixProcessID answers are authenticated host identities.
        let child = Command::new("/usr/bin/dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile"])
            .arg(format!("--address=unix:path={}", socket.display()))
            .env("XDG_RUNTIME_DIR", directory.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        assert!(Connection::wait_until_listening(&socket));
        let mut connection = discovery::open(&socket, uid()).unwrap();
        let bus = PeerIdentity {
            socket: SocketIdentity::read(&socket).unwrap(),
            guid: discovery::guid(&mut connection).unwrap(),
        };
        Self {
            child,
            directory,
            bus,
        }
    }

    fn endpoint(&self) -> Endpoint {
        Endpoint {
            connection: discovery::open(&self.bus.socket.path, uid()).unwrap(),
            inbox: VecDeque::new(),
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = &self.directory;
    }
}

struct Endpoint {
    connection: Bus,
    inbox: VecDeque<Message>,
}

impl Endpoint {
    fn observe_owners(&mut self) {
        discovery::subscribe(&mut self.connection).unwrap();
    }

    fn own(&mut self, name: &str) {
        let reply = discovery::call(
            &mut self.connection,
            "RequestName",
            vec![Value::Str(name.into()), Value::Uint32(4)],
        )
        .unwrap();
        assert_eq!(reply.body, vec![Value::Uint32(1)]);
    }

    fn release(&mut self, name: &str) {
        let reply = discovery::call(
            &mut self.connection,
            "ReleaseName",
            vec![Value::Str(name.into())],
        )
        .unwrap();
        assert_eq!(reply.body, vec![Value::Uint32(1)]);
    }

    fn send(&mut self, message: Message) -> u32 {
        let serial = self.connection.send(message).unwrap();
        self.connection.flush().unwrap();
        serial
    }

    fn names(&mut self) -> BTreeSet<String> {
        let reply = discovery::call(&mut self.connection, "ListNames", vec![]).unwrap();
        reply.body[0]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect()
    }

    fn aliases(&mut self) -> BTreeSet<String> {
        self.names()
            .into_iter()
            .filter(|name| name.starts_with(media_relay::ALIAS_PREFIX))
            .collect()
    }
}

struct Host {
    media: MediaDomain,
    registry: Registry,
    transport: Transport,
    next_lease: u64,
    hold_signal_acks: bool,
    signal_acks: Vec<SourceEvent>,
}

impl Host {
    fn new() -> Self {
        Self {
            media: MediaDomain::default(),
            registry: Registry::default(),
            transport: Transport::new(uid()),
            next_lease: 0,
            hold_signal_acks: false,
            signal_acks: Vec::new(),
        }
    }

    fn register(&mut self, bus: &PeerIdentity) -> LeaseId {
        self.next_lease += 1;
        let lease = LeaseId(self.next_lease);
        self.registry
            .register(lease, bus.clone(), BTreeSet::new())
            .unwrap();
        self.media.register(lease, bus.clone()).unwrap();
        lease
    }

    fn events(&mut self, events: Vec<SourceEvent>) -> bool {
        let any = !events.is_empty();
        for event in events {
            let event = match event {
                SourceEvent::Batch {
                    bus,
                    messages,
                    owners,
                    recipients,
                } if self.hold_signal_acks => {
                    let (held, visible): (Vec<_>, Vec<_>) = messages.iter().cloned().partition(|message| {
                        self.media.sources.get(&bus).is_some_and(|source| {
                            matches!(&source.subscriptions, Subscriptions::Pending(pending) if message.reply_serial.is_some_and(|serial| pending.contains(&serial)))
                        })
                    });
                    if !held.is_empty() {
                        self.signal_acks.push(SourceEvent::Batch {
                            bus: bus.clone(),
                            messages: held.into(),
                            owners: Arc::from([]),
                            recipients: Arc::clone(&recipients),
                        });
                    }
                    SourceEvent::Batch {
                        bus,
                        messages: visible.into(),
                        owners,
                        recipients,
                    }
                }
                event => event,
            };
            self.media
                .source_event(&event, &mut self.registry, &mut self.transport)
                .unwrap();
        }
        any
    }

    fn held_signal_acks(&self) -> usize {
        self.signal_acks
            .iter()
            .map(|event| match event {
                SourceEvent::Batch { messages, .. } => messages.len(),
                _ => unreachable!("the fixture holds only subscription reply batches"),
            })
            .sum()
    }

    fn release_signal_acks(&mut self) {
        self.hold_signal_acks = false;
        let mut events = std::mem::take(&mut self.signal_acks);
        for event in &mut events {
            let SourceEvent::Batch {
                bus, recipients, ..
            } = event
            else {
                unreachable!();
            };
            // Only the ACK is delayed. Deliver it with today's ownership
            // snapshot, never replay an earlier cache over a newer owner.
            *recipients = Arc::new(
                self.media
                    .sources
                    .get(bus)
                    .map(|source| {
                        source
                            .names
                            .iter()
                            .filter_map(|name| {
                                self.transport
                                    .recipient(bus, name)
                                    .map(|recipient| (name.clone(), recipient.clone()))
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            );
        }
        self.events(events);
    }

    fn step(&mut self, open_targets: bool) -> bool {
        let events = self.transport.reconcile(&self.registry).unwrap();
        let mut progress = self.events(events);
        // The fixture runs these explicit setup steps serially. Production
        // schedules both setup kinds on the shared host startup pool instead.
        for setup in self.transport.take_setups() {
            let result = setup.open();
            let events = self
                .transport
                .complete_setup(result, &self.registry)
                .unwrap();
            self.events(events);
            progress = true;
        }
        let events = self.transport.pump();
        progress |= self.events(events);
        self.media
            .turn_targets(&mut self.registry, &mut self.transport)
            .unwrap();
        if open_targets {
            for setup in self.media.take_setups() {
                let result = setup.open();
                self.media
                    .complete_setup(result, &mut self.registry, &mut self.transport)
                    .unwrap();
                progress = true;
            }
        }
        // Publish interests changed by a domain before asking about readiness.
        let events = self.transport.reconcile(&self.registry).unwrap();
        progress | self.events(events) | self.transport.has_pending_setups()
    }

    fn poll(&self, endpoint: Option<&Endpoint>) {
        let mut entries = self.transport.poll_entries();
        entries.extend(self.media.poll_entries());
        if let Some(endpoint) = endpoint {
            entries.push(libc::pollfd {
                fd: endpoint.connection.fd(),
                events: libc::POLLIN
                    | if endpoint.connection.wants_write() {
                        libc::POLLOUT
                    } else {
                        0
                    },
                revents: 0,
            });
        }
        assert!(
            !entries.is_empty(),
            "the expected receipt has no live transport"
        );
        // SAFETY: entries owns the complete writable descriptor array. The
        // sealed watchdog owns the hang bound, not any behavioural deadline.
        let result = unsafe { libc::poll(entries.as_mut_ptr(), entries.len() as libc::nfds_t, -1) };
        assert!(
            result >= 0
                || std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
        );
    }

    fn until(&mut self, predicate: impl Fn(&Self) -> bool) {
        loop {
            let progress = self.step(true);
            if predicate(self) {
                return;
            }
            if !progress
                && !self.transport.has_buffered_messages()
                && !self.media.has_buffered_messages()
            {
                self.poll(None);
            }
        }
    }

    fn ready(&mut self, lease: LeaseId) {
        self.until(|host| {
            host.transport.ready(&host.media.leases[&lease])
                && host.media.ready(lease, &host.transport).unwrap()
        });
    }

    fn receive(&mut self, endpoint: &mut Endpoint, matches: impl Fn(&Message) -> bool) -> Message {
        loop {
            let progress = self.step(true);
            endpoint.connection.flush().unwrap();
            endpoint
                .inbox
                .extend(endpoint.connection.receive().unwrap());
            if let Some(index) = endpoint.inbox.iter().position(&matches) {
                return endpoint.inbox.remove(index).unwrap();
            }
            if !progress
                && !self.transport.has_buffered_messages()
                && !self.media.has_buffered_messages()
                && !endpoint.connection.has_buffered_message()
            {
                self.poll(Some(endpoint));
            }
        }
    }

    #[track_caller]
    fn pump_events(&mut self) {
        let events = self.transport.pump();
        self.events(events);
    }

    #[track_caller]
    fn await_reply(&mut self, endpoint: &mut Endpoint, serial: u32) -> Message {
        self.receive(endpoint, |message| message.reply_serial == Some(serial))
    }

    #[track_caller]
    fn await_alias_removed(&mut self, endpoint: &mut Endpoint, alias: &str) {
        self.receive(endpoint, |message| {
            discovery::owner_event(message)
                .is_some_and(|event| event.name == alias && event.current.is_empty())
        });
    }

    #[track_caller]
    fn wait_queued_opening(&mut self, ready_bus: Option<&PeerIdentity>) {
        loop {
            let progress = self.step(false);
            let bus_ready = ready_bus.is_none_or(|bus| self.transport.ready(bus));
            if bus_ready
                && self
                    .media
                    .opening
                    .values()
                    .any(|opening| matches!(opening, Opening::Queued(_)))
            {
                break;
            }
            if !progress {
                self.poll(None);
            }
        }
    }

    #[track_caller]
    fn complete(&mut self, opened: TargetSetupResult) {
        self.media
            .complete_setup(opened, &mut self.registry, &mut self.transport)
            .unwrap();
    }

    #[track_caller]
    fn deregister(&mut self, lease: LeaseId) {
        self.media
            .deregister(lease, &mut self.registry, &mut self.transport)
            .unwrap();
    }

    fn alias(&self, controller: &PeerIdentity, service: &str) -> String {
        self.media
            .targets
            .iter()
            .find(|(key, _)| &key.controller == controller && key.service == service)
            .unwrap()
            .1
            .player
            .alias()
            .to_owned()
    }
}

fn command(alias: &str, member: &str) -> Message {
    Message::call(alias, PATH, PLAYER, member)
}

fn call(message: &Message) -> bool {
    message.kind == MessageKind::MethodCall
}

fn delayed_source_discovery(preapplied: bool) {
    let directory = tempfile::tempdir().unwrap();
    let (source, _listener) = peer_bus(directory.path(), "delayed-source", "d");
    let controller = Daemon::start();
    let mut host = Host::new();
    let native_lease = LeaseId(100);
    host.registry
        .register(native_lease, source.clone(), BTreeSet::new())
        .unwrap();
    let (mut connection, mut wire) = pair();
    connection.unique_name = ":fixture.source".into();
    let observer = connection.unique_name.clone();
    host.transport
        .insert_test_source(source.clone(), connection, BTreeMap::new());
    let lease = host.register(&controller.bus);
    host.ready(lease);
    let service = "org.mpris.MediaPlayer2.delayed";
    let services = BTreeSet::from([service.into()]);
    let owner = ":fixture.player";
    for name in [owner, service] {
        wire.send_from_peer(name_change(name, "", owner)).unwrap();
    }
    wire.flush().unwrap();
    host.pump_events();
    if preapplied {
        host.registry
            .set_services(native_lease, services.clone())
            .unwrap();
        let events = host.transport.reconcile(&host.registry).unwrap();
        host.events(events);
    }
    host.register(&source);
    host.events(vec![SourceEvent::Added {
        bus: source.clone(),
        unique_name: observer.clone(),
        names: Arc::from([owner.into(), service.into()]),
        recipients: Arc::new(BTreeMap::new()),
    }]);
    // Hold the actual discovery requests before Transport can consume their
    // replies. Delaying SourceEvents alone would leave its cache settled.
    host.pump_events();
    let mut requests = Vec::new();
    for request in wire.receive().unwrap() {
        if request.member.as_deref() == Some("AddMatch") {
            let mut reply = daemon_reply(&request, vec![]);
            reply.destination = Some(observer.clone());
            wire.send_from_peer(reply).unwrap();
        } else {
            requests.push(request);
        }
    }
    wire.flush().unwrap();
    host.pump_events();
    assert!(matches!(
        host.media.sources[&source].subscriptions,
        Subscriptions::Ready
    ));
    assert!(host.transport.ready(&controller.bus));
    assert!(host.media.sources[&source].players.is_empty());
    assert!(!host.transport.services_ready(&source, &services));
    assert!(!host.media.ready(lease, &host.transport).unwrap());
    let events = host.transport.reconcile(&host.registry).unwrap();
    if preapplied {
        assert!(
            events.is_empty(),
            "the native lease already applied the same union"
        );
    }
    host.events(events);
    host.pump_events();
    requests.extend(wire.receive().unwrap());
    assert_eq!(requests.len(), 2);
    let owner_query = requests
        .iter()
        .find(|request| request.member.as_deref() == Some("GetNameOwner"))
        .unwrap();
    let pid_query = requests
        .iter()
        .find(|request| request.member.as_deref() == Some("GetConnectionUnixProcessID"))
        .unwrap();
    assert_eq!(owner_query.body, vec![Value::Str(service.into())]);
    assert_eq!(pid_query.body, vec![Value::Str(owner.into())]);
    send_peer(
        &mut wire,
        daemon_reply(owner_query, vec![Value::Str(owner.into())]),
    );
    host.pump_events();
    assert!(host.media.sources[&source].players.is_empty());
    assert!(!host.media.ready(lease, &host.transport).unwrap());
    send_peer(
        &mut wire,
        daemon_reply(pid_query, vec![Value::Uint32(std::process::id())]),
    );
    host.pump_events();
    assert!(host.media.sources[&source].players.contains_key(service));
    assert!(host.transport.services_ready(&source, &services));
    assert!(!host.media.ready(lease, &host.transport).unwrap());
    let mut setups = host.media.take_setups();
    assert_eq!(setups.len(), 1);
    let opened = setups.pop().unwrap().open();
    assert!(!host.media.ready(lease, &host.transport).unwrap());
    host.complete(opened);
    assert!(host.media.ready(lease, &host.transport).unwrap());
    let alias = host.alias(&controller.bus, service);
    let mut client = controller.endpoint();
    assert_eq!(client.aliases(), BTreeSet::from([alias.clone()]));
    let target = host.media.targets.values().next().unwrap();
    assert_eq!(
        discovery::owner(&mut client.connection, &alias).unwrap(),
        Some(target.connection.unique_name.clone())
    );
}

#[test]
fn automatic_discovery_prepares_distinct_owner_aliases_before_controller_readiness() {
    seeddesk_test_seal::seal_test!();
    let _guard = StallGuard::start("MPRIS discovery", Duration::from_secs(60));
    let source = Daemon::start();
    let controller = Daemon::start();
    let other_controller = Daemon::start();
    let mut first = source.endpoint();
    let mut second = source.endpoint();
    first.own("org.mpris.MediaPlayer2.vlc");
    second.own("org.mpris.MediaPlayer2.music");
    let mut host = Host::new();
    host.register(&source.bus);
    let controller_lease = host.register(&controller.bus);
    let other_lease = host.register(&other_controller.bus);
    host.ready(controller_lease);
    host.ready(other_lease);
    // A freshly connected, independently launched controller needs no role.
    let mut client = controller.endpoint();
    let aliases = client.aliases();
    assert_eq!(aliases.len(), 2);
    assert!(aliases.iter().any(|alias| alias.contains(".vlc.")));
    assert!(aliases.iter().any(|alias| alias.contains(".music.")));
    let owners = aliases
        .iter()
        .map(|alias| {
            discovery::owner(&mut client.connection, alias)
                .unwrap()
                .unwrap()
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        owners.len(),
        2,
        "each player has its own exported unique owner"
    );
    assert_eq!(other_controller.endpoint().aliases(), aliases);
    assert!(source.endpoint().aliases().is_empty());
    assert_eq!(
        host.transport.poll_entries().len(),
        3,
        "one shared source connection per bus"
    );
    assert_eq!(
        host.media.targets.len(),
        4,
        "two players on each other controller bus"
    );
    assert!(host
        .media
        .interests
        .values()
        .all(|names| names.iter().all(|name| media_relay::source_name(name))));
    for preapplied in [false, true] {
        delayed_source_discovery(preapplied);
    }
}

#[test]
fn controller_methods_properties_and_signals_round_trip_only_to_captured_player() {
    seeddesk_test_seal::seal_test!();
    let _guard = StallGuard::start("MPRIS wire forwarding", Duration::from_secs(60));
    let source = Daemon::start();
    let controller = Daemon::start();
    let mut player = source.endpoint();
    player.own("org.mpris.MediaPlayer2.vlc");
    let mut host = Host::new();
    host.hold_signal_acks = true;
    host.register(&source.bus);
    let lease = host.register(&controller.bus);
    host.until(|host| {
        host.held_signal_acks() == 4
            && host.transport.ready(&source.bus)
            && host
                .media
                .sources
                .get(&source.bus)
                .is_some_and(|source| !source.players.is_empty())
    });
    assert!(
        !host.media.ready(lease, &host.transport).unwrap(),
        "queued AddMatch calls are not positive acknowledgements"
    );
    assert!(host.media.targets.is_empty());
    for event in &host.signal_acks {
        let SourceEvent::Batch { messages, .. } = event else {
            unreachable!();
        };
        assert!(messages
            .iter()
            .all(|message| message.kind == MessageKind::MethodReturn
                && message.sender.as_deref() == Some(BUS_SERVICE)
                && message.body.is_empty()));
    }
    let (controller_acks, source_acks): (Vec<_>, Vec<_>) =
        std::mem::take(&mut host.signal_acks).into_iter().partition(
            |event| matches!(event, SourceEvent::Batch { bus, .. } if bus == &controller.bus),
        );
    host.signal_acks = source_acks;
    host.hold_signal_acks = false;
    host.events(controller_acks);
    assert!(matches!(
        host.media.sources[&controller.bus].subscriptions,
        Subscriptions::Ready
    ));
    assert!(
        !host.media.ready(lease, &host.transport).unwrap(),
        "a controller ACK cannot replace its remote player's source ACK"
    );
    host.release_signal_acks();
    host.ready(lease);
    let alias = host.alias(&controller.bus, "org.mpris.MediaPlayer2.vlc");
    let mut client = controller.endpoint();
    let exported_owner = discovery::owner(&mut client.connection, &alias)
        .unwrap()
        .unwrap();
    let body = vec![
        Value::ObjectPath("/track/current".into()),
        Value::Int64(420),
    ];
    let serial = client.send(command(&alias, "SetPosition").with_body(body.clone()));
    let forwarded = host.receive(&mut player, call);
    assert_eq!(forwarded.member.as_deref(), Some("SetPosition"));
    assert_eq!(forwarded.body, body);
    assert_eq!(
        forwarded.destination.as_deref(),
        Some(player.connection.unique_name.as_str())
    );
    assert_eq!(
        forwarded.sender.as_deref(),
        host.transport.unique_name(&source.bus)
    );
    player.send(Message::reply_to(&forwarded, vec![]));
    let answer = host.await_reply(&mut client, serial);
    assert_eq!(answer.kind, MessageKind::MethodReturn);
    assert_eq!(answer.sender.as_deref(), Some(exported_owner.as_str()));
    let serial = client.send(
        Message::call(&alias, PATH, PROPERTIES_INTERFACE, "Get").with_body(vec![
            Value::Str(ROOT.into()),
            Value::Str("Fullscreen".into()),
        ]),
    );
    let forwarded = host.receive(&mut player, call);
    assert!(forwarded.is(PROPERTIES_INTERFACE, "Get"));
    let body = vec![Value::Variant(Box::new(Value::Bool(true)))];
    player.send(Message::reply_to(&forwarded, body.clone()));
    assert_eq!(host.await_reply(&mut client, serial).body, body);
    discovery::call(
        &mut client.connection,
        "AddMatch",
        vec![Value::Str(format!("type='signal',path='{PATH}'"))],
    )
    .unwrap();
    player.send(Message::signal(PATH, PLAYER, "Seeked").with_body(vec![Value::Int64(420)]));
    let signal = host.receive(&mut client, |message| message.is(PLAYER, "Seeked"));
    assert_eq!(signal.sender.as_deref(), Some(exported_owner.as_str()));
    assert_eq!(signal.body, vec![Value::Int64(420)]);
    player.send(
        Message::signal(PATH, PROPERTIES_INTERFACE, "PropertiesChanged").with_body(vec![
            Value::Str(ROOT.into()),
            Value::Array {
                element: "{sv}".into(),
                items: vec![Value::DictEntry(
                    Box::new(Value::Str("Fullscreen".into())),
                    Box::new(Value::Variant(Box::new(Value::Bool(true)))),
                )],
            },
            Value::strings(Vec::new()),
        ]),
    );
    let signal = host.receive(&mut client, |message| {
        message.is(PROPERTIES_INTERFACE, "PropertiesChanged")
    });
    assert_eq!(signal.sender.as_deref(), Some(exported_owner.as_str()));
    assert_eq!(signal.body[0], Value::Str(ROOT.into()));
    assert_eq!(signal.body[1].entry("Fullscreen"), Some(&Value::Bool(true)));
    let serial = client.send(command(&alias, "Play"));
    let forwarded = host.receive(&mut player, call);
    player.send(Message::error_to(
        &forwarded,
        "org.mpris.MediaPlayer2.Player.Error.Failed",
        "The test track cannot play.",
    ));
    let error = host.await_reply(&mut client, serial);
    assert_eq!(
        error.error_name.as_deref(),
        Some("org.mpris.MediaPlayer2.Player.Error.Failed")
    );
    assert_eq!(
        error.body,
        vec![Value::Str("The test track cannot play.".into())]
    );
    client.send(command(&alias, "Pause").without_reply());
    let forwarded = host.receive(&mut player, call);
    assert_eq!(forwarded.member.as_deref(), Some("Pause"));
    assert!(!forwarded.expects_reply());
    assert!(
        host.media.pending.is_empty(),
        "one-way calls retain no reply waiter after admission"
    );
    drop(host);

    // A refusal and delayed replies enter through the same source-event seam
    // as real ACKs. No global domain error or replacement lease consumes them.
    let mut host = Host::new();
    host.hold_signal_acks = true;
    let source_lease = host.register(&source.bus);
    let controller_lease = host.register(&controller.bus);
    host.until(|host| host.held_signal_acks() == 4);
    let mut late = None;
    for event in &mut host.signal_acks {
        let SourceEvent::Batch {
            bus,
            messages,
            recipients,
            ..
        } = event
        else {
            unreachable!();
        };
        if bus == &source.bus && late.is_none() {
            late = Some(SourceEvent::Batch {
                bus: bus.clone(),
                messages: Arc::clone(messages),
                owners: Arc::from([]),
                recipients: Arc::clone(recipients),
            });
            let refused = &mut Arc::make_mut(messages)[0];
            refused.kind = MessageKind::Error;
            refused.error_name = Some("org.freedesktop.DBus.Error.AccessDenied".into());
            refused.body = vec![Value::Str("The test bus refuses media signals.".into())];
        }
    }
    host.registry
        .register(LeaseId(100), controller.bus.clone(), BTreeSet::new())
        .unwrap();
    host.deregister(controller_lease);
    assert!(matches!(
        host.media.sources[&controller.bus].subscriptions,
        Subscriptions::Unstarted
    ));
    host.release_signal_acks();
    assert!(
        host.media.ready(source_lease, &host.transport).is_err(),
        "negative bus ACK is a scoped readiness failure"
    );
    assert!(matches!(
        host.media.sources[&source.bus].subscriptions,
        Subscriptions::Failed(_)
    ));
    assert!(
        matches!(
            host.media.sources[&controller.bus].subscriptions,
            Subscriptions::Unstarted
        ),
        "late ACKs cannot revive a retired media lease"
    );
    assert!(host.media.targets.is_empty());
    let healthy_controller = Daemon::start();
    let mut healthy_player = controller.endpoint();
    let healthy_service = "org.mpris.MediaPlayer2.music";
    healthy_player.own(healthy_service);
    let fresh_controller_lease = host.register(&controller.bus);
    let healthy_controller_lease = host.register(&healthy_controller.bus);
    host.ready(fresh_controller_lease);
    host.ready(healthy_controller_lease);
    assert!(
        host.media.ready(source_lease, &host.transport).is_err(),
        "the failed source's own bus remains unavailable"
    );
    let healthy_alias = host.alias(&healthy_controller.bus, healthy_service);
    let mut healthy_client = healthy_controller.endpoint();
    assert_eq!(
        healthy_client.aliases(),
        BTreeSet::from([healthy_alias.clone()]),
        "the failed remote player's alias is excluded"
    );
    let healthy_owner = discovery::owner(&mut healthy_client.connection, &healthy_alias)
        .unwrap()
        .unwrap();
    let serial = healthy_client.send(command(&healthy_alias, "Next"));
    let forwarded = host.receive(&mut healthy_player, call);
    assert_eq!(forwarded.member.as_deref(), Some("Next"));
    assert_eq!(
        forwarded.destination.as_deref(),
        Some(healthy_player.connection.unique_name.as_str())
    );
    healthy_player.send(Message::reply_to(&forwarded, vec![]));
    let answer = host.await_reply(&mut healthy_client, serial);
    assert_eq!(
        answer.kind,
        MessageKind::MethodReturn,
        "healthy media forwarding survives another source's refused subscription"
    );
    host.registry.release_bus(&source.bus);
    let events = host.transport.reconcile(&host.registry).unwrap();
    host.events(events);
    host.events(vec![late.unwrap()]);
    assert!(
        !host.media.sources.contains_key(&source.bus),
        "a late positive ACK cannot revive a removed source"
    );
    assert_eq!(
        discovery::owner(&mut healthy_client.connection, &healthy_alias)
            .unwrap()
            .as_deref(),
        Some(healthy_owner.as_str()),
        "unrelated aliases retain their exact owner"
    );
}

#[test]
fn source_replacement_retires_pending_calls_and_never_retargets_them() {
    seeddesk_test_seal::seal_test!();
    let _guard = StallGuard::start("MPRIS owner retirement", Duration::from_secs(60));
    let source = Daemon::start();
    let controller = Daemon::start();
    let mut old = source.endpoint();
    let service = "org.mpris.MediaPlayer2.vlc";
    old.own(service);
    let mut host = Host::new();
    host.register(&source.bus);
    let lease = host.register(&controller.bus);
    host.ready(lease);
    let alias = host.alias(&controller.bus, service);
    let mut client = controller.endpoint();
    client.observe_owners();
    let serial = client.send(command(&alias, "Play"));
    let held = host.receive(&mut old, call);
    old.release(service);
    let mut replacement = source.endpoint();
    replacement.own(service);
    let new_owner = replacement.connection.unique_name.clone();
    host.until(|host| {
        host.media
            .sources
            .get(&source.bus)
            .and_then(|source| source.players.get(service))
            .is_some_and(|player| player.recipient.owner == new_owner)
    });
    host.ready(lease);
    let error = host.await_reply(&mut client, serial);
    assert_eq!(error.kind, MessageKind::Error);
    assert_eq!(
        error.error_name.as_deref(),
        Some("org.freedesktop.DBus.Error.Disconnected")
    );
    let new_alias = host.alias(&controller.bus, service);
    assert_ne!(alias, new_alias);
    host.await_alias_removed(&mut client, &alias);
    assert!(!client.names().contains(&alias));
    assert!(host.media.pending.is_empty());
    old.send(Message::reply_to(&held, vec![]));
    let serial = client.send(command(&new_alias, "Next"));
    let current = host.receive(&mut replacement, call);
    assert_eq!(
        current.member.as_deref(),
        Some("Next"),
        "the held Play was never replayed to a replacement"
    );
    assert_eq!(current.destination.as_deref(), Some(new_owner.as_str()));
    replacement.send(Message::reply_to(&current, vec![]));
    assert_eq!(
        host.await_reply(&mut client, serial).kind,
        MessageKind::MethodReturn
    );
}

#[test]
fn caller_and_controller_losses_cancel_only_their_pending_work() {
    seeddesk_test_seal::seal_test!();
    let _guard = StallGuard::start("MPRIS controller retirement", Duration::from_secs(60));
    let source = Daemon::start();
    let first = Daemon::start();
    let second = Daemon::start();
    let mut player = source.endpoint();
    let service = "org.mpris.MediaPlayer2.vlc";
    player.own(service);
    let mut native = second.endpoint();
    native.own("org.example.Native");
    let mut host = Host::new();
    host.register(&source.bus);
    let first_lease = host.register(&first.bus);
    let second_lease = host.register(&second.bus);
    host.registry
        .register(
            LeaseId(100),
            second.bus.clone(),
            BTreeSet::from(["org.example.Native".into()]),
        )
        .unwrap();
    host.ready(first_lease);
    host.ready(second_lease);
    let mut caller = first.endpoint();
    let mut other = second.endpoint();
    other.observe_owners();
    caller.send(command(&host.alias(&first.bus, service), "Play"));
    let held_first = host.receive(&mut player, call);
    let other_alias = host.alias(&second.bus, service);
    let other_serial = other.send(command(&other_alias, "Pause"));
    let held_second = host.receive(&mut player, call);
    assert_eq!(host.media.pending.len(), 2);
    let ended_caller = caller.connection.unique_name.clone();
    drop(caller);
    host.until(|host| host.media.pending.len() == 1);
    assert!(host
        .media
        .pending
        .values()
        .all(|pending| pending.forward.caller() != ended_caller));
    host.deregister(second_lease);
    assert!(host.media.pending.is_empty());
    let error = host.await_reply(&mut other, other_serial);
    assert_eq!(
        error.error_name.as_deref(),
        Some("org.freedesktop.DBus.Error.Disconnected")
    );
    host.await_alias_removed(&mut other, &other_alias);
    assert!(other.aliases().is_empty());
    assert!(
        host.transport
            .recipient(&second.bus, "org.example.Native")
            .is_some(),
        "media release preserves the native service lease"
    );
    player.send(Message::reply_to(&held_first, vec![]));
    player.send(Message::reply_to(&held_second, vec![]));
    let mut replacement_caller = first.endpoint();
    let serial = replacement_caller.send(command(&host.alias(&first.bus, service), "Next"));
    let current = host.receive(&mut player, call);
    assert_eq!(current.member.as_deref(), Some("Next"));
    player.send(Message::reply_to(&current, vec![]));
    let reply = host.await_reply(&mut replacement_caller, serial);
    assert_eq!(reply.kind, MessageKind::MethodReturn);
    assert_eq!(
        reply.destination.as_deref(),
        Some(replacement_caller.connection.unique_name.as_str())
    );
}

#[test]
fn pending_target_setup_does_not_block_existing_controller_turns() {
    seeddesk_test_seal::seal_test!();
    let _guard = StallGuard::start("MPRIS pending startup", Duration::from_secs(60));
    let source = Daemon::start();
    let controller = Daemon::start();
    let later_controller = Daemon::start();
    let mut player = source.endpoint();
    let service = "org.mpris.MediaPlayer2.vlc";
    player.own(service);
    let mut other_player = source.endpoint();
    other_player.own("org.mpris.MediaPlayer2.music");
    let mut host = Host::new();
    host.register(&source.bus);
    let lease = host.register(&controller.bus);
    host.ready(lease);
    let later_lease = host.register(&later_controller.bus);
    host.wait_queued_opening(Some(&later_controller.bus));
    assert!(host.media.take_setups_up_to(0).is_empty());
    let setups = host.media.take_setups_up_to(1);
    assert_eq!(setups.len(), 1);
    assert_eq!(
        host.media
            .opening
            .values()
            .filter(|opening| matches!(opening, Opening::Queued(_)))
            .count(),
        1,
        "unadmitted setup intent remains in the domain map"
    );
    assert!(!host.media.ready(later_lease, &host.transport).unwrap());
    let mut client = controller.endpoint();
    let serial = client.send(command(&host.alias(&controller.bus, service), "Play"));
    let received = host.receive(&mut player, call);
    player.send(Message::reply_to(&received, vec![]));
    assert_eq!(
        host.await_reply(&mut client, serial).kind,
        MessageKind::MethodReturn
    );
    assert!(!host.media.ready(later_lease, &host.transport).unwrap());
    for setup in setups {
        host.complete(setup.open());
    }
    host.ready(later_lease);
    assert_eq!(later_controller.endpoint().aliases().len(), 2);
}

#[test]
fn late_target_setup_cannot_attach_after_lease_retirement() {
    seeddesk_test_seal::seal_test!();
    let _guard = StallGuard::start("MPRIS late setup", Duration::from_secs(60));
    let source = Daemon::start();
    let controller = Daemon::start();
    let mut player = source.endpoint();
    player.own("org.mpris.MediaPlayer2.vlc");
    let mut host = Host::new();
    host.register(&source.bus);
    let lease = host.register(&controller.bus);
    host.wait_queued_opening(None);
    let mut setups = host.media.take_setups();
    assert_eq!(setups.len(), 1);
    let setup = setups.pop().unwrap();
    let mut observer = controller.endpoint();
    observer.observe_owners();
    let alias = media_relay::alias(&setup.key.service, setup.key.instance).unwrap();
    let cancel = setup.cancel_handle();
    let opened = setup.open();
    assert!(!host.media.ready(lease, &host.transport).unwrap());
    assert_eq!(controller.endpoint().aliases().len(), 1);
    host.deregister(lease);
    assert!(cancel.is_cancelled());
    host.complete(opened);
    assert!(host.media.targets.is_empty());
    assert!(host.media.opening.is_empty());
    host.await_alias_removed(&mut observer, &alias);
    assert!(controller.endpoint().aliases().is_empty());
}

#[test]
fn target_setup_cancellation_interrupts_an_unanswered_authentication() {
    seeddesk_test_seal::seal_test!();
    let _guard = StallGuard::start("MPRIS cancelled authentication", Duration::from_secs(60));
    let source = Daemon::start();
    let mut player = source.endpoint();
    let service = "org.mpris.MediaPlayer2.vlc";
    player.own(service);
    let directory = tempfile::tempdir().unwrap();
    let (controller, listener) = peer_bus(directory.path(), "unanswered", "f");
    let setup = TargetSetup {
        key: TargetKey {
            controller,
            source: source.bus.clone(),
            service: service.into(),
            instance: uuid::Uuid::from_u128(1),
        },
        recipient: Recipient {
            bus: source.bus.clone(),
            service: service.into(),
            owner: player.connection.unique_name.clone(),
            process: ProcessBirth::read(std::process::id()).unwrap(),
        },
        cancel: TargetSetupCancel::new().unwrap(),
    };
    let cancel = setup.cancel_handle();
    let worker = std::thread::spawn(move || setup.open());
    let (stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream);
    let mut authentication = Vec::new();
    reader.read_until(b'\n', &mut authentication).unwrap();
    assert!(authentication.windows(4).any(|word| word == b"AUTH"));
    cancel.cancel();
    let result = worker.join().unwrap();
    assert!(result.connection.is_err());
    assert!(cancel.is_cancelled());
    let mut remaining = Vec::new();
    assert_eq!(
        reader.read_until(b'\n', &mut remaining).unwrap(),
        0,
        "cancellation shuts down the published raw stream before join"
    );
}
