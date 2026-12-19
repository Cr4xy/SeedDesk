//! Real socket pairs with pinned fixture identities, without a bus daemon or
//! timing-based acceptance. Only common Transport.pump reads source messages.

use super::super::test_support::{
    daemon_error, daemon_reply, name_change, pair, peer_bus, read_fd_string, send_peer, temp_fd,
};
use super::*;
use seeddesk_core::application_cooperation::{
    CallbackMethod, FdPolicy, NativeInterface, NativeMethod, NativeSignal, ReturnedObject,
    ReverseCallback,
};
use std::{fs, os::unix::net::UnixListener};

const SERVICE: &str = "org.example.Native";
const PATH: &str = "/org/example/Native";
const INTERFACE: &str = "org.example.Native";
const CALLBACK: &str = "/org/example/NativeCommand";
const CALLBACK_INTERFACE: &str = "org.example.NativeCommand";
const CALLER: &str = ":caller.1";
const TARGET: &str = ":target.1";
const LOCAL_HOST: &str = ":host.local";
const REMOTE_HOST: &str = ":host.remote";

fn route() -> NativeRoute {
    NativeRoute {
        service: SERVICE.into(),
        object_path: PATH.into(),
        profile_key: "exact-profile".into(),
        interfaces: vec![NativeInterface {
            name: INTERFACE.into(),
            methods: vec![
                NativeMethod {
                    member: "Activate".into(),
                    input_signature: "a{sv}".into(),
                    output_signature: String::new(),
                    fd_policy: FdPolicy::None,
                    reverse_callback: None,
                    returned_object: None,
                },
                NativeMethod {
                    member: "CommandLine".into(),
                    input_signature: "oaaya{sv}".into(),
                    output_signature: "i".into(),
                    fd_policy: FdPolicy::Stdin,
                    reverse_callback: Some(ReverseCallback {
                        argument_index: 0,
                        object_path: CALLBACK.into(),
                        interface: CALLBACK_INTERFACE.into(),
                        methods: vec![CallbackMethod {
                            member: "Print".into(),
                            input_signature: "s".into(),
                            output_signature: String::new(),
                        }],
                    }),
                    returned_object: None,
                },
            ],
        }],
        provider: None,
    }
}

fn declaration(routes: Vec<NativeRoute>) -> CooperationRegistry {
    CooperationRegistry {
        native_routes: routes,
        ..CooperationRegistry::default()
    }
}

fn activate(route: &NativeRoute, serial: u32) -> Message {
    let mut message = Message::call(&route.service, &route.object_path, INTERFACE, "Activate")
        .with_body(vec![Value::Array {
            element: "{sv}".into(),
            items: vec![],
        }]);
    message.sender = Some(CALLER.into());
    message.serial = serial;
    message
}

fn command(serial: u32) -> Message {
    let mut message = Message::call(SERVICE, PATH, INTERFACE, "CommandLine").with_body(vec![
        Value::ObjectPath(CALLBACK.into()),
        Value::Array {
            element: "ay".into(),
            items: vec![],
        },
        Value::Array {
            element: "{sv}".into(),
            items: vec![],
        },
    ]);
    message.sender = Some(CALLER.into());
    message.serial = serial;
    message
}

struct Fixture {
    _directory: tempfile::TempDir,
    _listeners: Vec<UnixListener>,
    local: PeerIdentity,
    remote: PeerIdentity,
    transport: Transport,
    registry: Registry,
    domain: NativeDomain,
    local_wire: Bus,
    remote_wire: Bus,
    target: Bus,
    key: LinkKey,
}

impl Fixture {
    fn new(routes: Vec<NativeRoute>) -> Self {
        Self::launched(routes, "terminal", "editor")
    }

