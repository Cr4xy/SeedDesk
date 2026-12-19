use super::*;
use std::os::unix::{fs::symlink, net::UnixListener};

#[test]
fn original_socket_inode_stays_pinned_and_replacement_names_do_not_take_it_over() {
    let directory = tempfile::tempdir().unwrap();
    let root = File::open(directory.path()).unwrap();
    let listener = UnixListener::bind(directory.path().join("bus")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (socket, _pins) = open_socket(&root, b"/bus").unwrap();
    let original = FileIdentity::of(&socket.metadata().unwrap());
    fs::rename(
        directory.path().join("bus"),
        directory.path().join("old-bus"),
    )
    .unwrap();
    let replacement = UnixListener::bind(directory.path().join("bus")).unwrap();
    replacement.set_nonblocking(true).unwrap();
    let (current, _) = open_socket(&root, b"/bus").unwrap();
    assert_ne!(original, FileIdentity::of(&current.metadata().unwrap()));
    // descriptor-path: in-process the test connects through its own pinned socket inode
    let connected = UnixStream::connect(format!("/proc/self/fd/{}", socket.as_raw_fd())).unwrap();
    // connect has enqueued the socket before returning, so no thread schedule
    // or delay participates in proving which listener the pinned inode names.
    assert!(listener.accept().is_ok());
    assert_eq!(
        replacement.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(connected);
}

#[test]
fn daemon_root_walk_refuses_symlinks_non_sockets_and_parent_traversal() {
    let directory = tempfile::tempdir().unwrap();
    let root = File::open(directory.path()).unwrap();
    fs::create_dir(directory.path().join("real")).unwrap();
    let _listener = UnixListener::bind(directory.path().join("real/bus")).unwrap();
    symlink("real", directory.path().join("alias")).unwrap();
    symlink("real/bus", directory.path().join("linked-bus")).unwrap();
    seeddesk_atomic_file::write(directory.path().join("file"), b"not a bus").unwrap();
    assert!(open_socket(&root, b"/real/bus").is_ok());
    for path in [
        b"/alias/bus".as_slice(),
        b"/linked-bus",
        b"/file",
        b"/real/../real/bus",
        b"relative",
    ] {
        assert!(open_socket(&root, path).is_err());
    }
}

const TEST_GUID: &str = "0123456789abcdef0123456789abcdef";
const OTHER_GUID: &str = "fedcba9876543210fedcba9876543210";

fn get_id_call(serial: u32) -> Message {
    let mut call = Message::call(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetId",
    );
    call.serial = serial;
    call
}

fn get_id_reply(call: &Message, guid: &str) -> Message {
    let mut reply = Message::reply_to(call, vec![Value::Str(guid.into())]);
    reply.sender = Some("org.freedesktop.DBus".into());
    reply
}

#[test]
fn guid_reply_requires_exact_daemon_sender_shape_and_registered_incarnation() {
    let call = get_id_call(0);
    let mut reply = get_id_reply(&call, TEST_GUID);
    assert!(guid_matches(&reply, TEST_GUID));
    assert!(!guid_matches(&reply, OTHER_GUID));
    reply.sender = Some(":1.7".into());
    assert!(!guid_matches(&reply, TEST_GUID));
    reply.sender = Some("org.freedesktop.DBus".into());
    reply.kind = MessageKind::Signal;
    assert!(!guid_matches(&reply, TEST_GUID));
    reply.kind = MessageKind::MethodReturn;
    reply.body.push(Value::Str(TEST_GUID.into()));
    assert!(!guid_matches(&reply, TEST_GUID));
}

pub(crate) struct LiveFixture {
    _directory: tempfile::TempDir,
    _listener: UnixListener,
    client: EndOnDrop<OwnedFd>,
    pub(crate) proof: RegisteredBusIdentity,
}
impl LiveFixture {
    pub(crate) fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = fs::canonicalize(directory.path()).unwrap().join("bus");
        let listener = UnixListener::bind(&path).unwrap();
        let root = File::open("/").unwrap();
        let (socket, mut pins) = open_socket(&root, path.as_os_str().as_bytes()).unwrap();
        let metadata = socket.metadata().unwrap();
        let process = seeddesk_wait::Process::pin(std::process::id())
            .unwrap()
            .unwrap();
        let key = ProcessKey {
            pid: std::process::id(),
            start_ticks: process_start_ticks(std::process::id()).unwrap(),
        };
        let mut facts = ProcFacts {
            handles: vec![process.as_fd().try_clone_to_owned().unwrap()],
            protected_domains: Vec::new(),
        };
        let facts = facts.observe(key).unwrap();
        pins.extend(pin_domain(facts).unwrap());
        pins.push(File::open("/proc/self/exe").unwrap());
        let mut ends = [-1; 2];
        // SAFETY: ends holds both newly owned descriptors socketpair writes.
        let made = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                0,
                ends.as_mut_ptr(),
            )
        };
        assert_eq!(
            made,
            0,
            "registration control pair: {}",
            io::Error::last_os_error()
        );
        // SAFETY: the successful socketpair transferred these two descriptors.
        let (client, control) =
            unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
        let proof = RegisteredBusIdentity(
            Arc::new(RegisteredBus {
                owner: DesktopApplicationInstance::Launch { serial: 7 },
                binding: TransferBusBinding {
                    socket: path.as_os_str().as_bytes().to_vec(),
                    socket_device: metadata.dev(),
                    socket_inode: metadata.ino(),
                    daemon: ProcessReference {
                        pid: key.pid,
                        start_ticks: key.start_ticks,
                    },
                    executable: ExecutableIdentity {
                        device: facts.executable.device,
                        inode: facts.executable.inode,
                        path: fs::read_link("/proc/self/exe")
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .into(),
                    },
                    uid: facts.uid,
                    guid: TEST_GUID.into(),
                },
                launcher: facts,
                daemon: facts,
                launcher_process: process.as_fd().try_clone_to_owned().unwrap(),
                daemon_process: process.as_fd().try_clone_to_owned().unwrap(),
                control: EndOnDrop::new(control),
                root,
                socket,
                _pins: pins,
            }),
            None,
        );
        Self {
            _directory: directory,
            _listener: listener,
            client: EndOnDrop::new(client),
            proof,
        }
    }

    fn socket_path(&self) -> &Path {
        Path::new(OsStr::from_bytes(&self.proof.binding().socket))
    }

    fn registration(&self) -> Registration {
        Registration {
            socket: self.proof.binding().socket.clone(),
            guid: self.proof.binding().guid.clone(),
        }
    }

    fn install_probe_clock(&self) {
        let clock = crate::clock::harness::HarnessClock::install(self._directory.path());
        clock.opt_in_watchdog(crate::clock::Watchdog::named("unix_socket.connect"));
        clock.opt_in_watchdog(crate::clock::Watchdog::named(
            "desktop_service.bus_registration",
        ));
    }

    fn connect_probe_with_reply(&self, guid: &str) -> (UnixStream, EndOnDrop<Connection>, u32) {
        let stream = UnixStream::connect(self.socket_path()).unwrap();
        let (peer, _) = self._listener.accept().unwrap();
        let mut daemon = EndOnDrop::new(Connection::from_peer(peer).unwrap());
        let call = get_id_call(1);
        daemon.send_from_peer(get_id_reply(&call, guid)).unwrap();
        daemon.flush().unwrap();
        (stream, daemon, call.serial)
    }
}

