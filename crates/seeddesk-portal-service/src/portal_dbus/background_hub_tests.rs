//! Exercise the public hub rather than calling the Background leaf directly.
use super::*;
use crate::portal_dbus::contract_test_support::{
    assert_error_reply, assert_introspection, assert_owner_only_close, assert_properties_contract,
    PropertiesContract,
};
use seeddesk_core::service_principal::DelegatedProcessIdentity;

fn hub() -> (PortalService, Arc<ControlledTransport>) {
    let (background, transport) = fixture();
    let mut service = PortalService::new(PolicyEndpoint::at("/unused-background-hub-policy"));
    service.background = background;
    (service, transport)
}

fn dispatch(service: &mut PortalService, call: &Message) -> Vec<Message> {
    service
        .handle_from_authenticated_caller(
            call,
            Some(CALLER.pid),
            Some(DelegatedProcessIdentity {
                pid: CALLER.pid,
                start_ticks: CALLER.start_ticks,
            }),
        )
        .expect("Background is registered in the portal hub")
}

#[test]
fn background_hub_properties_auth_routing_namespaces_polling_and_disconnect() {
    let (mut svc, tx) = hub();
    assert_introspection(
        &crate::appearance::public_introspection(),
        &[
            "name=\"RequestBackground\"",
            "name=\"SetStatus\"",
            "name=\"org.freedesktop.portal.Camera\"",
            "name=\"org.freedesktop.portal.RemoteDesktop\"",
        ],
        &[],
        Some(INTERFACE),
    );
    assert_properties_contract(
        |m| {
            assert!(!requires_caller_pid(m) && !requires_caller_process(m));
            svc.handle_from(m, None)
        },
        &PropertiesContract {
            sender: OWNER,
            path: PORTAL_PATH,
            interface: INTERFACE,
            expected: &[("version", Value::Uint32(2))],
            unknown_properties: &[],
            check_read_only: false,
            malformed_error: None,
            foreign_interface: None,
        },
    );
    assert_eq!((tx.len(), svc.wait_duration()), (0, None));

    for msg in [request(OWNER, vec![]), status(OWNER, Some("Working"))] {
        assert!(requires_caller_pid(&msg) && requires_caller_process(&msg));
        assert_error_reply(
            &svc.handle_from(&msg, Some(CALLER.pid)).unwrap(),
            NOT_ALLOWED,
        );
        for bad in [
            None,
            Some(DelegatedProcessIdentity {
                pid: CALLER.pid,
                start_ticks: 0,
            }),
            Some(DelegatedProcessIdentity {
                pid: 0,
                start_ticks: CALLER.start_ticks,
            }),
        ] {
            assert_error_reply(
                &svc.handle_from_authenticated_caller(&msg, Some(CALLER.pid), bad)
                    .unwrap(),
                NOT_ALLOWED,
            );
        }
    }
    assert!(tx.len() == 0 && svc.used_handles.is_empty());
    dispatch(&mut svc, &request(OWNER, vec![]));
    let accepted = tx.complete(Reply::Background {
        background: true,
        autostart: false,
    });
    assert_eq!(
        (accepted.caller, accepted.issued_at_millis, svc.poll().len()),
        (Some(CALLER), Some(100), 1)
    );
    let update = status(OWNER, Some("Working"));
    assert_error_reply(
        &svc.handle_from(&update, Some(CALLER.pid)).unwrap(),
        NOT_ALLOWED,
    );
    let next_birth = CALLER.start_ticks + 1;
    assert!(svc
        .handle_from_authenticated_caller(
            &update,
            Some(CALLER.pid),
            Some(DelegatedProcessIdentity {
                pid: CALLER.pid,
                start_ticks: next_birth
            })
        )
        .unwrap()
        .is_empty());
    assert_eq!(
        tx.complete(Reply::StatusSet).caller,
        Some(BackgroundCaller {
            pid: CALLER.pid,
            start_ticks: next_birth
        })
    );
    assert_eq!((svc.poll().len(), svc.wait_duration()), (1, None));

    let (mut svc, tx) = hub();
    assert_eq!(
        dispatch(&mut svc, &request(OWNER, vec![]))[0].body,
        vec![Value::ObjectPath(REQUEST.into())]
    );
    assert!(svc.requests.is_empty() && svc.handle_path_was_used(REQUEST));
    let introspect = method(
        OWNER,
        REQUEST,
        INTROSPECTABLE_INTERFACE,
        "Introspect",
        vec![],
    );
    assert_introspection(
        svc.handle(&introspect).unwrap()[0].body[0]
            .as_str()
            .unwrap(),
        &["org.freedesktop.portal.Request"],
        &[],
        None,
    );
    assert!(!requires_caller_pid(&close(OWNER)) && !requires_caller_process(&close(OWNER)));
    assert_owner_only_close(
        |m| svc.handle_from(m, None),
        REQUEST,
        REQUEST_INTERFACE,
        OWNER,
        OTHER,
        NOT_ALLOWED,
    );
    assert!(
        tx.complete(Reply::Background {
            background: true,
            autostart: true
        })
        .cancelled
            && svc.poll().is_empty()
    );
    assert!(
        matches!(tx.complete(Reply::Cancelled).operation, Operation::Cancel { sender, request_handle } if sender == OWNER && request_handle == REQUEST)
    );
    assert!(svc.poll().is_empty() && svc.wait_duration().is_none());
    assert_error_reply(&dispatch(&mut svc, &request(OWNER, vec![])), NOT_ALLOWED);

    let (mut svc, tx) = hub();
    svc.replace_external_request_handles([REQUEST.into()]);
    assert_error_reply(&dispatch(&mut svc, &request(OWNER, vec![])), NOT_ALLOWED);
    assert!(!svc.handle_path_was_used(REQUEST) && tx.len() == 0);
    svc.replace_external_request_handles([]);
    dispatch(&mut svc, &request(OWNER, vec![]));
    let screenshot = method(
        OWNER,
        PORTAL_PATH,
        SCREENSHOT_INTERFACE,
        "Screenshot",
        vec![
            Value::Str(String::new()),
            dictionary(vec![("handle_token", Value::Str("background".into()))]),
        ],
    );
    assert_error_reply(&svc.handle(&screenshot).unwrap(), INVALID_ARGUMENT);
    tx.complete(Reply::Cancelled);
    svc.poll();
    assert!(svc.handle_path_was_used(REQUEST));
    assert_error_reply(&svc.handle(&screenshot).unwrap(), INVALID_ARGUMENT);
    assert_error_reply(&dispatch(&mut svc, &request(OWNER, vec![])), NOT_ALLOWED);
    let other_path = handle_path(REQUEST_PREFIX, OWNER, "other_portal");
    svc.remember_handle_for_test(&other_path);
    assert_error_reply(
        &dispatch(
            &mut svc,
            &request(
                OWNER,
                vec![("handle_token", Value::Str("other_portal".into()))],
            ),
        ),
        NOT_ALLOWED,
    );
    assert!(svc.requests.is_empty() && tx.len() == 0);

    let (mut svc, tx) = hub();
    dispatch(&mut svc, &request(OWNER, vec![]));
    assert_eq!(svc.wait_duration(), Some(PENDING_POLL));
    assert!(svc.poll().is_empty());
    svc.deferred
        .push(Message::signal(PORTAL_PATH, INTERFACE, "test_wake"));
    assert_eq!(
        (svc.wait_duration(), svc.poll().len(), svc.wait_duration()),
        (Some(Duration::ZERO), 1, Some(PENDING_POLL))
    );
    tx.complete(Reply::Background {
        background: true,
        autostart: false,
    });
    assert_eq!(svc.wait_duration(), Some(PENDING_POLL));
    let replies = svc.poll();
    assert_eq!(
        (
            replies.len(),
            replies[0].destination.as_deref(),
            &replies[0].body[0],
            svc.wait_duration()
        ),
        (1, Some(OWNER), &Value::Uint32(0), None)
    );

    let (mut svc, tx) = hub();
    for owner in [OWNER, OTHER] {
        dispatch(&mut svc, &status(owner, Some("Working")));
        tx.complete(Reply::StatusSet);
        assert_eq!(svc.poll().len(), 1);
    }
    dispatch(&mut svc, &status(OWNER, Some("Late")));
    svc.sender_disconnected(OWNER);
    assert!(tx.complete(Reply::StatusSet).cancelled && svc.poll().is_empty());
    for _ in 0..2 {
        let c = tx.complete(Reply::Cancelled);
        assert!(
            matches!(c.operation, Operation::OwnerLost { sender } if sender == OWNER)
                && c.caller.is_none()
        );
    }
    assert!(svc.poll().is_empty() && svc.background.owners == BTreeSet::from([OTHER.into()]));
    svc.disconnect();
    let c = tx.complete(Reply::Cancelled);
    assert!(
        matches!(c.operation, Operation::OwnerLost { sender } if sender == OTHER)
            && c.caller.is_none()
    );
    assert!(svc.poll().is_empty() && svc.wait_duration().is_none());
    assert_error_reply(
        &dispatch(&mut svc, &status(OTHER, Some("After disconnect"))),
        NOT_ALLOWED,
    );
    assert_eq!(tx.len(), 0);
}
