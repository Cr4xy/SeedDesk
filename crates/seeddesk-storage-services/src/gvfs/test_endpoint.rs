//! Actual bus sender/descriptor/terminal boundaries and cancellation custody.
use super::*;
use crate::dbus::Connection;
use crate::gvfs::test_native_binding as fixture;
use std::{io::Write, os::unix::net::UnixStream};
fn admitted(
    connection: &mut Connection,
    owner: &str,
    kind: Kind,
    member: &'static str,
    body: Vec<Value>,
    callback: Option<String>,
) -> (Operations, mpsc::Receiver<Result<Response, Failure>>, u32) {
    let mut operations = Operations::new();
    let (answer, reply) = mpsc::sync_channel(1).unwrap();
    operations
        .admit(
            Call {
                lease: lease_registry::Lease {
                    key: tracker_protocol::Key {
                        owner: owner.into(),
                        path: "/org/gtk/vfs/mount/1".into(),
                    },
                    base: "/item.bin".into(),
                    incarnation: 1,
                },
                member,
                body,
                kind,
                callback,
                handle: Some(fixture::handle(1)),
                bound: bound("gvfs.fixture", 120),
                answer,
            },
            connection,
        )
        .unwrap();
    let serial = *operations.pending.keys().next().unwrap();
    (operations, reply, serial)
}
fn reply(serial: u32, owner: &str, body: Vec<Value>) -> Message {
    let mut call = Message::call("test", "/test", "org.example.Test", "Call");
    call.serial = serial;
    let mut reply = Message::reply_to(&call, body);
    reply.sender = Some(owner.into());
    reply
}
#[test]
fn replies_without_path_bind_to_original_serial_and_reject_foreign_sender_or_extra_fd() {
    for case in ["valid", "foreign", "extra", "wrong-index", "missing-fd"] {
        let (stream, _peer) = UnixStream::pair().unwrap();
        let mut connection = Connection::from_peer(stream).unwrap();
        let (mut operations, received, serial) = admitted(
            &mut connection,
            ":1.5",
            Kind::Open,
            "OpenForRead",
            vec![],
            None,
        );
        let mut response = reply(
            serial,
            if case == "foreign" { ":1.6" } else { ":1.5" },
            vec![
                Value::UnixFd(if case == "wrong-index" { 1 } else { 0 }),
                Value::Bool(false),
            ],
        );
        if case != "missing-fd" {
            response
                .attach_unix_fd(std::fs::File::open("/").unwrap().into())
                .unwrap();
        }
        if case == "extra" {
            response
                .attach_unix_fd(std::fs::File::open("/").unwrap().into())
                .unwrap();
        }
        assert!(response.path.is_none() && response.interface.is_none());
        let result = operations.observe(response, &mut connection);
        if case == "valid" {
            result.unwrap();
            assert_eq!(received.recv().unwrap().unwrap().message.unix_fd_count(), 1);
        } else {
            assert!(result.is_err());
            assert_eq!(operations.pending.len(), 1);
            assert!(received.try_recv().is_err());
        }
    }
}
#[test]
fn real_enumeration_and_open_require_terminal_done_and_actual_backend_close() {
    let bus = crate::SessionBus::start(None, None).unwrap();
    let mut backend = fixture::Fixture::start(&bus, "read");
    let mut connection = fixture::connection(&bus);
    let path = "/org/seeddesk/GVfs/enum1".to_owned();
    let (mut operations, received, _) = admitted(
        &mut connection,
        &backend.owner,
        Kind::Enumeration,
        "Enumerate",
        vec![
            tracker_protocol::byte_string("/"),
            Value::Str(path.clone()),
            Value::Str(native_info::ATTRIBUTES.into()),
            Value::Uint32(1),
            Value::Str(String::new()),
        ],
        Some(path),
    );
    let mut got_info = false;
    let mut got_done = false;
    while !operations.pending.is_empty() {
        for message in fixture::next(&mut connection) {
            if message.member.as_deref() == Some("GotInfo") {
                got_info = true;
            }
            if message.member.as_deref() == Some("Done") {
                got_done = true;
            }
            operations.observe(message, &mut connection).unwrap();
            if !got_done {
                assert!(!operations.pending.is_empty());
            }
        }
    }
    let response = received.recv().unwrap().unwrap();
    assert!(got_info && got_done);
    assert_eq!(response.entries[0].name, "item.bin");
    assert_eq!(response.entries[0].size, Some(4096));
    let (mut operations, received, _) = admitted(
        &mut connection,
        &backend.owner,
        Kind::Open,
        "OpenForRead",
        vec![
            tracker_protocol::byte_string("/item.bin"),
            Value::Uint32(std::process::id()),
        ],
        None,
    );
    while !operations.pending.is_empty() {
        for message in fixture::next(&mut connection) {
            operations.observe(message, &mut connection).unwrap();
        }
    }
    let response = received.recv().unwrap().unwrap();
    assert_eq!(response.message.unix_fd_count(), 1);
    assert_eq!(
        stream_probe::finish(&response.message, &seeddesk_wait::Forever),
        Some(true)
    );
    backend.witness(b'R');
    backend.finish();
}
#[test]
fn cancel_ack_retains_original_pull_and_stage_until_true_terminal_with_zero_sink_bytes() {
    let bus = crate::SessionBus::start(None, None).unwrap();
    let mut backend = fixture::Fixture::start(&bus, "pull");
    let mut connection = fixture::connection(&bus);
    let scratch = tempfile::tempdir().unwrap();
    let root = staging::test_root(std::fs::File::open(scratch.path()).unwrap());
    let sink = tempfile::tempfile().unwrap();
    let cancelled = std::cell::Cell::new(false);
    let mut progress = Vec::new();
    let outcome = local_pull::pull(
        &root,
        &sink,
        Some(4096),
        |destination| {
            let (mut operations, received, serial) = admitted(
                &mut connection,
                &backend.owner,
                Kind::Pull,
                "Pull",
                vec![
                    tracker_protocol::byte_string("/item.bin"),
                    tracker_protocol::byte_string(destination.to_str().unwrap()),
                    Value::Bool(true),
                    Value::Uint32(0),
                    Value::ObjectPath("/org/seeddesk/GVfs/progress1".into()),
                    Value::Bool(false),
                ],
                Some("/org/seeddesk/GVfs/progress1".into()),
            );
            connection.flush().unwrap();
            backend.witness(b'P');
            while operations.pending[&serial].total.is_none() {
                for message in fixture::next(&mut connection) {
                    operations.observe(message, &mut connection).unwrap();
                }
            }
            assert_eq!(operations.pending[&serial].total, Some(4096));
            assert_eq!(sink.metadata().unwrap().len(), 0);
            operations
                .cancel(&fixture::handle(1), &mut connection)
                .unwrap();
            let cancellation = operations.pending[&serial].cancel_serial.unwrap();
            connection.flush().unwrap();
            backend.witness(b'C');
            let mut acknowledged = false;
            while !acknowledged {
                for message in fixture::next(&mut connection) {
                    acknowledged |= message.reply_serial == Some(cancellation);
                    operations.observe(message, &mut connection).unwrap();
                }
            }
            assert_eq!(operations.pending.len(), 1);
            assert!(received.try_recv().is_err());
            assert_eq!(sink.metadata().unwrap().len(), 0);
            assert!(
                std::path::Path::new(destination.to_str().unwrap()).is_file(),
                "stage custody survives Cancel ACK"
            );
            cancelled.set(true);
            backend.control.write_all(b"T").unwrap();
            while !operations.pending.is_empty() {
                for message in fixture::next(&mut connection) {
                    operations.observe(message, &mut connection).unwrap();
                }
            }
            let response = received.recv().unwrap().unwrap();
            let api = native::api::Api::load().unwrap();
            let failure = api.check_reply(&response.message).unwrap_err();
            assert_eq!(failure.kind, FailureKind::Cancelled);
            local_pull::NativeOutcome {
                total: response.total,
                failure: Some(failure),
            }
        },
        || cancelled.get(),
        |bytes, total| progress.push((bytes, total)),
    );
    assert_eq!(outcome.bytes, 0);
    assert_eq!(sink.metadata().unwrap().len(), 0);
    assert!(progress.is_empty());
    assert_eq!(outcome.failure.unwrap().kind, FailureKind::Cancelled);
    backend.finish();
}
#[test]
fn stale_callbacks_and_terminal_errors_cannot_certify_a_complete_prefix() {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let mut connection = Connection::from_peer(stream).unwrap();
    let callback = "/org/seeddesk/GVfs/enum1".to_owned();
    let (mut operations, received, serial) = admitted(
        &mut connection,
        ":1.5",
        Kind::Enumeration,
        "Enumerate",
        vec![],
        Some(callback.clone()),
    );
    let mut info =
        Message::call("us", &callback, "org.gtk.vfs.Enumerator", "GotInfo").with_body(vec![
            Value::Array {
                element: "a(suv)".into(),
                items: vec![fixture::info()],
            },
        ]);
    info.sender = Some(":1.5".into());
    info.serial = 2;
    operations.observe(info, &mut connection).unwrap();
    assert_eq!(operations.pending[&serial].entries.len(), 1);
    let mut stale = Message::call(
        "us",
        "/org/seeddesk/GVfs/retired",
        "org.gtk.vfs.Enumerator",
        "Done",
    );
    stale.sender = Some(":1.5".into());
    stale.serial = 3;
    operations.observe(stale, &mut connection).unwrap();
    assert_eq!(operations.pending.len(), 1);
    let mut error = reply(serial, ":1.5", vec![Value::Str("private error".into())]);
    error.kind = MessageKind::Error;
    error.error_name = Some("org.freedesktop.DBus.Error.Failed".into());
    operations.observe(error, &mut connection).unwrap();
    let response = received.recv().unwrap().unwrap();
    assert_eq!(response.entries.len(), 1);
    assert_eq!(response.message.kind, MessageKind::Error);
}

