//! Deterministic relay transitions. Real socket pairs exercise native message
//! and descriptor transport; no daemon, scheduling, sleeps or clocks decide
//! which calls and replies are accepted.

use super::test_support::{drain, name_change, pair, peer_bus, read_fd_string, send_peer, temp_fd};
use super::*;
use seeddesk_core::{
    application_cooperation::{
        CallbackMethod, FdPolicy, NativeInterface, NativeMethod, ReverseCallback,
    },
    dbus::{BUS_INTERFACE, BUS_PATH, BUS_SERVICE},
};
use std::{
    ffi::OsString,
    fs,
    os::unix::{fs::PermissionsExt, net::UnixListener},
};

const SERVICE: &str = "org.example.CooperatingEditor";
const PATH: &str = "/org/example/CooperatingEditor";
const INTERFACE: &str = "org.example.NativeApplication";
const CALLBACK: &str = "/org/example/CommandLine";
const CALLBACK_INTERFACE: &str = "org.example.CommandLine";

fn route() -> NativeRoute {
    NativeRoute {
        service: SERVICE.into(),
        object_path: PATH.into(),
        profile_key: "exact-default-profile".into(),
        interfaces: vec![NativeInterface {
            name: INTERFACE.into(),
            methods: vec![
                NativeMethod {
                    member: "CommandLine".into(),
                    input_signature: "oaaya{sv}".into(),
                    output_signature: "i".into(),
                    fd_policy: FdPolicy::Stdin,
                    reverse_callback: Some(ReverseCallback {
                        argument_index: 0,
                        object_path: CALLBACK.into(),
                        interface: CALLBACK_INTERFACE.into(),
                        methods: vec![
                            CallbackMethod {
                                member: "Print".into(),
                                input_signature: "s".into(),
                                output_signature: String::new(),
                            },
                            CallbackMethod {
                                member: "PrintError".into(),
                                input_signature: "s".into(),
                                output_signature: String::new(),
                            },
                        ],
                    }),
                    returned_object: None,
                },
                NativeMethod {
                    member: "Activate".into(),
                    input_signature: "a{sv}".into(),
                    output_signature: String::new(),
                    fd_policy: FdPolicy::None,
                    reverse_callback: None,
                    returned_object: None,
                },
            ],
        }],
        provider: None,
    }
}

fn command(sender: &str, serial: u32) -> Message {
    let mut message = Message::call(SERVICE, PATH, INTERFACE, "CommandLine").with_body(vec![
        Value::ObjectPath(CALLBACK.into()),
        Value::Array {
            element: "ay".into(),
            items: vec![Value::Array {
                element: "y".into(),
                items: b"--quit\0".iter().copied().map(Value::Byte).collect(),
            }],
        },
        Value::Array {
            element: "{sv}".into(),
            items: vec![],
        },
    ]);
    message.sender = Some(sender.into());
    message.serial = serial;
    message
}

fn callback(serial: u32, member: &str) -> Message {
    let mut message = Message::call(":relay.remote", CALLBACK, CALLBACK_INTERFACE, member)
        .with_body(vec![Value::Str("native output\n".into())]);
    message.sender = Some(":recipient.1".into());
    message.serial = serial;
    message
}

fn reply_from(sender: &str, request: &Message, body: Vec<Value>) -> Message {
    let mut reply = Message::reply_to(request, body);
    reply.sender = Some(sender.into());
    reply
}

struct RelayBench {
    local: Bus,
    caller: Bus,
    remote: Bus,
    recipient: Bus,
    conversation: relay::Conversation,
}

impl RelayBench {
    #[track_caller]
    fn new() -> Self {
        let (local, caller) = pair();
        let (remote, recipient) = pair();
        Self {
            local,
            caller,
            remote,
            recipient,
            conversation: relay::Conversation::new(
                ":caller.1".into(),
                ":recipient.1".into(),
                route(),
            ),
        }
    }

    #[track_caller]
    fn forward(&mut self, request: Message) {
        self.conversation
            .forward(&mut self.local, &mut self.remote, request)
            .unwrap();
    }

    #[track_caller]
    fn receive_remote(&mut self, message: Message) {
        self.conversation
            .receive_remote(&mut self.local, &mut self.remote, message)
            .unwrap();
    }

    #[track_caller]
    fn drain_local(&mut self) -> Vec<Message> {
        drain(&mut self.local, &mut self.caller)
    }

