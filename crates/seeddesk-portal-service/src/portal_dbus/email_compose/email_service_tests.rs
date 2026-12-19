use super::super::publication::Result as Delivery;
use super::*;

struct NoHandler(AtomicUsize);
impl Executor for NoHandler {
    fn compose(&self, input: Input, owner: &Owner, _: &str, _: &Fence) -> Notice {
        assert_eq!(owner.process(), caller());
        assert_eq!(owner.sender(), ":1.9");
        assert_eq!(input.fields.subject.as_deref(), Some("Opaque {subject}"));
        self.0.fetch_add(1, Ordering::Relaxed);
        Notice::NoCapableHandler
    }
}
fn caller() -> DelegatedProcessIdentity {
    DelegatedProcessIdentity {
        pid: 41,
        start_ticks: 73,
    }
}
fn call(token: &str) -> Message {
    let mut call = Message::call(
        "org.freedesktop.portal.Desktop",
        portal::PORTAL_PATH,
        INTERFACE,
        "ComposeEmail",
    )
    .with_body(vec![
        Value::Str(String::new()),
        portal::dictionary(vec![
            ("handle_token", Value::Str(token.into())),
            ("subject", Value::Str("Opaque {subject}".into())),
        ]),
    ]);
    call.sender = Some(":1.9".into());
    call
}
struct Fixture {
    service: Service,
    executor: Arc<NoHandler>,
    queue: Vec<Work>,
    used: BTreeSet<String>,
    external: BTreeSet<String>,
}
impl Fixture {
    fn new() -> Self {
        let executor = Arc::new(NoHandler(AtomicUsize::new(0)));
        Self {
            service: Service::new(executor.clone()),
            executor,
            queue: vec![],
            used: BTreeSet::new(),
            external: BTreeSet::new(),
        }
    }
    fn handle(
        &mut self,
        call: &Message,
        process: Option<DelegatedProcessIdentity>,
    ) -> Vec<Message> {
        let queue = &mut self.queue;
        self.service
            .handle_with(
                call,
                || {
                    process
                        .filter(|process| process.validate().is_ok())
                        .map(|process| PendingOwner::Fixture {
                            sender: call.sender.clone().unwrap_or_default(),
                            process,
                        })
                },
                &mut self.used,
                &self.external,
                Language::English,
                |work| {
                    queue.push(work);
                    Ok(())
                },
            )
            .unwrap()
    }
    fn request(&mut self, token: &str) -> String {
        let reply = self.handle(&call(token), Some(caller()));
        assert_eq!(reply[0].kind, MessageKind::MethodReturn);
        let Value::ObjectPath(path) = &reply[0].body[0] else {
            panic!("request handle")
        };
        path.clone()
    }
}

use crate::{
    portal_dbus::contract_test_support::{assert_introspection, close_call},
    test_dbus::{property_get, property_get_all},
};