    /// `local` and `remote` are the registry applications the broker found
    /// the caller's and the recipient's launches to be.
    fn launched(routes: Vec<NativeRoute>, local: &str, remote: &str) -> Self {
        let applications = [local.to_owned(), remote.to_owned()];
        let directory = tempfile::tempdir().unwrap();
        let mut listeners = Vec::new();
        let mut buses = Vec::new();
        for (name, guid) in [("local", "a"), ("remote", "b")] {
            let (identity, listener) = peer_bus(directory.path(), name, guid);
            listeners.push(listener);
            buses.push(identity);
        }
        let local = buses.remove(0);
        let remote = buses.remove(0);
        let process = ProcessBirth::read(std::process::id()).unwrap();
        let mut transport = Transport::new(0);
        let mut domain = NativeDomain::default();
        let mut registry = Registry::default();
        let mut wires = Vec::new();
        for ((lease, bus, host, owner), application) in [
            (LeaseId(1), &local, LOCAL_HOST, LOCAL_HOST),
            (LeaseId(2), &remote, REMOTE_HOST, TARGET),
        ]
        .into_iter()
        .zip(applications)
        {
            domain
                .register(lease, bus.clone(), declaration(routes.clone()), application)
                .unwrap();
            registry
                .register(
                    lease,
                    bus.clone(),
                    routes.iter().map(|route| route.service.clone()).collect(),
                )
                .unwrap();
            let (mut connection, wire) = pair();
            connection.unique_name = host.into();
            transport.insert_test_source(
                bus.clone(),
                connection,
                routes
                    .iter()
                    .map(|route| {
                        (
                            route.service.clone(),
                            Recipient {
                                bus: bus.clone(),
                                service: route.service.clone(),
                                owner: owner.into(),
                                process,
                            },
                        )
                    })
                    .collect(),
            );
            if bus == &local {
                transport.insert_test_process(bus, CALLER, process);
            }
            let registration = domain.registrations.get_mut(bus).unwrap();
            registration.unique_name = Some(host.into());
            registration.owners = routes
                .iter()
                .map(|route| (route.service.clone(), owner.into()))
                .collect();
            if bus == &local {
                registration.advertised =
                    routes.iter().map(|route| route.service.clone()).collect();
            }
            wires.push(wire);
        }
        let (connection, target) = pair();
        let key = LinkKey {
            local: local.clone(),
            sender: CALLER.into(),
            remote: remote.clone(),
            owner: TARGET.into(),
        };
        domain.links.insert(
            key.clone(),
            Link {
                sender_birth: process,
                remote: connection,
                routes: BTreeMap::new(),
            },
        );
        Self {
            _directory: directory,
            _listeners: listeners,
            local,
            remote,
            transport,
            registry,
            domain,
            local_wire: wires.remove(0),
            remote_wire: wires.remove(0),
            target,
            key,
        }
    }

    #[track_caller]
    fn flush_local(&mut self) -> Vec<Message> {
        self.transport
            .with_source(&self.local, |source| source.flush())
            .unwrap();
        self.local_wire.receive().unwrap()
    }

    #[track_caller]
    fn flush_remote(&mut self) -> Vec<Message> {
        self.domain.turn_remote(&mut self.transport).unwrap();
        self.target.receive().unwrap()
    }

    #[track_caller]
    fn call(&mut self, message: Message) {
        self.domain
            .local_call(&self.local, message, &mut self.transport)
            .unwrap();
    }

    fn recipient(&self, route: &NativeRoute) -> Option<Recipient> {
        self.domain.recipient(&self.local, route, &self.transport)
    }

    #[track_caller]
    fn complete(&mut self, setup: NativeSetup, remote: Bus) {
        self.domain
            .complete_setup(
                NativeSetupResult {
                    key: setup.key,
                    id: setup.id,
                    cancel: setup.cancel,
                    result: Ok(remote),
                },
                &mut self.transport,
            )
            .unwrap();
    }

    #[track_caller]
    fn drop_local_service(&mut self) {
        self.source_batch(
            vec![],
            vec![discovery::OwnerEvent {
                name: SERVICE.into(),
                previous: LOCAL_HOST.into(),
                current: String::new(),
            }],
        );
    }