    #[track_caller]
    fn drain_remote(&mut self) -> Vec<Message> {
        drain(&mut self.remote, &mut self.recipient)
    }
}

#[test]
fn command_stdin_and_reverse_output_keep_native_fds_and_both_serial_spaces() {
    let mut bench = RelayBench::new();
    let mut request = command(":caller.1", 42);
    request
        .attach_unix_fd(temp_fd(b"stdin stays native"))
        .unwrap();
    bench.forward(request);
    let forwarded = bench.drain_remote().pop().unwrap();
    assert_eq!(forwarded.destination.as_deref(), Some(":recipient.1"));
    assert!(forwarded.sender.is_none());
    assert_eq!(forwarded.unix_fd_count(), 1);
    assert_eq!(
        read_fd_string(forwarded.unix_fd(0).unwrap()),
        "stdin stays native"
    );
    assert_eq!(relay::signature(&forwarded), "oaaya{sv}");

    bench.receive_remote(callback(19, "Print"));
    let reverse = bench.drain_local().pop().unwrap();
    assert_eq!(reverse.destination.as_deref(), Some(":caller.1"));
    assert_eq!(reverse.path.as_deref(), Some(CALLBACK));
    assert_eq!(reverse.body, vec![Value::Str("native output\n".into())]);
    assert!(bench
        .conversation
        .owns_reverse_reply(&Message::reply_to(&reverse, vec![])));
    bench
        .conversation
        .reverse_reply(&mut bench.remote, reply_from(":caller.1", &reverse, vec![]))
        .unwrap();
    let reply = bench.drain_remote().pop().unwrap();
    assert_eq!(reply.reply_serial, Some(19));
    assert_eq!(reply.destination.as_deref(), Some(":recipient.1"));

    bench.receive_remote(reply_from(
        ":recipient.1",
        &forwarded,
        vec![Value::Int32(7)],
    ));
    let reply = bench.drain_local().pop().unwrap();
    assert_eq!(reply.reply_serial, Some(42));
    assert_eq!(reply.body, vec![Value::Int32(7)]);
    assert_eq!(reply.destination.as_deref(), Some(":caller.1"));
}

#[test]
fn methods_signatures_paths_and_fd_tables_are_exact_not_prefix_grants() {
    let mut bench = RelayBench::new();
    let mut invalid = Vec::new();
    let mut request = command(":caller.1", 1);
    request.path = Some(format!("{PATH}/child"));
    invalid.push(request);
    let mut request = command(":caller.1", 2);
    request.interface = Some(format!("{INTERFACE}.Other"));
    invalid.push(request);
    let mut request = command(":caller.1", 3);
    request.member = Some("NotDeclared".into());
    invalid.push(request);
    let mut request = command(":caller.1", 4);
    request.body.push(Value::Str("extra".into()));
    invalid.push(request);
    let mut request = command(":caller.1", 5);
    request.body[0] = Value::ObjectPath(format!("{CALLBACK}/other"));
    invalid.push(request);
    let mut request = command(":caller.1", 6);
    for _ in 0..2 {
        request.attach_unix_fd(temp_fd(b"")).unwrap();
    }
    invalid.push(request);
    let mut request =
        Message::call(SERVICE, PATH, INTERFACE, "Activate").with_body(vec![Value::Array {
            element: "{sv}".into(),
            items: vec![],
        }]);
    request.sender = Some(":caller.1".into());
    request.serial = 7;
    request.attach_unix_fd(temp_fd(b"")).unwrap();
    invalid.push(request);
    for request in invalid {
        let serial = request.serial;
        bench.forward(request);
        let error = bench.drain_local().pop().unwrap();
        assert_eq!(error.kind, MessageKind::Error);
        assert_eq!(error.reply_serial, Some(serial));
        assert!(bench.drain_remote().is_empty());
    }
}

