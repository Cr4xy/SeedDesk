use super::*;
use crate::dbus_endpoint::dictionary;
use crate::portal_dbus::contract_test_support::{
    assert_error_reply, assert_introspection, assert_properties_contract, assert_rejected_calls,
    ForeignInterface, PropertiesContract,
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Receipt {
    Add { id: String, title: String },
    Remove(String),
}

#[derive(Default)]
struct Recording {
    calls: Mutex<Vec<Receipt>>,
    routes: Mutex<Vec<Route>>,
    posted: Mutex<BTreeMap<String, String>>,
    results: Mutex<VecDeque<std::result::Result<(), BackendError>>>,
}

impl Backend for Recording {
    fn execute(
        &self,
        route: &Route,
        operation: Operation,
        cancellation: &Cancellation,
    ) -> std::result::Result<(), BackendError> {
        assert!(!cancellation.is_cancelled() && route.is_live());
        let receipt = match operation {
            Operation::Add(n) => Receipt::Add {
                id: n.id().into(),
                title: n.presentation().title().into(),
            },
            Operation::Remove(id) => Receipt::Remove(id),
        };
        self.calls.lock().unwrap().push(receipt.clone());
        self.routes.lock().unwrap().push(route.clone());
        let result = self.results.lock().unwrap().pop_front().unwrap_or(Ok(()));
        if result.is_ok() {
            match receipt {
                Receipt::Add { id, title } => {
                    self.posted.lock().unwrap().insert(id, title);
                }
                Receipt::Remove(id) => {
                    self.posted.lock().unwrap().remove(&id);
                }
            }
        }
        result
    }
}

fn fixture() -> (Service, Arc<Recording>) {
    let backend = Arc::new(Recording::default());
    (Service::with_controlled_backend(backend.clone()), backend)
}

fn caller() -> Caller {
    Caller {
        pid: 41,
        start_ticks: 123,
    }
}

fn call(member: &str, serial: u32, body: Vec<Value>) -> Message {
    crate::test_dbus::portal_call(":1.7", serial, INTERFACE, member, body)
}

fn add(serial: u32, id: &str) -> Message {
    call(
        "AddNotification",
        serial,
        vec![
            Value::Str(id.into()),
            dictionary([("title", Value::Str("Hello".into()))]),
        ],
    )
}

fn remove(serial: u32, id: &str) -> Message {
    call("RemoveNotification", serial, vec![Value::Str(id.into())])
}

fn admit(service: &mut Service, msg: &Message) {
    assert_eq!(
        service.handle_from(msg, Some(caller()), 0),
        Some(Vec::new())
    );
}

#[track_caller]
fn completion_wake_is_ready(service: &Service) -> bool {
    crate::test_dbus::poll_fd_readable(service.wake_fd().expect("completion wake descriptor"))
}

fn reject(svc: &mut Service, msg: &Message, id: Option<Caller>, fds: usize, err: &str) {
    assert_error_reply(&svc.handle_from(msg, id, fds).unwrap(), err);
}

#[test]
fn notification_properties_methods_identity_and_shape_contracts() {
    use crate::portal_dbus::PORTAL_PATH;
    let (mut service, backend) = fixture();
    let contract = PropertiesContract {
        unknown_properties: &["SupportedOptions"],
        malformed_error: Some(INVALID_ARGUMENT),
        foreign_interface: Some(ForeignInterface::Ignored),
        ..PropertiesContract::new(
            ":1.7",
            PORTAL_PATH,
            INTERFACE,
            &[("version", Value::Uint32(1))],
        )
    };
    assert_properties_contract(|m| service.handle_from(m, None, 0), &contract);
    let bad_var = crate::test_dbus::object_call(
        ":1.7",
        9,
        PORTAL_PATH,
        PROPERTIES_INTERFACE,
        "Get",
        vec![
            Value::Variant(Box::new(Value::Str(INTERFACE.into()))),
            Value::Str("version".into()),
        ],
    );
    reject(&mut service, &bad_var, None, 0, INVALID_ARGUMENT);
    let fd_get = crate::test_dbus::property_get(":1.7", 10, PORTAL_PATH, INTERFACE, "version");
    reject(&mut service, &fd_get, None, 1, INVALID_ARGUMENT);
    assert_introspection(INTROSPECTION, &[], &["Request", "SupportedOptions"], None);
    assert!(backend.calls.lock().unwrap().is_empty() && service.owners.is_empty());
    assert!(service.worker.is_none() && service.wait_duration().is_none());

    admit(&mut service, &add(11, "opaque/Δ"));
    assert!(service.poll().is_empty() && service.wait_duration().is_some() && service.run_next());
    let replies = service.poll();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].kind, MessageKind::MethodReturn);
    assert_eq!(replies[0].reply_serial, Some(11));
    assert_eq!(replies[0].destination.as_deref(), Some(":1.7"));
    assert!(replies[0].body.is_empty() && replies[0].path.is_none());
    assert!(service.wait_duration().is_none());
    admit(&mut service, &remove(12, "opaque/Δ"));
    assert!(service.run_next() && service.poll()[0].body.is_empty());
    assert_eq!(
        *backend.calls.lock().unwrap(),
        vec![
            Receipt::Add {
                id: "opaque/Δ".into(),
                title: "Hello".into()
            },
            Receipt::Remove("opaque/Δ".into())
        ]
    );
    let close = crate::portal_dbus::contract_test_support::close_call(
        ":1.7",
        "/org/freedesktop/portal/desktop/request/1_7/token",
        "org.freedesktop.portal.Request",
    );
    assert!(service.handle_from(&close, Some(caller()), 0).is_none());
    reject(
        &mut service,
        &call("ActionInvoked", 13, Vec::new()),
        Some(caller()),
        0,
        UNKNOWN_METHOD,
    );

    let (mut id_svc, id_back) = fixture();
    for msg in [add(1, "x"), remove(2, "x")] {
        for id in [
            None,
            Some(Caller {
                pid: 0,
                start_ticks: 2,
            }),
            Some(Caller {
                pid: 1,
                start_ticks: 0,
            }),
        ] {
            reject(&mut id_svc, &msg, id, 0, NOT_ALLOWED);
        }
        for sender in [
            None,
            Some("application.id".into()),
            Some(":single".into()),
            Some(":1..7".into()),
            Some(format!(":1.{}", "x".repeat(255))),
        ] {
            let mut inv = msg.clone();
            inv.sender = sender;
            reject(&mut id_svc, &inv, Some(caller()), 0, NOT_ALLOWED);
        }
    }
    assert!(id_svc.owners.is_empty());
    admit(&mut id_svc, &add(3, "x"));
    for birth in [
        Caller {
            pid: 42,
            ..caller()
        },
        Caller {
            start_ticks: 124,
            ..caller()
        },
    ] {
        reject(&mut id_svc, &remove(4, "x"), Some(birth), 0, NOT_ALLOWED);
    }
    assert!(id_svc.run_next());
    let routes = id_back.routes.lock().unwrap();
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].caller(), caller());
    assert_eq!(routes[0].sender(), ":1.7");
    assert_eq!(
        routes[0].service_instance(),
        "00000000000000000000000000000001"
    );

    let (mut shape_svc, shape_back) = fixture();
    let bad_bodies: Vec<Message> = vec![
        call("AddNotification", 1, vec![Value::Str("x".into())]),
        call(
            "AddNotification",
            2,
            vec![
                Value::Str("x".into()),
                dictionary(Vec::new()),
                dictionary(Vec::new()),
            ],
        ),
        call(
            "AddNotification",
            3,
            vec![Value::Str("x".into()), Value::strings(Vec::new())],
        ),
        call(
            "AddNotification",
            4,
            vec![
                Value::Str("x".into()),
                dictionary(vec![(
                    "ignored",
                    Value::Variant(Box::new(Value::UnixFd(0))),
                )]),
            ],
        ),
        call(
            "RemoveNotification",
            5,
            vec![
                Value::Str("x".into()),
                dictionary(vec![("handle_token", Value::Str("token".into()))]),
            ],
        ),
        call("RemoveNotification", 6, vec![Value::Uint32(4)]),
        add(0, "x"),
    ];
    assert_rejected_calls(
        |m| shape_svc.handle_from(m, Some(caller()), 0),
        bad_bodies.into_iter().map(|m| (m, INVALID_ARGUMENT)),
    );
    let mut attached = add(7, "x");
    let (fd, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
    attached.attach_unix_fd(fd.into()).unwrap();
    reject(
        &mut shape_svc,
        &attached,
        Some(caller()),
        1,
        INVALID_ARGUMENT,
    );
    reject(
        &mut shape_svc,
        &remove(8, "x"),
        Some(caller()),
        1,
        INVALID_ARGUMENT,
    );
    let mut signal = add(9, "x");
    signal.kind = MessageKind::Signal;
    assert!(shape_svc.handle_from(&signal, Some(caller()), 0).is_none());
    assert!(shape_back.calls.lock().unwrap().is_empty() && shape_svc.owners.is_empty());
    assert!(shape_svc.wait_duration().is_none());

    let (mut hdr_svc, hdr_back) = fixture();
    let mut large = add(77, "x");
    large.body[1] = dictionary(vec![
        ("title", Value::Str("Kept".into())),
        ("ignored", Value::Bytes(vec![42; 32 * 1024])),
    ]);
    admit(&mut hdr_svc, &large);
    drop(large);
    let work = hdr_svc.shared.lock().work.pop_front().unwrap();
    assert!(work.header.serial == 77 && work.header.expects_reply);
    let Operation::Add(ref n) = work.operation else {
        panic!("expected add")
    };
    assert_eq!(n.presentation().title(), "Kept");
    assert!(serde_json::to_vec(n).unwrap().len() < 1024);
    let answer = execute(hdr_back.as_ref(), work);
    assert_eq!(answer.header.serial, 77);
    hdr_svc.shared.complete(answer);
    let replies = hdr_svc.poll();
    assert_eq!(replies[0].reply_serial, Some(77));
    assert!(replies[0].body.is_empty() && replies[0].encode(1).is_ok());
}