    #[track_caller]
    fn source_batch(&mut self, messages: Vec<Message>, owners: Vec<discovery::OwnerEvent>) {
        for message in messages {
            self.local_wire.send_from_peer(message).unwrap();
        }
        for owner in owners {
            self.local_wire
                .send_from_peer(name_change(&owner.name, &owner.previous, &owner.current))
                .unwrap();
        }
        self.local_wire.flush().unwrap();
        for event in self.transport.pump() {
            self.domain
                .source_event(&event, &mut self.registry, &mut self.transport)
                .unwrap();
        }
    }
}

#[test]
fn native_recipients_require_both_exact_declarations_and_exclude_common_host_proxies() {
    let mut fixture = Fixture::new(vec![route()]);
    assert_eq!(fixture.recipient(&route()).unwrap().owner, TARGET);
    for mutation in 0..3 {
        let registration = fixture
            .domain
            .registrations
            .get_mut(&fixture.remote)
            .unwrap();
        let changed_route = registration.routes.get_mut(SERVICE).unwrap();
        match mutation {
            0 => changed_route.profile_key = "another-profile".into(),
            1 => {
                *changed_route = route();
                changed_route.object_path = "/another".into();
            }
            _ => {
                *changed_route = route();
                changed_route.interfaces[0].methods[0].output_signature = "s".into();
            }
        }
        assert!(fixture.recipient(&route()).is_none());
    }
    fixture
        .domain
        .registrations
        .get_mut(&fixture.remote)
        .unwrap()
        .routes
        .insert(SERVICE.into(), route());
    // A real route declaration never turns the account host's own proxy into
    // a primary application, even if common discovery reports its ownership.
    let (mut connection, _wire) = pair();
    connection.unique_name = TARGET.into();
    let recipient = fixture
        .transport
        .recipient(&fixture.remote, SERVICE)
        .unwrap()
        .clone();
    fixture.transport.insert_test_source(
        fixture.remote.clone(),
        connection,
        BTreeMap::from([(SERVICE.into(), recipient)]),
    );
    assert!(fixture.recipient(&route()).is_none());
    for (lease, routes, application) in [
        (LeaseId(1), vec![route()], "editor"),
        (LeaseId(2), vec![], "editor"),
        // The broker's identity for a live bus cannot change either.
        (LeaseId(3), vec![route()], "terminal"),
    ] {
        assert!(fixture
            .domain
            .register(
                lease,
                fixture.remote.clone(),
                declaration(routes),
                application.into()
            )
            .is_err());
    }
}

#[test]
fn declared_routes_to_one_captured_owner_share_one_remote_connection() {
    let mut second = route();
    second.service = "org.example.SecondNative".into();
    second.object_path = "/org/example/SecondNative".into();
    let mut fixture = Fixture::new(vec![route(), second.clone()]);
    fixture.call(activate(&route(), 41));
    fixture.call(activate(&second, 42));
    let calls = fixture.flush_remote();
    assert_eq!(calls.len(), 2);
    assert_ne!(calls[0].serial, calls[1].serial);
    assert_eq!(fixture.domain.poll_entries().len(), 1);
    assert_eq!(fixture.domain.links[&fixture.key].routes.len(), 2);
    for call in &calls {
        let mut reply = Message::reply_to(call, vec![]);
        reply.sender = Some(TARGET.into());
        fixture.target.send_from_peer(reply).unwrap();
    }
    fixture.target.flush().unwrap();
    fixture.domain.turn_remote(&mut fixture.transport).unwrap();
    let replies = fixture.flush_local();
    assert_eq!(
        replies
            .iter()
            .map(|reply| reply.reply_serial.unwrap())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([41, 42])
    );
}