#[test]
fn callbacks_require_an_active_captured_path_owner_method_and_signature() {
    let mut bench = RelayBench::new();
    bench.receive_remote(callback(1, "Print"));
    assert_eq!(bench.drain_remote().pop().unwrap().kind, MessageKind::Error);
    bench.forward(command(":caller.1", 22));
    let forwarded = bench.drain_remote().pop().unwrap();
    let mut invalid = Vec::new();
    let mut request = callback(2, "Print");
    request.sender = Some(":replacement.1".into());
    invalid.push(request);
    let mut request = callback(3, "Print");
    request.path = Some("/other".into());
    invalid.push(request);
    let mut request = callback(4, "Print");
    request.interface = Some("org.example.Other".into());
    invalid.push(request);
    invalid.push(callback(5, "NotDeclared"));
    let mut request = callback(6, "Print");
    request.body = vec![Value::Uint32(1)];
    invalid.push(request);
    let mut request = callback(7, "Print");
    request.attach_unix_fd(temp_fd(b"")).unwrap();
    invalid.push(request);
    for request in invalid {
        bench.receive_remote(request);
        assert_eq!(bench.drain_remote().pop().unwrap().kind, MessageKind::Error);
        assert!(bench.drain_local().is_empty());
    }
    bench.receive_remote(reply_from(
        ":recipient.1",
        &forwarded,
        vec![Value::Int32(0)],
    ));
    bench.drain_local();
    bench.receive_remote(callback(8, "PrintError"));
    assert_eq!(bench.drain_remote().pop().unwrap().kind, MessageKind::Error);
}

#[test]
fn owner_retirement_fails_inflight_once_and_never_adopts_a_replacement_reply() {
    let mut bench = RelayBench::new();
    bench.forward(command(":caller.1", 53));
    let forwarded = bench.drain_remote().pop().unwrap();
    bench.receive_remote(reply_from(
        ":replacement.1",
        &forwarded,
        vec![Value::Int32(0)],
    ));
    assert!(bench.drain_local().is_empty());
    bench.conversation.retire(&mut bench.local).unwrap();
    let error = bench.drain_local().pop().unwrap();
    assert_eq!(error.reply_serial, Some(53));
    assert_eq!(
        error.error_name.as_deref(),
        Some("org.freedesktop.DBus.Error.Disconnected")
    );
    bench.conversation.retire(&mut bench.local).unwrap();
    bench.receive_remote(reply_from(
        ":recipient.1",
        &forwarded,
        vec![Value::Int32(0)],
    ));
    assert!(bench.drain_local().is_empty());
}

#[test]
fn sender_pairs_have_independent_callback_and_reply_serial_mappings() {
    let (mut local, mut caller) = pair();
    let (mut remote_a, mut recipient_a) = pair();
    let (mut remote_b, mut recipient_b) = pair();
    let mut a = relay::Conversation::new(":caller.a".into(), ":recipient.1".into(), route());
    let mut b = relay::Conversation::new(":caller.b".into(), ":recipient.1".into(), route());
    a.forward(&mut local, &mut remote_a, command(":caller.a", 10))
        .unwrap();
    b.forward(&mut local, &mut remote_b, command(":caller.b", 10))
        .unwrap();
    drain(&mut remote_a, &mut recipient_a);
    drain(&mut remote_b, &mut recipient_b);
    a.receive_remote(&mut local, &mut remote_a, callback(12, "Print"))
        .unwrap();
    b.receive_remote(&mut local, &mut remote_b, callback(12, "PrintError"))
        .unwrap();
    let messages = drain(&mut local, &mut caller);
    assert_eq!(messages.len(), 2);
    assert_ne!(messages[0].serial, messages[1].serial);
    assert!(a.owns_reverse_reply(&Message::reply_to(&messages[0], vec![])));
    assert!(!b.owns_reverse_reply(&Message::reply_to(&messages[0], vec![])));
    assert!(!a.owns_reverse_reply(&Message::reply_to(&messages[1], vec![])));
    assert!(b.owns_reverse_reply(&Message::reply_to(&messages[1], vec![])));
    a.reverse_reply(&mut remote_a, reply_from(":caller.b", &messages[0], vec![]))
        .unwrap();
    assert!(drain(&mut remote_a, &mut recipient_a).is_empty());
    a.reverse_reply(&mut remote_a, reply_from(":caller.a", &messages[0], vec![]))
        .unwrap();
    assert_eq!(
        drain(&mut remote_a, &mut recipient_a)
            .pop()
            .unwrap()
            .reply_serial,
        Some(12)
    );
}

