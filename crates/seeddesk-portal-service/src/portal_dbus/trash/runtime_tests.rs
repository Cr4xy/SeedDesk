//! Real private transports and disposable persistent storage. Policy replies
//! are fixtures; the actual generation/broker authentication is not simulated
//! as a claim of end-to-end launch authentication.
use super::relay_tests::{accepted, answer, PolicyFixture};
use super::*;
use crate::portal_trash::{Notice, NoticeKind, Operation, Reply, StorageConfiguration};
use seeddesk_filesystem::trash as storage;
use std::{
    fs,
    io::Write,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
};

fn configuration(root: &std::path::Path) -> StorageConfiguration {
    StorageConfiguration {
        data_home: root.join("data").as_os_str().as_bytes().to_vec(),
        // SAFETY: getuid only reads this process's uid.
        uid: unsafe { libc::getuid() },
        deletion_date: "2026-10-16T12:34:56".into(),
    }
}

#[test]
fn public_service_moves_a_persistent_raw_file_over_the_private_bus() {
    seeddesk_test_seal::seal_test!(persistent_filesystem);
    use crate::dbus::Connection;
    let root = seeddesk_test_seal::persistent_filesystem();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let source = root.join(std::ffi::OsStr::from_bytes(b"source-\xff (deleted)"));
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&source)
        .unwrap();
    file.write_all(b"private persistent original").unwrap();
    let identity = seeddesk_filesystem::entry::FileIdentity::read_fd(&file).unwrap();
    let context = configuration(&root);
    let expected_home = context.context().unwrap();
    let mut policy = PolicyFixture::start(move |listener, uid| {
        let (begin, operation) = accepted(&listener, uid);
        assert!(matches!(operation, Operation::Begin { .. }));
        assert_eq!(begin.delegated_pid, Some(std::process::id()));
        answer(&begin, Reply::Begun { lease: 7 });
        let (config, operation) = accepted(&listener, uid);
        assert!(matches!(operation, Operation::Configuration));
        assert_eq!(config.delegated_pid, begin.delegated_pid);
        answer(&config, Reply::Configuration { context });
        let (commit, operation) = accepted(&listener, uid);
        assert!(matches!(operation, Operation::Commit { lease: 7 }));
        assert_eq!(commit.delegated_pid, begin.delegated_pid);
        answer(&commit, Reply::Accepted);
        let (finish, operation) = accepted(&listener, uid);
        assert!(matches!(
            operation,
            Operation::Finish {
                lease: 7,
                completion: Completion::Moved,
                ..
            }
        ));
        assert_eq!(finish.delegated_pid, None);
        answer(&finish, Reply::Finished);
    });
    let bus = crate::test_dbus::TestDbusDaemon::start();
    let uid = expected_home.uid();
    let mut connection = Connection::open(&bus.socket(), uid).unwrap();
    let portal_name = "org.freedesktop.portal.Desktop";
    assert_eq!(
        crate::test_dbus::request_name(&mut connection, portal_name, 0).body,
        vec![Value::Uint32(1)]
    );
    let mut client = Connection::open(&bus.socket(), uid).unwrap();
    let mut service = super::super::super::PortalService::new(policy.endpoint());
    let queued = Arc::new(Mutex::new(VecDeque::new()));
    service.trash.manual = Some(queued.clone());

    // Exercise the actual Properties hub, not a fixture version reply.
    for member in ["Get", "GetAll"] {
        let mut body = vec![Value::Str(INTERFACE.into())];
        if member == "Get" {
            body.push(Value::Str("version".into()));
        }
        let serial = client
            .send(
                Message::call(
                    portal_name,
                    PORTAL_PATH,
                    crate::dbus::PROPERTIES_INTERFACE,
                    member,
                )
                .with_body(body),
            )
            .unwrap();
        client.flush().unwrap();
        let incoming = bus_message(&mut connection, |m| {
            m.is(crate::dbus::PROPERTIES_INTERFACE, member)
        });
        let reply = service.handle_from(&incoming, None).unwrap().pop().unwrap();
        assert!(reply.error_name.is_none());
        if member == "Get" {
            assert_eq!(reply.body, vec![Value::Variant(Box::new(Value::Uint32(1)))]);
        }
        connection.send(reply).unwrap();
        connection.flush().unwrap();
        assert!(bus_message(&mut client, |m| m.reply_serial == Some(serial))
            .error_name
            .is_none());
    }
    let xml = crate::appearance::public_introspection();
    assert_eq!(
        xml.matches("<interface name=\"org.freedesktop.portal.Trash\">")
            .count(),
        1
    );
    assert!(xml.contains(INTROSPECTION));

    let mut call = Message::call(portal_name, PORTAL_PATH, INTERFACE, "TrashFile");
    call.attach_unix_fd(File::open(&root).unwrap().into())
        .unwrap();
    let selected = call.attach_unix_fd(file.into()).unwrap();
    call.body = vec![selected];
    let serial = client.send(call).unwrap();
    client.flush().unwrap();
    let incoming = bus_message(&mut connection, |m| m.is(INTERFACE, "TrashFile"));
    assert!(super::super::super::requires_caller_pid(&incoming));
    let pid =
        crate::test_dbus::query_sender_pid(&mut connection, incoming.sender.as_deref().unwrap());
    assert_eq!(pid, std::process::id());
    assert!(service
        .handle_from(&incoming, Some(pid))
        .unwrap()
        .is_empty());
    queued.lock().unwrap().pop_front().unwrap().run();
    let reply = service.poll().pop().unwrap();
    result(&reply, 1, serial, client.unique_name());
    connection.send(reply).unwrap();
    connection.flush().unwrap();
    assert_eq!(
        bus_message(&mut client, |m| m.reply_serial == Some(serial)).body,
        vec![Value::Uint32(1)]
    );
    assert!(service.poll().is_empty());
    assert_eq!(service.wait_duration(), None);
    assert!(!source.exists());
    let payloads: Vec<_> = fs::read_dir(expected_home.data_home().join("Trash/files"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(payloads.len(), 1);
    assert_eq!(
        fs::read(&payloads[0]).unwrap(),
        b"private persistent original"
    );
    assert_eq!(
        seeddesk_filesystem::entry::FileIdentity::read_fd(&File::open(&payloads[0]).unwrap())
            .unwrap(),
        identity
    );
    let metadata = fs::read_dir(expected_home.data_home().join("Trash/info"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let metadata = fs::read_to_string(metadata).unwrap();
    assert!(metadata.contains("%FF"));
    assert!(metadata.contains("DeletionDate=2026-10-16T12:34:56"));
    policy.finish();
    // SAFETY: both sockets are owned disposable connections.
    unsafe {
        libc::shutdown(client.fd(), libc::SHUT_RDWR);
        libc::shutdown(connection.fd(), libc::SHUT_RDWR);
    }
    client.close();
    connection.close();
}

fn real_recorded(root: &std::path::Path) -> Outcome {
    fs::create_dir_all(root).unwrap();
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    let path = root.join("source");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    file.write_all(b"pinned receipt").unwrap();
    let resource =
        crate::portal_documents::trash_resource::resolve(std::process::id(), file.into()).unwrap();
    native::recorded(storage::put_checked(
        resource.entry(),
        &configuration(root).context().unwrap(),
        &std::sync::atomic::AtomicBool::new(false),
    ))
}

struct OneOutcome(Mutex<Option<Outcome>>, bool);
impl Runner for OneOutcome {
    fn run(&self, _: Input, _: &Control) -> Settlement {
        Settlement {
            outcome: self.0.lock().unwrap().take().unwrap(),
            accounted: self.1,
        }
    }
}

#[test]
fn real_receipts_survive_terminal_ack_unknown_locations_and_lost_accounting() {
    seeddesk_test_seal::seal_test!(persistent_filesystem);
    let root = seeddesk_test_seal::persistent_filesystem();
    for (index, completion, accounted, unknown_source, unknown_payload) in [
        (0, Completion::RecoveryRequired, true, false, false),
        (1, Completion::Moved, false, false, false),
        (2, Completion::Moved, true, true, false),
        (3, Completion::Moved, true, false, true),
        (4, Completion::Restored, false, false, false),
    ] {
        let Outcome::Recorded { receipt, .. } = real_recorded(&root.join(index.to_string())) else {
            panic!("real move receipt")
        };
        let weak = Arc::downgrade(&receipt);
        let observations = native::Observations {
            source: if unknown_source {
                Err(storage::Error::RecoveryUnavailable)
            } else {
                receipt.source.observe()
            },
            payload: if unknown_payload {
                Err(storage::Error::RecoveryUnavailable)
            } else {
                receipt.payload.observe()
            },
            metadata: receipt.metadata.observe(),
        };
        // A later failed observation must never erase the separate successful
        // postrename pin, or claim it is an atomic rename receipt.
        assert!(matches!(
            receipt.payload_evidence,
            storage::PayloadEvidence::Observed(_)
        ));
        let outcome = Outcome::Recorded {
            completion,
            receipt,
            observations: Arc::new(observations),
            notice: (completion == Completion::Moved && (unknown_source || unknown_payload))
                .then_some(Notice {
                    original: Vec::new(),
                    trash: None,
                    kind: NoticeKind::Durability,
                }),
        };
        let mut state = State::new(Arc::new(OneOutcome(Mutex::new(Some(outcome)), accounted)));
        let queued = Arc::new(Mutex::new(VecDeque::new()));
        state.manual = Some(queued.clone());
        let workers = Arc::new(AtomicUsize::new(0));
        assert!(state
            .handle(&file_call(1, ":1.11"), Some(std::process::id()), &workers)
            .unwrap()
            .is_empty());
        queued.lock().unwrap().pop_front().unwrap().run();
        result(
            &state.poll()[0],
            u32::from(completion == Completion::Moved),
            1,
            ":1.11",
        );
        assert_eq!(state.retained_count(), 1);
        assert_eq!(state.wait_duration(), None);
        assert!(weak.upgrade().is_some());
        assert_eq!(workers.load(Ordering::Acquire), 1);
        assert!(state.poll().is_empty());
        state.disconnect();
        assert!(weak.upgrade().is_some());
        drop(state);
        assert!(weak.upgrade().is_none());
        assert_eq!(workers.load(Ordering::Acquire), 0);
    }
    // Retained receipts also obey the helper's aggregate bound. The public
    // hub must subtract those terminal permits from its polling decision.
    let mut fixture = Fixture::new(real_recorded(&root.join("bounded")));
    fixture.runner.acknowledged.store(false, Ordering::Release);
    for serial in 1..=WORKERS as u32 {
        assert!(fixture.handle(&file_call(serial, ":1.11")).is_empty());
        fixture.run();
    }
    assert_eq!(fixture.state.poll().len(), WORKERS);
    assert_eq!(fixture.state.retained_count(), WORKERS);
    result(&fixture.handle(&file_call(99, ":1.11"))[0], 0, 99, ":1.11");
    let endpoint = tempfile::tempdir().unwrap();
    let mut service = super::super::super::PortalService::new(
        super::super::super::PolicyEndpoint::at(endpoint.path().join("unused-policy")),
    );
    service.trash = fixture.state;
    service.active_workers = fixture.workers;
    assert_eq!(service.wait_duration(), None);
    service.disconnect();
    assert_eq!(service.wait_duration(), None);
    drop(service);
}

#[test]
fn trash_configuration_and_state_drop_worker_join_contracts() {
    let pid = std::process::id();
    let root = tempfile::tempdir().unwrap();
    let expected = configuration(root.path());
    let supplied = expected.clone();
    let mut policy = PolicyFixture::start(move |listener, uid| {
        for index in 0..4 {
            let (call, operation) = accepted(&listener, uid);
            assert!(matches!(operation, Operation::Configuration));
            assert_eq!(call.delegated_pid, Some(pid));
            let mut context = supplied.clone();
            match index {
                1 => context.data_home = b"relative".to_vec(),
                2 => context.deletion_date.clear(),
                3 => {
                    answer(
                        &call,
                        Reply::Refused {
                            reason: crate::portal_trash::Refusal::InvalidState,
                        },
                    );
                    continue;
                }
                _ => {}
            }
            answer(&call, Reply::Configuration { context });
        }
    });
    let backend = native::Backend::new(policy.endpoint());
    let context = backend.context(pid).unwrap();
    assert_eq!(
        context.data_home().as_os_str().as_bytes(),
        expected.data_home
    );
    assert_eq!(context.uid(), expected.uid);
    assert_eq!(context.deletion_date(), expected.deletion_date);
    for _ in 0..3 {
        assert!(backend.context(pid).is_err());
    }
    assert!(!root.path().join("data").exists());
    policy.finish();

    struct Completed(Arc<AtomicUsize>);
    impl Runner for Completed {
        fn run(&self, _: Input, _: &Control) -> Settlement {
            self.0.fetch_add(1, Ordering::AcqRel);
            Settlement {
                outcome: Outcome::RecoveryRequired(None),
                accounted: true,
            }
        }
    }
    let (completed, workers) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let mut state = State::new(Arc::new(Completed(completed.clone())));
    for serial in 1..=WORKERS as u32 {
        assert!(state
            .handle(&file_call(serial, ":1.11"), Some(pid), &workers)
            .unwrap()
            .is_empty());
    }
    result(
        &state
            .handle(&file_call(99, ":1.11"), Some(pid), &workers)
            .unwrap()[0],
        0,
        99,
        ":1.11",
    );
    drop(state);
    assert_eq!(completed.load(Ordering::Acquire), WORKERS);
    assert_eq!(workers.load(Ordering::Acquire), 0);

    struct Blocked {
        entered: mpsc::SyncSender<()>,
        release: Mutex<mpsc::Receiver<()>>,
        finished: Arc<AtomicUsize>,
    }
    impl Runner for Blocked {
        fn run(&self, _: Input, control: &Control) -> Settlement {
            self.entered.send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
            assert!(control.cancelled());
            self.finished.store(1, Ordering::Release);
            Settlement {
                outcome: Outcome::NotMoved(None),
                accounted: true,
            }
        }
    }
    let ((entered, started), (release, released)) = (mpsc::sync_channel(1), mpsc::sync_channel(1));
    let finished = Arc::new(AtomicUsize::new(0));
    let blocked = Blocked {
        entered,
        release: Mutex::new(released),
        finished: finished.clone(),
    };
    let mut state = State::new(Arc::new(blocked));
    let workers = Arc::new(AtomicUsize::new(0));
    assert!(state
        .handle(&file_call(1, ":1.11"), Some(pid), &workers)
        .unwrap()
        .is_empty());
    started.recv().unwrap();
    state.disconnect();
    release.send(()).unwrap();
    drop(state);
    assert_eq!(finished.load(Ordering::Acquire), 1);
    assert_eq!(workers.load(Ordering::Acquire), 0);
}