#[test]
fn shared_source_native_fd_and_callback_keep_domain_serials_and_captured_paths() {
    let mut fixture = Fixture::new(vec![route()]);
    let mut request = command(47);
    request
        .attach_unix_fd(temp_fd(b"native adapter stdin"))
        .unwrap();
    fixture.call(request);
    let forwarded = fixture.flush_remote().pop().unwrap();
    assert_eq!(forwarded.unix_fd_count(), 1);
    assert_eq!(
        read_fd_string(forwarded.unix_fd(0).unwrap()),
        "native adapter stdin"
    );
    let media_serial = fixture
        .transport
        .send(
            &fixture.local,
            Message::call(TARGET, "/org/example/Media", "org.example.Media", "Query"),
        )
        .unwrap();
    let mut callback = Message::call(":remote.link", CALLBACK, CALLBACK_INTERFACE, "Print")
        .with_body(vec![Value::Str("output".into())]);
    callback.sender = Some(TARGET.into());
    let callback_serial = fixture.target.send_from_peer(callback).unwrap();
    fixture.target.flush().unwrap();
    fixture.domain.turn_remote(&mut fixture.transport).unwrap();
    let local = fixture.flush_local();
    let reverse = local
        .iter()
        .find(|message| message.member.as_deref() == Some("Print"))
        .unwrap();
    assert_ne!(media_serial, reverse.serial);
    assert_eq!(reverse.path.as_deref(), Some(CALLBACK));
    assert_eq!(reverse.destination.as_deref(), Some(CALLER));
    let mut reply = Message::reply_to(reverse, vec![]);
    reply.sender = Some(CALLER.into());
    fixture.source_batch(vec![reply], vec![]);
    let reply = fixture.flush_remote().pop().unwrap();
    assert_eq!(reply.reply_serial, Some(callback_serial));
    assert_eq!(reply.destination.as_deref(), Some(TARGET));
}

#[test]
fn common_source_owner_fences_retire_pending_native_calls_without_replacement_rerouting() {
    let mut fixture = Fixture::new(vec![route()]);
    fixture.call(activate(&route(), 51));
    let forwarded = fixture.flush_remote().pop().unwrap();
    send_peer(&mut fixture.remote_wire, name_change(TARGET, TARGET, ""));
    let events = fixture.transport.pump();
    assert!(events
        .iter()
        .any(|event| matches!(event, SourceEvent::Batch { bus, .. } if bus == &fixture.remote)));
    fixture.domain.fence_links(&mut fixture.transport);
    let replies = fixture.flush_local();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].reply_serial, Some(51));
    assert_eq!(replies[0].kind, MessageKind::Error);
    assert!(fixture.domain.links.is_empty());
    // A late reply cannot enter any replacement connection's serial map.
    let mut late = Message::reply_to(&forwarded, vec![]);
    late.sender = Some(TARGET.into());
    fixture.target.send_from_peer(late).unwrap();
    assert!(fixture.target.flush().is_err() || fixture.target.is_closed());
    fixture.domain.fence_links(&mut fixture.transport);
    assert!(fixture.flush_local().is_empty());
}

#[test]
fn local_sender_loss_fences_same_batch_calls_and_other_domain_calls_are_left_unhandled() {
    let mut fixture = Fixture::new(vec![route()]);
    fixture.call(activate(&route(), 61));
    fixture.flush_remote();
    let unrelated = Message::call(
        LOCAL_HOST,
        "/org/example/Media",
        "org.example.Media",
        "Pause",
    );
    fixture.source_batch(
        vec![unrelated, activate(&route(), 62)],
        vec![discovery::OwnerEvent {
            name: CALLER.into(),
            previous: CALLER.into(),
            current: String::new(),
        }],
    );
    assert!(fixture.domain.links.is_empty());
    let replies = fixture.flush_local();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].reply_serial, Some(61));
    assert!(fixture.target.receive().is_err());
}

#[test]
fn source_removal_closes_native_conversations_and_never_reattaches_a_replaced_bus() {
    let mut fixture = Fixture::new(vec![route()]);
    fixture.call(activate(&route(), 71));
    fixture.flush_remote();
    fixture.registry.release_bus(&fixture.local);
    let events = fixture.transport.reconcile(&fixture.registry).unwrap();
    for event in events {
        fixture
            .domain
            .source_event(&event, &mut fixture.registry, &mut fixture.transport)
            .unwrap();
    }
    assert!(fixture.domain.links.is_empty());
    assert!(!fixture.domain.registrations.contains_key(&fixture.local));
    assert!(fixture.target.receive().is_err());
    assert!(fixture.local_wire.receive().is_err());
    assert_eq!(fixture.transport.poll_entries().len(), 1);
    fs::remove_file(&fixture.local.socket.path).unwrap();
    let _replacement = UnixListener::bind(&fixture.local.socket.path).unwrap();
    assert!(!fixture.local.socket.is_current());
    assert!(fixture
        .transport
        .with_source(&fixture.local, |_| Ok(()))
        .is_err());
}