#[test]
fn both_reply_directions_refuse_wrong_signatures_and_descriptors() {
    let mut bench = RelayBench::new();
    bench.forward(command(":caller.1", 11));
    let forwarded = bench.drain_remote().pop().unwrap();
    bench.receive_remote(callback(21, "Print"));
    let reverse = bench.drain_local().pop().unwrap();
    bench
        .conversation
        .reverse_reply(
            &mut bench.remote,
            reply_from(":caller.1", &reverse, vec![Value::Str("unexpected".into())]),
        )
        .unwrap();
    let error = bench.drain_remote().pop().unwrap();
    assert_eq!(error.kind, MessageKind::Error);
    assert_eq!(error.reply_serial, Some(21));
    let mut wrong = reply_from(":recipient.1", &forwarded, vec![Value::Int32(0)]);
    wrong.attach_unix_fd(temp_fd(b"")).unwrap();
    bench.receive_remote(wrong);
    let error = bench.drain_local().pop().unwrap();
    assert_eq!(error.kind, MessageKind::Error);
    assert_eq!(error.reply_serial, Some(11));
    assert_eq!(error.unix_fd_count(), 0);
    bench.conversation.retire(&mut bench.local).unwrap();
    assert!(bench.drain_local().is_empty());
}

#[test]
fn no_reply_calls_leave_no_pending_native_or_reverse_work() {
    let mut bench = RelayBench::new();
    bench.forward(command(":caller.1", 91).without_reply());
    assert!(!bench.drain_remote().pop().unwrap().expects_reply());
    bench.receive_remote(callback(3, "Print").without_reply());
    assert!(bench.drain_local().is_empty());
    assert!(bench.drain_remote().is_empty());
    bench.conversation.retire(&mut bench.local).unwrap();
    assert!(bench.drain_local().is_empty());
}

#[test]
fn discovery_pins_socket_incarnation_birth_and_authenticated_owner_loss() {
    assert!(!discovery::eligible_owner(true, None, ":app.1"));
    assert!(!discovery::eligible_owner(
        true,
        Some(":relay.1"),
        ":relay.1"
    ));
    assert!(discovery::eligible_owner(true, Some(":relay.1"), ":app.1"));
    assert!(discovery::eligible_owner(false, None, ":app.1"));
    let directory = tempfile::tempdir().unwrap();
    let own_path = directory.path().join("own");
    let _own = UnixListener::bind(&own_path).unwrap();
    let watch = DirectoryWatch::new(directory.path(), &own_path).unwrap();
    let path = directory.path().join("peer");
    let first = UnixListener::bind(&path).unwrap();
    let socket = SocketIdentity::read(&path).unwrap();
    assert_eq!(watch.snapshot().unwrap(), vec![socket.clone()]);
    assert!(watch
        .changes()
        .unwrap()
        .contains(&SocketEvent::Present(socket.clone())));
    socket.publish_hint().unwrap();
    assert_eq!(SocketIdentity::read(&path).unwrap(), socket);
    assert!(watch
        .changes()
        .unwrap()
        .contains(&SocketEvent::Present(socket.clone())));
    fs::remove_file(&path).unwrap();
    let _replacement = UnixListener::bind(&path).unwrap();
    assert!(!socket.is_current());
    assert_ne!(SocketIdentity::read(&path).unwrap(), socket);
    watch.changes().unwrap();
    assert!(socket.publish_hint().is_err());
    assert!(
        watch.changes().unwrap().is_empty(),
        "a stale pin must not touch its replacement"
    );
    drop(first);
    let birth = ProcessBirth::parse(
        17,
        b"17 (name with ) brackets) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 98765 20",
    )
    .unwrap();
    assert_eq!(
        birth,
        ProcessBirth {
            pid: 17,
            start_ticks: 98765
        }
    );
    assert!(ProcessBirth::parse(18, b"17 (other) S 1 2").is_err());
    let recipient = Recipient {
        bus: discovery::PeerIdentity {
            socket,
            guid: "a".repeat(32),
        },
        service: SERVICE.into(),
        owner: ":recipient.1".into(),
        process: birth,
    };
    let mut event = Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
        Value::Str(SERVICE.into()),
        Value::Str(":recipient.1".into()),
        Value::Str(":replacement.1".into()),
    ]);
    assert!(discovery::owner_event(&event).is_none());
    event.sender = Some(BUS_SERVICE.into());
    assert!(recipient.lost_by(&discovery::owner_event(&event).unwrap()));
    event.body = vec![
        Value::Str(":recipient.1".into()),
        Value::Str(":recipient.1".into()),
        Value::Str(String::new()),
    ];
    assert!(recipient.lost_by(&discovery::owner_event(&event).unwrap()));
    event.body[0] = Value::Str(":unrelated.1".into());
    assert!(!recipient.lost_by(&discovery::owner_event(&event).unwrap()));
}

