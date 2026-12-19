//! Public dispatch tests use a controlled backend; kernel/image admission is
//! separately exercised by the exact-recipient private-bus and broker tests.
use super::contract_test_support::{
    assert_introspection, assert_properties_contract, PropertiesContract,
};
use super::*;
use seeddesk_core::service_principal::DelegatedProcessIdentity;

#[derive(Default)]
struct Backend(Mutex<Vec<bool>>);
impl notification::Backend for Backend {
    fn execute(
        &self,
        _: &notification::Route,
        operation: notification::Operation,
        _: &notification::Cancellation,
    ) -> std::result::Result<(), notification::BackendError> {
        self.0
            .lock()
            .unwrap()
            .push(matches!(operation, notification::Operation::Add(_)));
        Ok(())
    }
}

fn hub() -> (PortalService, Arc<Backend>) {
    let mut hub = PortalService::new(PolicyEndpoint::at("/unused-notification-hub-policy"));
    let backend = Arc::new(Backend::default());
    hub.notifications = notification::Service::with_controlled_backend(backend.clone());
    (hub, backend)
}

fn call(member: &str, body: Vec<Value>) -> Message {
    crate::test_dbus::portal_call(":1.20", 7, notification::INTERFACE, member, body)
}

fn add() -> Message {
    call(
        "AddNotification",
        vec![Value::Str("opaque/id".into()), empty_dictionary()],
    )
}

fn caller() -> DelegatedProcessIdentity {
    DelegatedProcessIdentity {
        pid: 91,
        start_ticks: 302,
    }
}

fn dispatch(
    hub: &mut PortalService,
    msg: &Message,
    who: Option<DelegatedProcessIdentity>,
) -> Vec<Message> {
    hub.handle_from_authenticated_caller(msg, who.map(|c| c.pid), who)
        .expect("Notification registered in hub")
}

#[test]
fn notification_hub_properties_admission_serial_execution_and_lifecycle() {
    let (mut svc, backend) = hub();
    let xml = crate::appearance::public_introspection();
    assert_introspection(&xml, &[], &[], Some(notification::INTERFACE));
    let start = xml
        .find("name=\"org.freedesktop.portal.Notification\"")
        .unwrap();
    let section = &xml[start..][..xml[start..].find("</interface>").unwrap()];
    assert_introspection(section, &[], &["Request", "SupportedOptions"], None);
    assert_properties_contract(
        |m| {
            assert!(!requires_caller_process(m));
            svc.handle_from_authenticated_caller(m, None, None)
        },
        &PropertiesContract {
            sender: ":1.20",
            path: PORTAL_PATH,
            interface: notification::INTERFACE,
            expected: &[("version", Value::Uint32(1))],
            unknown_properties: &["SupportedOptions"],
            check_read_only: false,
            malformed_error: None,
            foreign_interface: None,
        },
    );
    let remove = call("RemoveNotification", vec![Value::Str("opaque/id".into())]);
    assert!(requires_caller_process(&add()) && requires_caller_process(&remove));

    // Missing/invalid birth and attached descriptors are rejected before backend.
    assert!(dispatch(&mut svc, &add(), None)[0].error_name.is_some());
    assert!(dispatch(
        &mut svc,
        &add(),
        Some(DelegatedProcessIdentity {
            start_ticks: 0,
            ..caller()
        })
    )[0]
    .error_name
    .is_some());
    let mut attached = add();
    let (fd, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
    attached.attach_unix_fd(fd.into()).unwrap();
    assert!(dispatch(&mut svc, &attached, Some(caller()))[0]
        .error_name
        .as_deref()
        .is_some_and(|n| n.ends_with("InvalidArgument")));
    assert!(!svc.notifications.run_next() && backend.0.lock().unwrap().is_empty());

    // Unit replies without requests, preserving serial add/remove order.
    for msg in [add(), remove] {
        assert!(dispatch(&mut svc, &msg, Some(caller())).is_empty());
    }
    assert!(svc.requests.is_empty() && svc.sessions.is_empty() && svc.wait_duration().is_some());
    assert!(svc.notifications.run_next() && svc.notifications.run_next());
    let replies = svc.poll();
    assert_eq!(replies.len(), 2);
    assert!(replies
        .iter()
        .all(|r| r.error_name.is_none() && r.body.is_empty() && r.unix_fd_count() == 0));
    assert_eq!(backend.0.lock().unwrap().as_slice(), [true, false]);
    assert_eq!(svc.wait_duration(), None);

    // Owner and bus loss cancel unfinished calls without removing committed notices.
    let (mut svc, backend) = hub();
    dispatch(&mut svc, &add(), Some(caller()));
    assert!(svc.notifications.run_next());
    svc.sender_disconnected(":1.20");
    assert!(svc.poll().is_empty() && *backend.0.lock().unwrap() == [true]);
    dispatch(&mut svc, &add(), Some(caller()));
    svc.disconnect();
    svc.notifications.run_next();
    assert!(
        svc.poll().is_empty()
            && *backend.0.lock().unwrap() == [true]
            && svc.wait_duration().is_none()
    );
}