#[test]
fn withdrawn_proxy_calls_get_unavailable_while_other_common_source_routes_stay_unhandled() {
    let mut fixture = Fixture::new(vec![route()]);
    let registration = fixture
        .domain
        .registrations
        .get_mut(&fixture.local)
        .unwrap();
    registration.advertised.remove(SERVICE);
    registration.withdrawn.insert(SERVICE.into());
    let mut captured = activate(&route(), 81);
    captured.destination = Some(LOCAL_HOST.into());
    fixture.call(captured);
    let replies = fixture.flush_local();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].reply_serial, Some(81));
    assert_eq!(
        replies[0].error_name.as_deref(),
        Some("org.freedesktop.DBus.Error.ServiceUnknown")
    );
    assert!(fixture.flush_remote().is_empty());
    let mut unrelated = activate(&route(), 82);
    unrelated.destination = Some(LOCAL_HOST.into());
    unrelated.path = Some("/org/example/Media".into());
    unrelated.interface = Some("org.example.Media".into());
    fixture.call(unrelated);
    assert!(fixture.flush_local().is_empty());
}

#[test]
fn native_setup_waits_in_the_host_pool_and_delivers_only_after_captured_completion() {
    let mut fixture = Fixture::new(vec![route()]);
    fixture.domain.links.clear();
    fixture.call(activate(&route(), 91));
    assert!(fixture.domain.poll_entries().is_empty());
    assert!(fixture.domain.take_setups_up_to(0).is_empty());
    let setup = fixture.domain.take_setups_up_to(1).pop().unwrap();
    assert!(fixture.domain.take_setups().is_empty());
    let (remote, target) = pair();
    fixture.target = target;
    fixture.complete(setup, remote);
    let forwarded = fixture.flush_remote();
    assert_eq!(forwarded.len(), 1);
    assert_eq!(forwarded[0].destination.as_deref(), Some(TARGET));
    assert_eq!(fixture.domain.poll_entries().len(), 1);
    assert!(fixture.domain.pending.is_empty());
}

#[test]
fn cancelled_native_setup_fails_pending_once_and_cannot_deliver_to_a_replacement_owner() {
    let mut fixture = Fixture::new(vec![route()]);
    fixture.domain.links.clear();
    fixture.call(activate(&route(), 101));
    let setup = fixture.domain.take_setups().pop().unwrap();
    let cancel = setup.cancel_handle();
    send_peer(&mut fixture.remote_wire, name_change(TARGET, TARGET, ""));
    fixture.transport.pump();
    fixture.domain.fence_links(&mut fixture.transport);
    assert!(cancel.is_cancelled());
    assert_eq!(fixture.flush_local()[0].reply_serial, Some(101));
    let (remote, mut target) = pair();
    fixture.complete(setup, remote);
    assert!(target.receive().is_err());
    assert!(fixture.domain.links.is_empty());
    assert!(fixture.domain.pending.is_empty());
    assert!(fixture.flush_local().is_empty());
}

#[test]
fn a_new_sender_waits_for_the_common_pid_cache_without_blocking_or_reselecting_its_recipient() {
    let mut fixture = Fixture::new(vec![route()]);
    let mut request = activate(&route(), 111);
    request.sender = Some(":caller.2".into());
    fixture.source_batch(
        vec![request],
        vec![discovery::OwnerEvent {
            name: ":caller.2".into(),
            previous: String::new(),
            current: ":caller.2".into(),
        }],
    );
    assert_eq!(fixture.domain.waiting.len(), 1);
    assert!(fixture.domain.take_setups().is_empty());
    let query = fixture.flush_local().pop().unwrap();
    assert_eq!(query.member.as_deref(), Some("GetConnectionUnixProcessID"));
    fixture.source_batch(
        vec![daemon_reply(
            &query,
            vec![Value::Uint32(std::process::id())],
        )],
        vec![],
    );
    assert!(fixture.domain.waiting.is_empty());
    let setup = fixture.domain.take_setups().pop().unwrap();
    assert_eq!(setup.key.sender, ":caller.2");
    assert_eq!(setup.recipient.owner, TARGET);
    assert_eq!(setup.recipient.bus, fixture.remote);
}