#[test]
fn holder_options_preserve_separate_intent_and_registry_is_read_once_and_immutable() {
    let arguments = [
        OsString::from("--cooperation-registry=/run/example/registry.json"),
        OsString::from("--cooperation=disabled"),
        OsString::from("--"),
        OsString::from("/bin/true"),
    ];
    let parsed = crate::holder_arguments(&arguments).unwrap();
    assert_eq!(
        parsed.cooperation_registry,
        Some(std::ffi::OsStr::new("/run/example/registry.json"))
    );
    assert!(parsed.cooperation_disabled);
    for options in [
        vec!["--cooperation-registry="],
        vec!["--cooperation-registry=relative"],
        vec!["--cooperation=enabled"],
        vec!["--cooperation=disabled", "--cooperation=disabled"],
        vec!["--cooperation-registry=/one", "--cooperation-registry=/two"],
    ] {
        let arguments = options
            .into_iter()
            .chain(["--", "/bin/true"])
            .map(OsString::from)
            .collect::<Vec<_>>();
        assert!(crate::holder_arguments(&arguments).is_err());
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("registry.json");
    let registry = CooperationRegistry {
        native_routes: vec![route()],
        ..Default::default()
    };
    seeddesk_atomic_file::write(&path, serde_json::to_vec(&registry).unwrap()).unwrap();
    assert!(load_registry(Some(&path)).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let captured = load_registry(Some(&path)).unwrap().unwrap();
    assert_eq!(
        load_for_launch(None, Some(&path), false).unwrap(),
        Some(registry.clone())
    );
    assert_eq!(
        load_for_launch(Some(&path), Some(Path::new("/absent")), false).unwrap(),
        Some(registry.clone())
    );
    assert!(load_for_launch(Some(Path::new("/absent")), Some(&path), false).is_err());
    assert!(load_for_launch(
        Some(Path::new("/absent")),
        Some(Path::new("relative")),
        true
    )
    .unwrap()
    .is_none());
    fs::remove_file(&path).unwrap();
    seeddesk_atomic_file::write(&path, b"invalid replacement").unwrap();
    assert_eq!(captured, registry);
    assert!(load_registry(Some(&path)).is_err());
    let link = directory.path().join("link");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(load_registry(Some(&link)).is_err());
    assert!(load_registry(Some(directory.path())).is_err());
}

#[test]
fn worker_drop_joins_the_real_idle_loop_and_ends_fork_retained_sockets() {
    let directory = tempfile::tempdir().unwrap();
    let own_socket = directory.path().join("own");
    let _listener = UnixListener::bind(&own_socket).unwrap();
    let (local, mut peer) = pair();
    // A duplicated open-file description models a descriptor inherited by a
    // concurrent fork. Ordinary close would leave peer connected indefinitely.
    // SAFETY: local owns the descriptor throughout the duplication.
    let duplicate = unsafe { std::os::fd::BorrowedFd::borrow_raw(local.fd()) }
        .try_clone_to_owned()
        .unwrap();
    let engine = Engine {
        uid: 0,
        local,
        local_socket: SocketIdentity::read(&own_socket).unwrap(),
        watch: DirectoryWatch::new(directory.path(), &own_socket).unwrap(),
        routes: BTreeMap::new(),
        peers: BTreeMap::new(),
        advertised: BTreeSet::new(),
        local_owners: BTreeMap::new(),
        links: BTreeMap::new(),
    };
    let (stop, wake) = UnixStream::pair().unwrap();
    let wake = EndOnDrop::new(wake);
    let worker = Worker {
        stop: EndOnDrop::new(stop),
        thread: Some(thread::spawn(move || engine.run(&wake).unwrap())),
    };
    drop(worker);
    assert!(
        peer.receive().is_err(),
        "worker shutdown must end the actual bus socket before its retained duplicate is closed"
    );
    drop(duplicate);
}

#[test]
fn proxy_unique_destination_selects_only_one_exact_advertised_native_route() {
    let original = route();
    let mut other = route();
    other.service = "org.example.OtherProfile".into();
    other.profile_key = "other-profile".into();
    other.object_path = "/org/example/OtherProfile".into();
    let mut routes = BTreeMap::from([
        (original.service.clone(), original),
        (other.service.clone(), other),
    ]);
    let mut advertised = routes.keys().cloned().collect::<BTreeSet<_>>();
    let mut message = command(":caller.1", 1);
    message.destination = Some(":relay.local".into());
    let selected = select_route(&routes, &advertised, ":relay.local", &message).unwrap();
    assert_eq!(selected.service, SERVICE);
    let (mut local, mut caller) = pair();
    let (mut remote, mut recipient) = pair();
    let mut conversation =
        relay::Conversation::new(":caller.1".into(), ":recipient.1".into(), selected.clone());
    conversation
        .forward(&mut local, &mut remote, message.clone())
        .unwrap();
    assert_eq!(
        drain(&mut remote, &mut recipient)
            .pop()
            .unwrap()
            .destination
            .as_deref(),
        Some(":recipient.1")
    );
    assert!(drain(&mut local, &mut caller).is_empty());
    message.destination = Some(":unrelated.unique".into());
    assert!(select_route(&routes, &advertised, ":relay.local", &message).is_none());
    message.destination = Some(":relay.local".into());
    message.path = Some("/org/example/OtherProfile/child".into());
    assert!(select_route(&routes, &advertised, ":relay.local", &message).is_none());
    message.path = Some(PATH.into());
    advertised.remove(SERVICE);
    assert!(select_route(&routes, &advertised, ":relay.local", &message).is_none());
    advertised.insert(SERVICE.into());
    routes
        .get_mut("org.example.OtherProfile")
        .unwrap()
        .object_path = PATH.into();
    assert!(
        select_route(&routes, &advertised, ":relay.local", &message).is_none(),
        "a shared proxy unique name cannot resolve ambiguous declarations"
    );
    message.destination = Some(SERVICE.into());
    assert_eq!(
        select_route(&routes, &advertised, ":relay.local", &message)
            .unwrap()
            .profile_key,
        "exact-default-profile"
    );
    message.member = Some("Undeclared".into());
    assert!(select_route(&routes, &advertised, ":relay.local", &message).is_none());
}

#[test]
fn empty_peer_monitors_retire_and_only_real_native_transitions_publish_hints() {
    let directory = tempfile::tempdir().unwrap();
    let own_path = directory.path().join("own");
    let _own_listener = UnixListener::bind(&own_path).unwrap();
    let (peer_identity, _peer_listener) = peer_bus(directory.path(), "peer", "a");
    let peer_path = peer_identity.socket.path.clone();
    let observer =
        DirectoryWatch::new(directory.path(), &directory.path().join("observer")).unwrap();
    let (mut local, mut local_bus) = pair();
    local.unique_name = ":relay.local".into();
    let (monitor, mut peer_bus) = pair();
    let recipient = Recipient {
        bus: peer_identity.clone(),
        service: SERVICE.into(),
        owner: ":app.1".into(),
        process: ProcessBirth {
            pid: 17,
            start_ticks: 55,
        },
    };
    let peer = Peer {
        identity: peer_identity,
        connection: monitor,
        recipients: BTreeMap::from([(SERVICE.into(), recipient)]),
        services: BTreeSet::from([SERVICE.into()]),
        publication: Some(discovery::RELAY_SERVICE.into()),
    };
    let mut engine = Engine {
        uid: 0,
        local,
        local_socket: SocketIdentity::read(&own_path).unwrap(),
        watch: DirectoryWatch::new(directory.path(), &own_path).unwrap(),
        routes: BTreeMap::new(),
        peers: BTreeMap::from([(peer_path, peer)]),
        advertised: BTreeSet::new(),
        local_owners: BTreeMap::new(),
        links: BTreeMap::new(),
    };
    engine.turn().unwrap();
    assert_eq!(engine.peers.len(), 1);
    send_peer(&mut peer_bus, name_change(":app.1", ":app.1", ""));
    engine.turn().unwrap();
    assert!(engine.peers.is_empty());
    assert!(
        peer_bus.receive().is_err(),
        "the empty peer monitor must actually shut down"
    );
    engine.turn().unwrap();
    assert!(
        engine.peers.is_empty(),
        "an unchanged socket is never periodically re-probed"
    );

    engine.routes.insert(SERVICE.into(), route());
    send_peer(&mut local_bus, name_change(SERVICE, "", ":native.1"));
    engine.turn().unwrap();
    assert!(observer
        .changes()
        .unwrap()
        .contains(&SocketEvent::Present(engine.local_socket.clone())));
    send_peer(&mut local_bus, name_change(SERVICE, "", ":relay.local"));
    engine.turn().unwrap();
    assert!(
        observer.changes().unwrap().is_empty(),
        "a self-proxy transition must not produce discovery churn"
    );
    send_peer(&mut local_bus, name_change(SERVICE, ":native.1", ""));
    engine.turn().unwrap();
    assert!(observer
        .changes()
        .unwrap()
        .contains(&SocketEvent::Present(engine.local_socket.clone())));
}
