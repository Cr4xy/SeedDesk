use super::*;

#[test]
fn login_requests_wait_for_the_monitors_signal_subscription() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let services = PowerServices::start(directory.path(), false).unwrap();
    let (sent, done) = mpsc::sync_channel(1);
    services
        .requests
        .send(Request::Login("Lock", sent))
        .unwrap();

    // Barrier: confirms the stand-in processed Lock before any monitor subscribes.
    services.prepare_for_sleep(false);
    assert_eq!(done.try_recv(), Err(mpsc::TryRecvError::Empty));

    let mut monitor = super::super::bus_client::BusClient::connect(&services.socket);
    monitor.subscribe(&format!(
        "type='signal',sender='{LOGIN}',path='{LOGIN_OBJECT}',interface='{SESSION}'"
    ));
    monitor.call_ok(
        Message::call(LOGIN, LOGIN_OBJECT, SESSION, "SetLockedHint")
            .with_body(vec![Value::Bool(false)]),
    );
    let lock = monitor.wait_for_signal("the queued login Lock", |message| {
        message.path.as_deref() == Some(LOGIN_OBJECT) && message.is(SESSION, "Lock")
    });
    assert!(lock.body.is_empty());
    assert_eq!(done.recv_timeout(HANG_GUARD), Ok(()));
    assert_eq!(services.locked_hints(), [false]);
}