#[test]
fn native_readiness_waits_for_name_ack_and_deregistration_releases_a_pending_acquisition() {
    let mut fixture = Fixture::new(vec![route()]);
    fixture.domain.links.clear();
    // Make the local service genuinely absent through the same subscribed
    // source event used by production, then observe its async RequestName.
    fixture.drop_local_service();
    assert!(!fixture.domain.ready(LeaseId(1)));
    let request = fixture.flush_local().pop().unwrap();
    assert_eq!(request.member.as_deref(), Some("RequestName"));
    assert_eq!(
        request.body,
        vec![Value::Str(SERVICE.into()), Value::Uint32(4)]
    );
    fixture.source_batch(
        vec![daemon_reply(&request, vec![Value::Uint32(1)])],
        vec![discovery::OwnerEvent {
            name: SERVICE.into(),
            previous: String::new(),
            current: LOCAL_HOST.into(),
        }],
    );
    assert!(fixture.domain.ready(LeaseId(1)));
    assert!(fixture.domain.registrations[&fixture.local]
        .advertised
        .contains(SERVICE));
    fixture.drop_local_service();
    let request = fixture.flush_local().pop().unwrap();
    assert_eq!(request.member.as_deref(), Some("RequestName"));
    fixture
        .domain
        .deregister(LeaseId(1), &mut fixture.transport)
        .unwrap();
    let release = fixture.flush_local().pop().unwrap();
    assert_eq!(release.member.as_deref(), Some("ReleaseName"));
    assert!(release.serial > request.serial);
}

/// A launch whose holder never registered it for cooperation, as a sandboxed
/// application's holder never does, is not the host's to advertise on: while
/// the cooperating launches' routes are advertised, its bus is sent nothing.
#[test]
fn a_launch_registered_without_a_registry_receives_no_advertised_names() {
    let mut fixture = Fixture::new(vec![route()]);
    fixture.domain.links.clear();
    let directory = tempfile::tempdir().unwrap();
    let (sandboxed, _listener) = peer_bus(directory.path(), "sandboxed", "c");
    let (mut connection, mut wire) = pair();
    connection.unique_name = ":host.sandboxed".into();
    fixture
        .transport
        .insert_test_source(sandboxed.clone(), connection, BTreeMap::new());
    // The local launch's own owner goes, so the host advertises the remote
    // launch's route on the local bus.
    fixture.drop_local_service();
    let request = fixture.flush_local().pop().unwrap();
    assert_eq!(request.member.as_deref(), Some("RequestName"));
    assert!(!fixture.domain.registrations.contains_key(&sandboxed));
    fixture
        .transport
        .with_source(&sandboxed, |source| source.flush())
        .unwrap();
    assert!(wire.receive().unwrap().is_empty());
}

#[test]
fn a_refused_native_alias_ack_never_becomes_a_positive_ready() {
    let mut fixture = Fixture::new(vec![route()]);
    fixture.domain.links.clear();
    fixture.drop_local_service();
    let request = fixture.flush_local().pop().unwrap();
    let reply = daemon_error(
        &request,
        "org.freedesktop.DBus.Error.AccessDenied",
        "fixture refusal",
    );
    assert!(fixture
        .domain
        .name_replies(&fixture.local, &[reply], &fixture.transport)
        .is_err());
    assert!(!fixture.domain.ready(LeaseId(1)));
}