#[test]
fn native_endpoint_clone_owns_its_pins_and_registration_end_is_an_event() {
    let fixture = LiveFixture::new();
    let proof = fixture.proof.clone();
    drop(fixture.proof);
    assert!(proof.revalidate());
    assert_eq!(
        proof.owner(),
        DesktopApplicationInstance::Launch { serial: 7 }
    );
    let inherited = fixture.client.try_clone().unwrap();
    drop(fixture.client);
    assert!(!proof.revalidate());
    let handles = proof
        .handles()
        .into_iter()
        .map(|handle| (handle, seeddesk_wait::Interest::Readable))
        .collect::<Vec<_>>();
    assert_eq!(
        seeddesk_wait::first_ready(&handles, &seeddesk_wait::Now).unwrap(),
        Some(0)
    );
    drop(inherited);
}

#[test]
fn native_endpoint_revalidation_refuses_a_replaced_published_socket() {
    let fixture = LiveFixture::new();
    assert!(fixture.proof.revalidate());
    let path = fixture.socket_path();
    fs::rename(path, path.with_file_name("old-bus")).unwrap();
    let _replacement = UnixListener::bind(path).unwrap();
    assert!(!fixture.proof.revalidate());
}

#[test]
fn transient_path_loss_never_replaces_an_endpoint_with_a_live_registration() {
    let fixture = LiveFixture::new();
    let old = fixture.proof.clone();
    assert!(!registration_slot_available(Some(&old)));
    let path = fixture.socket_path().to_path_buf();
    let saved = path.with_file_name("old-bus");
    fs::rename(&path, &saved).unwrap();
    assert!(!old.revalidate());
    assert!(!registration_slot_available(Some(&old)));
    fs::rename(&saved, &path).unwrap();
    assert!(old.revalidate());
    assert!(!registration_slot_available(Some(&old)));
    drop(fixture.client);
    assert!(registration_slot_available(Some(&old)));
    assert!(!old.revalidate());
    assert!(!fixture.proof.revalidate());
}