#[test]
fn email_service_properties_introspection_validation_and_capture_contracts() {
    let mut fixture = Fixture::new();
    let get = property_get(":1.9", 1, portal::PORTAL_PATH, INTERFACE, "version");
    assert_eq!(
        fixture.handle(&get, None)[0].body,
        vec![Value::Variant(Box::new(Value::Uint32(4)))]
    );
    assert_introspection(INTROSPECTION, &["ComposeEmail", "a{sv}"], &[], None);
    assert_eq!(
        fixture.handle(&call("missing"), None)[0].kind,
        MessageKind::Error
    );
    assert_eq!(
        fixture.handle(
            &call("bad_birth"),
            Some(DelegatedProcessIdentity {
                pid: 41,
                start_ticks: 0
            })
        )[0]
        .kind,
        MessageKind::Error
    );
    let mut invalid = call("invalid");
    invalid.body[1] = portal::dictionary(vec![("subject", Value::Bool(true))]);
    assert_eq!(
        fixture.handle(&invalid, Some(caller()))[0].kind,
        MessageKind::Error
    );
    fixture.external.insert(portal::handle_path(
        portal::REQUEST_PREFIX,
        ":1.9",
        "collision",
    ));
    assert_eq!(
        fixture.handle(&call("collision"), Some(caller()))[0].kind,
        MessageKind::Error
    );
    assert!(fixture.queue.is_empty() && fixture.used.is_empty() && !fixture.service.active());

    let get_all = property_get_all(":1.9", 2, portal::PORTAL_PATH, INTERFACE);
    let reply = fixture
        .service
        .handle_with(
            &get_all,
            || panic!("properties capture no caller"),
            &mut fixture.used,
            &fixture.external,
            Language::English,
            |_| panic!("properties start no worker"),
        )
        .unwrap();
    assert_eq!(reply[0].kind, MessageKind::MethodReturn);
    let reply = fixture
        .service
        .handle_with(
            &call("mismatched"),
            || {
                Some(PendingOwner::Fixture {
                    sender: ":1.10".into(),
                    process: caller(),
                })
            },
            &mut fixture.used,
            &fixture.external,
            Language::English,
            |_| panic!("foreign capture starts no worker"),
        )
        .unwrap();
    assert_eq!(reply[0].kind, MessageKind::Error);
    assert!(fixture.used.is_empty() && !fixture.service.active());

    let (client, _unverified_server) = std::os::unix::net::UnixStream::pair().unwrap();
    let connection = Connection::from_peer(client).unwrap();
    let original = PendingCaller::capture(&connection, &call("original")).unwrap();
    assert_eq!(original.unique_sender(), ":1.9");
    let (query, _another_server) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut query = Connection::from_peer(query).unwrap();
    assert!(original.authenticate(&mut query).is_err());

    let queue = &mut fixture.queue;
    fixture
        .service
        .handle_with(
            &call("cancelled_capture"),
            || {
                Some(PendingOwner::Original {
                    caller: original,
                    bus: "/does-not-exist/bus".into(),
                })
            },
            &mut fixture.used,
            &fixture.external,
            Language::English,
            |work| {
                queue.push(work);
                Ok(())
            },
        )
        .unwrap();
    fixture.service.disconnected(Some(":1.9"));
    fixture.queue.remove(0).run();
    assert_eq!(fixture.executor.0.load(Ordering::Relaxed), 0);
    assert!(fixture.service.poll(Language::English).is_empty() && !fixture.service.active());

    let mut service = portal::PortalService::new(portal::test_service::endpoint());
    let replies = service.handle_from(&get_all, None).unwrap();
    assert!(matches!(
        replies[0].body[0].entry("version"),
        Some(Value::Uint32(4))
    ));
    assert_introspection(
        &crate::appearance::public_introspection(),
        &["org.freedesktop.portal.Email", "ComposeEmail"],
        &[],
        None,
    );
    let replies = service
        .handle_from(&call("numeric"), Some(caller().pid))
        .unwrap();
    assert_eq!(replies[0].kind, MessageKind::Error);
    assert!(!service.email_compose.active());
}

#[test]
fn email_service_close_owner_loss_and_verified_publication_contracts() {
    let mut fixture = Fixture::new();
    let path = fixture.request("close");
    assert_eq!(
        fixture.handle(&close_call(":1.10", &path, portal::REQUEST_INTERFACE), None)[0].kind,
        MessageKind::Error
    );
    assert!(!fixture.queue[0].fence.closed());
    assert_eq!(
        fixture.handle(&close_call(":1.9", &path, portal::REQUEST_INTERFACE), None)[0].kind,
        MessageKind::MethodReturn
    );
    assert!(fixture.queue[0].fence.closed());
    fixture.queue.remove(0).run();
    assert_eq!(fixture.executor.0.load(Ordering::Relaxed), 0);
    assert!(fixture.service.poll(Language::English).is_empty() && !fixture.service.active());
    assert_eq!(
        fixture.handle(&call("close"), Some(caller()))[0].kind,
        MessageKind::Error
    );

    fixture.request("published");
    let mut work = fixture.queue.remove(0);
    let ticket = work.fence.begin().unwrap();
    fixture.service.disconnected(Some(":1.10"));
    assert!(!work.fence.closed());
    fixture.service.disconnected(Some(":1.9"));
    assert!(work.fence.closed());
    ticket.finish(Delivery::Acknowledged);
    assert!(!work.fence.claim_rollback());
    work.complete(Notice::HandoffRequested);
    assert!(fixture.service.poll(Language::English).is_empty() && !fixture.service.active());

    fixture.request("no_evidence");
    fixture.queue.remove(0).complete(Notice::HandoffRequested);
    let reply = fixture.service.poll(Language::English);
    assert_eq!(reply[0].body[0], Value::Uint32(2));
    assert_eq!(
        reply[0].body[1].entry("error").and_then(Value::as_str),
        Some("The email draft could not be handed to the email application.")
    );

    let path = fixture.request("unsupported");
    fixture.queue.remove(0).run();
    let reply = fixture.service.poll(Language::German);
    assert_eq!(reply.len(), 1);
    assert_eq!(
        (reply[0].path.as_deref(), reply[0].destination.as_deref()),
        (Some(path.as_str()), Some(":1.9"))
    );
    assert_eq!(reply[0].body[0], Value::Uint32(2));
    assert_eq!(
        reply[0].body[1].entry("error").and_then(Value::as_str),
        Some("Keine installierte E-Mail-Anwendung kann diesen Entwurf öffnen.")
    );

    fixture.request("uncertain");
    let mut work = fixture.queue.remove(0);
    drop(work.fence.begin().unwrap());
    work.complete(Notice::HandoffFailed);
    let reply = fixture.service.poll(Language::English);
    assert_eq!(reply[0].body[0], Value::Uint32(2));
    assert!(reply[0].body[1]
        .entry("error")
        .and_then(Value::as_str)
        .unwrap()
        .contains("did not confirm"));
    assert!(work.fence.begin().is_none() && !work.fence.claim_rollback());
    assert!(fixture.service.poll(Language::English).is_empty());

    fixture.request("acknowledged");
    let mut work = fixture.queue.remove(0);
    work.fence.begin().unwrap().finish(Delivery::Acknowledged);
    work.complete(Notice::HandoffRequested);
    let reply = fixture.service.poll(Language::English);
    assert_eq!(
        reply[0].body,
        vec![Value::Uint32(0), portal::empty_dictionary()]
    );
    assert!(fixture.service.poll(Language::English).is_empty());
}