const ENGINE: &str = "org.example.Engine";
const ENGINE_PATH: &str = "/org/example/engine";
const CONTEXTS: &str = "/org/example/context";
const CONTEXT_INTERFACE: &str = "org.example.Context";

fn plain(member: &str, input: &str, output: &str) -> NativeMethod {
    NativeMethod {
        member: member.into(),
        input_signature: input.into(),
        output_signature: output.into(),
        fd_policy: FdPolicy::None,
        reverse_callback: None,
        returned_object: None,
    }
}

/// An engine that creates one context object per caller, as an input method
/// does, and is provided only by the launch of `input-method`.
fn engine_route() -> NativeRoute {
    let mut create = plain("CreateContext", "a(ss)", "oay");
    create.returned_object = Some(ReturnedObject {
        argument_index: 0,
        path_prefix: CONTEXTS.into(),
        interfaces: vec![NativeInterface {
            name: CONTEXT_INTERFACE.into(),
            methods: vec![plain("ProcessKey", "u", "b"), plain("Destroy", "", "")],
        }],
        signals: vec![NativeSignal {
            interface: CONTEXT_INTERFACE.into(),
            member: "Commit".into(),
            signature: "s".into(),
        }],
        destructor: Some("Destroy".into()),
    });
    NativeRoute {
        service: ENGINE.into(),
        object_path: ENGINE_PATH.into(),
        profile_key: ENGINE.into(),
        interfaces: vec![NativeInterface {
            name: ENGINE.into(),
            methods: vec![create],
        }],
        provider: Some("input-method".into()),
    }
}

fn create_context(serial: u32) -> Message {
    let mut message =
        Message::call(ENGINE, ENGINE_PATH, ENGINE, "CreateContext").with_body(vec![Value::Array {
            element: "(ss)".into(),
            items: vec![],
        }]);
    message.sender = Some(CALLER.into());
    message.serial = serial;
    message
}

fn on_context(path: &str, member: &str, body: Vec<Value>, serial: u32) -> Message {
    let mut message = Message::call(ENGINE, path, CONTEXT_INTERFACE, member).with_body(body);
    message.sender = Some(CALLER.into());
    message.serial = serial;
    message
}

fn from_engine(mut message: Message, fixture: &mut Fixture) {
    message.sender = Some(TARGET.into());
    send_peer(&mut fixture.target, message);
    fixture.domain.turn_remote(&mut fixture.transport).unwrap();
}

fn commit(path: &str, signature_text: Value) -> Message {
    Message::signal(path, CONTEXT_INTERFACE, "Commit").with_body(vec![signature_text])
}

/// A service that receives what people type is provided only by the launch
/// the broker found to be its declared application. Another launch owning
/// the same name on its own bus is never chosen, so it is never advertised.
#[test]
fn a_restricted_route_is_provided_only_by_its_declared_application() {
    let fixture = Fixture::launched(vec![engine_route()], "terminal", "editor");
    assert!(fixture.recipient(&engine_route()).is_none());
    let fixture = Fixture::launched(vec![engine_route()], "terminal", "input-method");
    assert_eq!(fixture.recipient(&engine_route()).unwrap().owner, TARGET);
    // An unrestricted route still takes whichever declaring launch owns it.
    let fixture = Fixture::launched(vec![route()], "terminal", "editor");
    assert!(fixture.recipient(&route()).is_some());
}