#[test]
fn successful_probe_consumption_before_ack_preserves_only_the_registration_lease() {
    seeddesk_test_seal::seal_test!();
    let fixture = LiveFixture::new();
    fixture.install_probe_clock();
    // This native fixture supplies the already authenticated bus state and
    // one GetId reply, without a fake bus thread or scheduling dependency.
    // verify_endpoint sends the first request on its adopted connection.
    let (stream, mut daemon, call_serial) =
        fixture.connect_probe_with_reply(&fixture.proof.binding().guid);
    let mut copies = [stream.try_clone().unwrap(), stream.try_clone().unwrap()];
    let transferred = EndOnDrop::new(stream.try_clone().unwrap());
    let mut producer = EndOnDrop::new(Connection::from_authenticated_stream(stream).unwrap());
    let held = fixture.proof.clone();
    verify_endpoint(&fixture.proof, transferred, &fixture.registration())
        .expect("the native probe verifies the registered endpoint");
    let verified = fixture.proof.clone();

    // The production EndOnDrop<Connection> has already shut down the shared
    // socket before returning. Every retained OFD observes that shutdown,
    // even though neither the producer Connection nor these copies was dropped.
    for copy in &mut copies {
        let mut byte = [0];
        assert_eq!(copy.read(&mut byte).unwrap(), 0);
        assert_eq!(
            copy.write(&[1]).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
    assert!(producer.receive().is_err());
    assert!(producer.is_closed());
    assert!(producer.receive().unwrap().is_empty());
    let requests = daemon.receive().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].kind, MessageKind::MethodCall);
    assert_eq!(requests[0].member.as_deref(), Some("GetId"));
    assert_eq!(requests[0].serial, call_serial);
    drop(producer);
    for proof in [&fixture.proof, &held, &verified] {
        assert!(proof.revalidate());
    }

    // Use the production acknowledgement writer/decoder on the independent
    // seqpacket control lease, after all probe copies have ended transport.
    desktop_service::answer_call(&verified.0.control, b"registered").unwrap();
    assert_eq!(
        desktop_service::harness_answer(&fixture.client).unwrap(),
        b"registered"
    );
    drop(copies);
    for proof in [&fixture.proof, &held, &verified] {
        assert!(proof.revalidate());
    }
    let inherited_control = fixture.client.try_clone().unwrap();
    drop(fixture.client);
    for proof in [&fixture.proof, &held, &verified] {
        assert!(!proof.revalidate());
        assert!(proof.withdrawn());
    }
    drop(inherited_control);
}

#[test]
fn refusal_classification_separates_busy_descriptors_and_permanent_verification_causes() {
    let refused = |kind, reason: &str| {
        LaunchBusAnswer::Refused(LaunchBusRefusal {
            kind,
            reason: reason.to_owned(),
        })
    };
    let cases = [
        (
            anyhow!("program startup is busy; try again once a launch finishes").context(format!(
                "application launch cause: {:?}",
                ApplicationLaunchFailureKind::Busy
            )),
            LaunchBusAnswer::Busy(LaunchBusRefusal {
                kind: LaunchBusRefusalKind::Busy,
                reason: LaunchBusRefusalKind::Busy.default_reason().to_owned(),
            }),
        ),
        (
            anyhow::Error::new(io::Error::from_raw_os_error(libc::EMFILE))
                .context("copy the caller's connection"),
            refused(
                LaunchBusRefusalKind::DescriptorsExhausted,
                LaunchBusRefusalKind::DescriptorsExhausted.default_reason(),
            ),
        ),
        (
            anyhow::Error::new(BusRegistrationRefusalCause {
                kind: LaunchBusRefusalKind::InvalidRegistration,
                reason: "the private bus registration request was malformed",
            }),
            refused(
                LaunchBusRefusalKind::InvalidRegistration,
                "the private bus registration request was malformed",
            ),
        ),
        // Descriptor exhaustion takes priority over a wrapping verification cause.
        (
            anyhow::Error::new(io::Error::from_raw_os_error(libc::EMFILE)).context(
                BusRegistrationRefusalCause {
                    kind: LaunchBusRefusalKind::VerificationFailed,
                    reason: "SeedDesk could not connect to the private bus socket",
                },
            ),
            refused(
                LaunchBusRefusalKind::DescriptorsExhausted,
                LaunchBusRefusalKind::DescriptorsExhausted.default_reason(),
            ),
        ),
    ];
    for (error, expected) in cases {
        assert_eq!(classify_bus_registration_refusal(&error), expected);
    }
}

#[test]
fn failed_endpoint_probe_keeps_control_open_until_refusal_answer_is_delivered() {
    seeddesk_test_seal::seal_test!();
    let fixture = LiveFixture::new();
    fixture.install_probe_clock();
    let (stream, _daemon, _) = fixture.connect_probe_with_reply(OTHER_GUID);
    let transferred = EndOnDrop::new(stream);

    let error = verify_endpoint(&fixture.proof, transferred, &fixture.registration())
        .expect_err("mismatched GUID must refuse registration");

    let refusal = classify_bus_registration_refusal(&error);
    assert_eq!(
        refusal,
        LaunchBusAnswer::Refused(LaunchBusRefusal {
            kind: LaunchBusRefusalKind::VerificationFailed,
            reason: "the private bus identity did not match the registration".to_owned(),
        })
    );
    send_bus_registration_refusal(&fixture.proof.0.control, &refusal);
    drop(fixture.proof);
    let raw = desktop_service::harness_answer(&fixture.client)
        .expect("registrar receives the explicit refusal answer instead of silent EOF");
    assert_eq!(LaunchBusAnswer::decode(&raw).unwrap(), refusal);
    assert!(
        desktop_service::connection_closed(&fixture.client),
        "control socket closes immediately after the refusal answer"
    );
}