#[test]
fn cancel_admission_precedes_worker_forget_and_late_cancel_cannot_poison_work() {
    use std::{collections::BTreeSet, thread};
    let handle = fixture::handle(1);
    let active = Arc::new(Mutex::new(BTreeSet::from([handle.clone()])));
    let cancelled = Arc::new(Mutex::new(BTreeSet::new()));
    let (sender, received) = mpsc::sync_channel(32).unwrap();
    let (output, _output) = native::output_channel(1);
    let client = Client {
        sender,
        registry: Arc::new(Mutex::new(lease_registry::Registry::new())),
        output,
    };
    let limit = bound("gvfs.fixture", 120);
    let (entered, entry) = mpsc::sync_channel(1).unwrap();
    let (release, released) = mpsc::sync_channel(1).unwrap();
    let (done, completed) = mpsc::sync_channel(2).unwrap();
    let cancelling = {
        let (active, cancelled, handle, client, limit, done) = (
            Arc::clone(&active),
            Arc::clone(&cancelled),
            handle.clone(),
            client.clone(),
            Arc::clone(&limit),
            done.clone(),
        );
        thread::spawn(move || {
            assert!(
                native::admit_cancellation(&active, &cancelled, &handle, || {
                    assert!(active.try_lock().is_err());
                    entered.send(()).unwrap();
                    released.recv_within(&*limit).unwrap().unwrap().unwrap();
                    client.cancel(handle.clone())
                })
                .unwrap()
            );
            done.send(()).unwrap();
        })
    };
    entry.recv_within(&*limit).unwrap().unwrap().unwrap();
    let (attempted, attempt) = mpsc::sync_channel(1).unwrap();
    let finishing = {
        let (active, cancelled, handle, client, done) = (
            Arc::clone(&active),
            Arc::clone(&cancelled),
            handle.clone(),
            client.clone(),
            done.clone(),
        );
        thread::spawn(move || {
            // Positive lock contention forces completion into the exact race
            // window; no scheduling delay or absence-of-progress assertion.
            assert!(active.try_lock().is_err());
            attempted.send(()).unwrap();
            active.lock().unwrap().remove(&handle);
            cancelled.lock().unwrap().remove(&handle);
            client.forget(handle);
            done.send(()).unwrap();
        })
    };
    attempt.recv_within(&*limit).unwrap().unwrap().unwrap();
    release.send(()).unwrap();
    for _ in 0..2 {
        completed.recv_within(&*limit).unwrap().unwrap().unwrap();
    }
    cancelling.join().unwrap();
    finishing.join().unwrap();
    let (stream, _peer) = UnixStream::pair().unwrap();
    let mut connection = Connection::from_peer(stream).unwrap();
    let mut operations = Operations::new();
    let Request::Cancel(queued) = received.recv_within(&*limit).unwrap().unwrap().unwrap() else {
        panic!("Cancel must be admitted before Forget");
    };
    assert_eq!(queued, handle);
    operations.cancel(&queued, &mut connection).unwrap();
    assert!(operations.cancelled.contains(&handle));
    let Request::Forget(queued) = received.recv_within(&*limit).unwrap().unwrap().unwrap() else {
        panic!("worker completion must retire the cancellation intent");
    };
    operations.forget(&queued);
    assert!(operations.cancelled.is_empty() && cancelled.lock().unwrap().is_empty());
    assert!(
        !native::admit_cancellation(&active, &cancelled, &handle, || {
            panic!("a completed worker cannot admit another cancellation")
        })
        .unwrap()
    );
    assert!(cancelled.lock().unwrap().is_empty());
    let (answer, _reply) = mpsc::sync_channel(1).unwrap();
    operations
        .admit(
            Call {
                lease: lease_registry::Lease {
                    key: tracker_protocol::Key {
                        owner: ":1.5".into(),
                        path: "/mount/1".into(),
                    },
                    base: "/".into(),
                    incarnation: 1,
                },
                member: "Pull",
                body: vec![],
                kind: Kind::Pull,
                callback: None,
                handle: Some(handle.clone()),
                bound: Arc::clone(&limit),
                answer,
            },
            &mut connection,
        )
        .unwrap();
    assert!(operations
        .pending
        .values()
        .all(|p| p.cancel_serial.is_none()));
    active.lock().unwrap().insert(handle.clone());
    assert!(native::admit_cancellation(&active, &cancelled, &handle, || Err(lost())).is_err());
    assert!(
        active.try_lock().is_ok(),
        "reporting admission failure must be unlocked"
    );
}
