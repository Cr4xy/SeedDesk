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
                parts: None,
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
                parts: None,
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

/// One entry as its backend describes it.
fn described(attributes: Vec<(&str, u32, Value)>) -> Value {
    Value::Array {
        element: "(suv)".into(),
        items: attributes
            .into_iter()
            .map(|(key, status, value)| {
                Value::Struct(vec![
                    Value::Str(key.into()),
                    Value::Uint32(status),
                    Value::Variant(Box::new(value)),
                ])
            })
            .collect(),
    }
}
fn named(name: &str) -> Value {
    described(vec![(
        "standard::name",
        0,
        tracker_protocol::byte_string(name),
    )])
}
fn batch(callback: &str, serial: u32, items: Vec<Value>) -> Message {
    let mut info =
        Message::call("us", callback, "org.gtk.vfs.Enumerator", "GotInfo").with_body(vec![
            Value::Array {
                element: "a(suv)".into(),
                items,
            },
        ]);
    info.sender = Some(":1.5".into());
    info.serial = serial;
    info
}

#[test]
fn a_date_is_read_by_its_type_and_never_costs_the_entry_its_place() {
    for (date, expected) in [
        // GIO leaves every attribute it merely read at the status "unset".
        (Some((0, Value::Uint64(1_700_000_000))), Some(1_700_000_000)),
        (Some((1, Value::Uint64(1_700_000_000))), Some(1_700_000_000)),
        (Some((2, Value::Uint64(1_700_000_000))), None),
        (Some((0, Value::Uint64(0))), None),
        (Some((0, Value::Uint64(u64::MAX))), None),
        (Some((0, Value::Str("yesterday".into()))), None),
        (None, None),
    ] {
        let mut attributes = vec![
            ("standard::name", 0, tracker_protocol::byte_string("a.jpg")),
            ("standard::size", 0, Value::Uint64(7)),
        ];
        let case = format!("{date:?}");
        attributes.extend(date.map(|(status, value)| ("time::modified", status, value)));
        let entry = native_info::entry(&described(attributes)).expect(&case);
        assert_eq!(entry.modified, expected, "{case}");
        assert_eq!((entry.name.as_str(), entry.size), ("a.jpg", Some(7)));
    }
    assert!(native_info::ATTRIBUTES
        .split(',')
        .any(|key| key == "time::modified"));
    let refused = described(vec![
        ("standard::name", 0, tracker_protocol::byte_string("a.jpg")),
        ("standard::size", 2, Value::Uint64(7)),
    ]);
    assert!(native_info::entry(&refused).is_err());
}

#[test]
fn a_listing_of_any_length_passes_the_actor_in_batches_without_one_lost() {
    const BATCHES: usize = 300;
    const EACH: usize = 100;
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
    // Nobody receives while the backend talks, so the channel fills up.
    let (parts, arriving) = mpsc::sync_channel(2).unwrap();
    operations.pending.get_mut(&serial).unwrap().call.parts = Some(parts);
    for at in 0..BATCHES {
        let items = (0..EACH).map(|i| named(&format!("IMG_{at}_{i}.jpg")));
        let message = batch(&callback, 2 + at as u32, items.collect());
        operations.observe(message, &mut connection).unwrap();
    }
    let mut done = Message::call("us", &callback, "org.gtk.vfs.Enumerator", "Done");
    done.sender = Some(":1.5".into());
    done.serial = 1000;
    operations.observe(done, &mut connection).unwrap();
    operations
        .observe(reply(serial, ":1.5", vec![]), &mut connection)
        .unwrap();
    assert!(operations.pending.is_empty());
    let mut names = Vec::new();
    assert!(receive_parts(&arriving, Duration::ZERO, |entries| {
        names.extend(entries.into_iter().flatten().map(|entry| entry.name));
    }));
    assert_eq!(names.len(), 2 * EACH, "two batches fitted the channel");
    let response = received.try_recv().unwrap().unwrap();
    assert!(response.local_failure.is_none());
    names.extend(response.entries.into_iter().map(|entry| entry.name));
    assert_eq!(names.len(), BATCHES * EACH);
    assert_eq!(names[0], "IMG_0_0.jpg");
    assert_eq!(names.last().unwrap(), "IMG_299_99.jpg");
}

#[test]
fn a_name_sent_twice_is_still_noticed_after_its_batch_was_handed_on() {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let mut connection = Connection::from_peer(stream).unwrap();
    let callback = "/org/seeddesk/GVfs/enum1".to_owned();
    let (mut operations, _received, serial) = admitted(
        &mut connection,
        ":1.5",
        Kind::Enumeration,
        "Enumerate",
        vec![],
        Some(callback.clone()),
    );
    let (parts, arriving) = mpsc::sync_channel(2).unwrap();
    operations.pending.get_mut(&serial).unwrap().call.parts = Some(parts);
    for at in 2..4 {
        operations
            .observe(batch(&callback, at, vec![named("same")]), &mut connection)
            .unwrap();
    }
    assert_eq!(arriving.try_recv().unwrap().len(), 1);
    let pending = &operations.pending[&serial];
    assert!(pending.local_failure.is_some());
    assert!(pending.entries.is_empty());
}

#[test]
fn held_entries_are_handed_on_when_nothing_more_comes_and_pieces_fit_a_frame() {
    let entry = |name: String| Entry {
        display_name: name.clone(),
        name,
        kind: ObjectKind::File,
        size: None,
        modified: None,
    };
    let (parts, arriving) = mpsc::sync_channel(4).unwrap();
    parts.send(vec![entry("one".into())]).unwrap();
    parts.send(vec![entry("two".into())]).unwrap();
    drop(parts);
    let mut seen = Vec::new();
    assert!(receive_parts(&arriving, Duration::ZERO, |entries| {
        seen.push(entries.map(|entries| entries.len()));
    }));
    assert_eq!(seen, [Some(1), None, Some(1), None]);

    let mut pieces = Vec::new();
    let mut part = |entries: Vec<Entry>| pieces.push(entries);
    let mut gathered = native_info::Parts::default();
    // Every control character takes six bytes written out.
    let long = |at: usize| entry(format!("{at}{}", "\u{1}".repeat(4000)));
    gathered.add((0..40).map(long).collect(), &mut part);
    gathered.add(
        (0..300).map(|at| entry(at.to_string())).collect(),
        &mut part,
    );
    gathered.flush(&mut part);
    assert_eq!(pieces.iter().map(Vec::len).sum::<usize>(), 340);
    for piece in &pieces {
        assert!(!piece.is_empty() && piece.len() <= PAGE_SIZE);
        assert!(serde_json::to_vec(piece).unwrap().len() <= native_info::PART_BYTES + 2);
    }
}