#[test]
fn email_service_failed_start_and_helper_budget_contracts() {
    let mut fixture = Fixture::new();
    let reply = fixture
        .service
        .handle_with(
            &call("retry"),
            || {
                Some(PendingOwner::Fixture {
                    sender: ":1.9".into(),
                    process: caller(),
                })
            },
            &mut fixture.used,
            &fixture.external,
            Language::English,
            |work| {
                drop(work);
                Err(())
            },
        )
        .unwrap();
    assert_eq!(reply[0].kind, MessageKind::Error);
    assert!(fixture.used.is_empty() && fixture.service.pending.is_empty());
    let path = fixture.request("retry");
    assert!(fixture.service.poll(Language::English).is_empty());
    assert_eq!(fixture.service.pending.len(), 1);
    assert!(!fixture.queue[0].fence.closed());
    fixture.queue.remove(0).run();
    let reply = fixture.service.poll(Language::English);
    assert_eq!(reply.len(), 1);
    assert_eq!(
        (reply[0].path.as_deref(), reply[0].destination.as_deref()),
        (Some(path.as_str()), Some(":1.9"))
    );
    assert_eq!(reply[0].body[0], Value::Uint32(2));
    assert_eq!(fixture.executor.0.load(Ordering::Relaxed), 1);
    assert!(!fixture.service.active());

    let mut fixture = Fixture::new();
    fixture.used.extend(
        (0..2048)
            .map(|i| portal::handle_path(portal::REQUEST_PREFIX, ":1.9", &format!("history_{i}"))),
    );
    assert_eq!(
        fixture.handle(&call("history_0"), Some(caller()))[0].kind,
        MessageKind::Error
    );
    for i in 0..MAX_PENDING {
        fixture.request(&format!("first_{i}"));
    }
    assert_eq!(
        fixture.handle(&call("over_pending"), Some(caller()))[0].kind,
        MessageKind::Error
    );
    fixture.service.disconnected(None);
    for i in 0..MAX_PENDING {
        fixture.request(&format!("second_{i}"));
    }
    fixture.service.disconnected(None);
    assert_eq!(
        fixture.handle(&call("over_workers"), Some(caller()))[0].kind,
        MessageKind::Error
    );
    assert_eq!(fixture.queue.len(), MAX_WORKERS);
    fixture.queue.clear();
    assert!(fixture.service.poll(Language::English).is_empty() && !fixture.service.active());
    fixture.request("abandoned");
    fixture.queue.clear();
    let reply = fixture.service.poll(Language::English);
    assert_eq!(reply.len(), 1);
    assert_eq!(reply[0].body[0], Value::Uint32(2));
    assert!(fixture.service.poll(Language::English).is_empty());
}