#[test]
fn returned_objects_carry_calls_and_signals_for_their_caller_alone() {
    let mut fixture = Fixture::launched(vec![engine_route()], "terminal", "input-method");
    fixture.call(create_context(61));
    let sent = fixture.flush_remote();
    // The connection subscribes to the objects' signals before it creates
    // one, so even a broadcast commit cannot race the reply.
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].member.as_deref(), Some("AddMatch"));
    assert_eq!(
        sent[0].body,
        vec![Value::Str(format!(
            "type='signal',sender='{TARGET}',path_namespace='{CONTEXTS}'"
        ))]
    );
    assert_eq!(sent[1].member.as_deref(), Some("CreateContext"));
    let context = format!("{CONTEXTS}/1");
    from_engine(
        Message::reply_to(
            &sent[1],
            vec![
                Value::ObjectPath(context.clone()),
                Value::Array {
                    element: "y".into(),
                    items: vec![],
                },
            ],
        ),
        &mut fixture,
    );
    let replies = fixture.flush_local();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].reply_serial, Some(61));
    assert_eq!(replies[0].kind, MessageKind::MethodReturn);

    fixture.call(on_context(
        &context,
        "ProcessKey",
        vec![Value::Uint32(38)],
        62,
    ));
    let key = fixture.flush_remote().pop().unwrap();
    assert_eq!(key.path.as_deref(), Some(context.as_str()));
    assert_eq!(key.destination.as_deref(), Some(TARGET));
    from_engine(
        Message::reply_to(&key, vec![Value::Bool(true)]),
        &mut fixture,
    );
    from_engine(commit(&context, Value::Str("你好".into())), &mut fixture);
    // Neither a context this caller does not hold, nor an undeclared signal
    // or signature on its own, reaches it.
    from_engine(
        commit(&format!("{CONTEXTS}/2"), Value::Str("x".into())),
        &mut fixture,
    );
    from_engine(commit(&context, Value::Uint32(1)), &mut fixture);
    from_engine(
        Message::signal(&context, CONTEXT_INTERFACE, "Unlisted").with_body(vec![]),
        &mut fixture,
    );
    let delivered = fixture.flush_local();
    assert_eq!(delivered.len(), 2);
    assert_eq!(delivered[0].reply_serial, Some(62));
    assert_eq!(delivered[0].body, vec![Value::Bool(true)]);
    assert_eq!(delivered[1].kind, MessageKind::Signal);
    assert_eq!(delivered[1].member.as_deref(), Some("Commit"));
    assert_eq!(delivered[1].path.as_deref(), Some(context.as_str()));
    assert_eq!(delivered[1].destination.as_deref(), Some(CALLER));
    assert_eq!(delivered[1].body, vec![Value::Str("你好".into())]);

    for path in [format!("{CONTEXTS}/2"), ENGINE_PATH.to_owned()] {
        fixture.call(on_context(&path, "ProcessKey", vec![Value::Uint32(38)], 63));
        let refused = fixture.flush_local();
        assert_eq!(refused.len(), 1, "{path}");
        assert_eq!(refused[0].kind, MessageKind::Error);
        assert_eq!(refused[0].reply_serial, Some(63));
    }
    assert!(fixture.flush_remote().is_empty());

    fixture.call(on_context(&context, "Destroy", vec![], 64));
    let destroy = fixture.flush_remote().pop().unwrap();
    from_engine(Message::reply_to(&destroy, vec![]), &mut fixture);
    assert_eq!(fixture.flush_local()[0].reply_serial, Some(64));
    from_engine(commit(&context, Value::Str("late".into())), &mut fixture);
    assert!(fixture.flush_local().is_empty());
    fixture.call(on_context(
        &context,
        "ProcessKey",
        vec![Value::Uint32(38)],
        65,
    ));
    assert_eq!(fixture.flush_local()[0].kind, MessageKind::Error);
}

/// An engine naming an object outside its declared subtree gets no object
/// admitted: its caller receives an error instead of an unusable path.
#[test]
fn an_undeclared_returned_object_is_refused_to_the_caller() {
    let mut fixture = Fixture::launched(vec![engine_route()], "terminal", "input-method");
    for (serial, path) in [
        (71, CONTEXTS.to_owned()),
        (72, "/org/example/other/1".to_owned()),
    ] {
        fixture.call(create_context(serial));
        let create = fixture.flush_remote().pop().unwrap();
        from_engine(
            Message::reply_to(
                &create,
                vec![
                    Value::ObjectPath(path),
                    Value::Array {
                        element: "y".into(),
                        items: vec![],
                    },
                ],
            ),
            &mut fixture,
        );
        let reply = fixture.flush_local().pop().unwrap();
        assert_eq!(reply.kind, MessageKind::Error);
        assert_eq!(reply.reply_serial, Some(serial));
    }
}