#[test]
fn notification_serial_execution_errors_and_action_signal_contracts() {
    let (mut service, backend) = fixture();
    assert!(!completion_wake_is_ready(&service));
    for m in [
        add(1, "x").without_reply(),
        remove(2, "x").without_reply(),
        add(3, "x").without_reply(),
    ] {
        admit(&mut service, &m);
    }
    assert!(
        service.run_next()
            && completion_wake_is_ready(&service)
            && backend.posted.lock().unwrap().len() == 1
    );
    assert!(service.run_next() && backend.posted.lock().unwrap().is_empty());
    assert!(service.run_next() && !service.run_next());
    let hi = Receipt::Add {
        id: "x".into(),
        title: "Hello".into(),
    };
    assert_eq!(
        *backend.calls.lock().unwrap(),
        vec![hi.clone(), Receipt::Remove("x".into()), hi]
    );
    assert!(service.wait_duration().is_some() && service.poll().is_empty());
    assert!(service.wait_duration().is_none() && !completion_wake_is_ready(&service));

    let (mut err_svc, err_back) = fixture();
    err_back.results.lock().unwrap().extend([
        Err(BackendError::Denied),
        Err(BackendError::Failed),
        Ok(()),
    ]);
    let mut secret = add(1, "secret-id");
    secret.body[1] = dictionary(vec![("title", Value::Str("secret-title".into()))]);
    admit(&mut err_svc, &secret);
    admit(&mut err_svc, &remove(2, "secret-id"));
    admit(&mut err_svc, &add(3, "x"));
    for (err, text) in [
        (NOT_ALLOWED, "This application cannot send notifications."),
        (FAILED, "The notification operation failed."),
    ] {
        assert!(err_svc.run_next());
        let reply = err_svc.poll();
        assert_error_reply(&reply, err);
        assert_eq!(reply[0].body, vec![Value::Str(text.into())]);
    }
    assert!(err_svc.run_next() && err_svc.poll()[0].kind == MessageKind::MethodReturn);
    assert_eq!(err_back.posted.lock().unwrap().len(), 1);

    let (mut act_svc, _) = fixture();
    let mut m = add(1, "opaque/Δ");
    let target = Value::Struct(vec![
        Value::Int32(-7),
        Value::Array {
            element: "s".into(),
            items: Vec::new(),
        },
    ]);
    m.body[1] = dictionary(vec![
        ("default-action", Value::Str("open".into())),
        ("default-action-target", target.clone()),
    ]);
    let notification = parser::parse_add(&m, 0).unwrap();
    admit(&mut act_svc, &m);
    let route = act_svc.owners[":1.7"].clone();
    let action = notification.actions().default_action().unwrap();
    let sig = act_svc
        .emit_action(&route, notification.id(), action)
        .unwrap()
        .unwrap();
    assert_eq!(sig.kind, MessageKind::Signal);
    assert_eq!(sig.path.as_deref(), Some(parser::PATH));
    assert_eq!(sig.interface.as_deref(), Some(INTERFACE));
    assert_eq!(sig.member.as_deref(), Some("ActionInvoked"));
    assert_eq!(sig.destination.as_deref(), Some(":1.7"));
    let expected_body = vec![
        Value::Str("opaque/Δ".into()),
        Value::Str("open".into()),
        Value::Array {
            element: "v".into(),
            items: vec![Value::Variant(Box::new(target))],
        },
    ];
    assert_eq!(sig.body, expected_body);
    assert!(sig.encode(1).is_ok());

    m.body[1] = dictionary(vec![("default-action", Value::Str("open".into()))]);
    let no_target = parser::parse_add(&m, 0).unwrap();
    let sig = act_svc
        .emit_action(&route, "", no_target.actions().default_action().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(
        sig.body[2],
        Value::Array {
            element: "v".into(),
            items: Vec::new()
        }
    );
    assert!(act_svc
        .emit_action(&route, &"x".repeat(parser::MAX_ID_BYTES + 1), action)
        .is_err());
    assert!(act_svc.emit_action(&route, "x\0", action).is_err());
    m.body[1] = dictionary(vec![("default-action", Value::Str("app.open".into()))]);
    let exported = parser::parse_add(&m, 0).unwrap();
    assert!(act_svc
        .emit_action(
            &route,
            "opaque/Δ",
            exported.actions().default_action().unwrap()
        )
        .is_err());
    act_svc.sender_disconnected(":1.7");
    assert!(act_svc
        .emit_action(&route, "opaque/Δ", action)
        .unwrap()
        .is_none());
}

#[test]
fn notification_lifecycle_stale_routes_and_capacity_contracts() {
    let (mut svc, back) = fixture();
    admit(&mut svc, &add(1, "gone"));
    admit(&mut svc, &remove(2, "gone"));
    let mut other = add(3, "other");
    other.sender = Some(":1.8".into());
    admit(&mut svc, &other);
    svc.sender_disconnected(":1.7");
    assert!(svc.run_next() && !svc.run_next());
    assert_eq!(
        *back.calls.lock().unwrap(),
        vec![Receipt::Add {
            id: "other".into(),
            title: "Hello".into()
        }]
    );
    assert_eq!(svc.poll()[0].destination.as_deref(), Some(":1.8"));
    assert!(svc.wait_duration().is_none());

    let (mut svc, back) = fixture();
    admit(&mut svc, &add(1, "x"));
    let work = svc.shared.lock().work.pop_front().unwrap();
    assert!(svc.wait_duration().is_some());
    svc.sender_disconnected(":1.7");
    assert!(work.route.owner.cancelled.is_cancelled());
    svc.shared.complete(execute(back.as_ref(), work));
    assert!(
        back.calls.lock().unwrap().is_empty()
            && svc.poll().is_empty()
            && svc.wait_duration().is_none()
    );

    let (mut svc, back) = fixture();
    admit(&mut svc, &add(1, "committed"));
    let work = svc.shared.lock().work.pop_front().unwrap();
    let answer = execute(back.as_ref(), work);
    assert_eq!(back.posted.lock().unwrap().len(), 1);
    let route = answer.route.clone();
    svc.sender_disconnected(":1.7");
    svc.shared.complete(answer);
    assert!(svc.poll().is_empty());
    svc.disconnect();
    drop(svc);
    assert!(
        !route.is_live()
            && back.posted.lock().unwrap().len() == 1
            && back.calls.lock().unwrap().len() == 1
    );

    let (mut svc, back) = fixture();
    admit(&mut svc, &add(1, "old"));
    let work = svc.shared.lock().work.pop_front().unwrap();
    let answer = execute(back.as_ref(), work);
    let old = answer.route.clone();
    svc.sender_disconnected(":1.7");
    let new_caller = Some(Caller {
        start_ticks: 999,
        ..caller()
    });
    assert_eq!(
        svc.handle_from(&add(2, "new"), new_caller, 0),
        Some(Vec::new())
    );
    svc.shared.complete(answer);
    assert!(svc.poll().is_empty() && !svc.route_is_current(&old) && svc.run_next());
    let new = back.routes.lock().unwrap()[1].clone();
    assert!(svc.route_is_current(&new));
    let replies = svc.poll();
    assert!(replies.len() == 1 && replies[0].reply_serial == Some(2));
    let (other_bus, _) = fixture();
    assert_eq!(new.service_instance(), other_bus.service_instance.as_ref());
    assert!(!other_bus.route_is_current(&new));
    svc.disconnect();
    assert!(!svc.route_is_current(&new));

    let (mut svc, back) = fixture();
    for serial in 1..=MAX_OUTSTANDING as u32 {
        admit(&mut svc, &add(serial, "x"));
    }
    reject(
        &mut svc,
        &remove(20, "x"),
        Some(caller()),
        0,
        LIMITS_EXCEEDED,
    );
    let work = svc.shared.lock().work.pop_front().unwrap();
    reject(
        &mut svc,
        &remove(21, "x"),
        Some(caller()),
        0,
        LIMITS_EXCEEDED,
    );
    svc.shared.complete(execute(back.as_ref(), work));
    for _ in 1..MAX_OUTSTANDING {
        assert!(svc.run_next());
    }
    assert_eq!(svc.shared.lock().answers.len(), MAX_OUTSTANDING);
    reject(
        &mut svc,
        &remove(22, "x"),
        Some(caller()),
        0,
        LIMITS_EXCEEDED,
    );
    assert_eq!(svc.poll().len(), MAX_OUTSTANDING);
    assert!(svc.wait_duration().is_none());
    for i in 1..MAX_ROUTES {
        let mut m = add(30 + i as u32, "x");
        m.sender = Some(format!(":2.{i}"));
        admit(&mut svc, &m);
        assert!(svc.run_next());
        svc.poll();
    }
    assert_eq!(svc.owners.len(), MAX_ROUTES);
    let mut extra = add(100, "x");
    extra.sender = Some(":3.1".into());
    reject(&mut svc, &extra, Some(caller()), 0, LIMITS_EXCEEDED);
    svc.sender_disconnected(":2.1");
    admit(&mut svc, &extra);
    svc.disconnect();
    assert!(svc.shared.lock().work.is_empty() && svc.shared.lock().answers.is_empty());
    assert!(svc.owners.is_empty() && svc.wait_duration().is_none());
    reject(&mut svc, &add(101, "x"), Some(caller()), 0, FAILED);
}
