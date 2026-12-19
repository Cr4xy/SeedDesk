//! The broker's descriptor budget in a whole session: what it starts keeps the
//! login's limit, what an ended launch held comes back, and running out is
//! plain in the journal. The limit itself belongs to one process, and each
//! scenario has a process of its own.

use super::launches::StartedLaunch;
use super::*;
use seeddesk_core::descriptor_limit;
use std::os::fd::FromRawFd;

fn file_opener_launch(session: &mut HeadlessSession) -> StartedLaunch {
    let application = session.runtime.application_registry.applications["file-opener"]
        .spec
        .clone();
    let parameters = application
        .arguments
        .iter()
        .filter_map(|value| match value {
            crate::desktop_protocol::ApplicationValue::LaunchParameter { name, .. } => {
                Some((name.clone(), b"/tmp/probe".to_vec()))
            }
            _ => None,
        })
        .collect();
    session.launch_service_application("file-opener", parameters)
}

fn file_opener_session(start: HeadlessStart) -> HeadlessSession {
    HeadlessSession::start_with(start.application(launches::StandIn::generation("file-opener")))
}

fn display() -> [VirtualDisplay; 1] {
    [VirtualDisplay::new("Virtual-1", 800, 600)]
}

fn open_descriptors() -> usize {
    descriptor_limit::usage()
        .1
        .expect("this process can list its descriptors")
}

fn soft_limit_of(pid: u32) -> String {
    let limits = fs::read_to_string(format!("/proc/{pid}/limits")).unwrap();
    limits
        .lines()
        .find_map(|line| line.strip_prefix("Max open files"))
        .and_then(|values| values.split_whitespace().next())
        .unwrap_or_else(|| panic!("no descriptor limit in {limits}"))
        .to_owned()
}

/// Start one launch's genuine holder and original bus, give it a window, and end
/// both, up to the moment the broker has seen it end. Answers how many descriptors
/// this process held while the launch ran.
fn run_one_launch(session: &mut HeadlessSession) -> usize {
    let launch = file_opener_launch(session);
    let launcher = session.trusted_launcher(&launch);
    session.wait_for("the holder's bus to be registered", |session| {
        session.runtime.service_principal_relays.custody().1 == 1
    });
    let mut client = session.connect_launch(&launch);
    let _window = client.create_window(session, "Descriptor count", (320, 240), None);
    session.roundtrip(&mut client);
    let held = open_descriptors();
    drop(client);
    drop(launcher);
    let instance = DesktopApplicationInstance::Launch {
        serial: launch.serial,
    };
    session.wait_for("the broker to see the launch end", |session| {
        !session
            .runtime
            .application_children
            .iter()
            .any(|child| child.instance == instance)
    });
    held
}

/// Take descriptor numbers until one reaches `past`, or until the system
/// refuses another, whichever comes first.
fn take_descriptors(past: i32) -> Vec<OwnedFd> {
    let mut held = vec![OwnedFd::from(File::open("/dev/null").unwrap())];
    loop {
        // SAFETY: fcntl returns one new descriptor, owned here.
        let copy = unsafe { libc::fcntl(held[0].as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if copy < 0 {
            return held;
        }
        // SAFETY: fcntl just returned it, and nothing else owns it.
        held.push(unsafe { OwnedFd::from_raw_fd(copy) });
        if copy >= past {
            return held;
        }
    }
}

#[test]
fn an_ended_launch_gives_back_everything_the_broker_held_for_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = file_opener_session(HeadlessStart::new(&display()));
    // The first launch also makes what stays for the rest of the session.
    run_one_launch(&mut session);
    session.settle();
    assert_eq!(
        session.runtime.service_principal_relays.custody(),
        (0, 0),
        "custody outlived its launch until some later launch happens to prune it"
    );
    let baseline = open_descriptors();
    for _ in 0..6 {
        let held = run_one_launch(&mut session);
        assert!(
            held > baseline,
            "a running launch is seen in the count: {held} open, {baseline} without one"
        );
        eprintln!(
            "a launch with its window held {} descriptors",
            held - baseline
        );
        assert_eq!(session.runtime.service_principal_relays.custody(), (0, 0));
        // Connection teardown and the worker of a launch finish their own way;
        // a leak never reaches this, and ends at the session's hang guard.
        session.wait_for("the descriptor count to return", |_| {
            open_descriptors() <= baseline
        });
    }
}

/// The failure as it was met: a login's soft limit of 1024, with every number
/// below it taken by what the broker already holds, and a new application then
/// needing its private bus registered.
#[test]
fn a_launch_registers_its_bus_with_more_descriptors_open_than_the_login_limit() {
    seeddesk_test_seal::seal_test!();
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: each call touches exactly this structure, in this test's process.
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
        0
    );
    limit.rlim_cur = 1024;
    // SAFETY: as above.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
    descriptor_limit::raise_for_broker().unwrap();

    let mut session = file_opener_session(HeadlessStart::new(&display()).capture_logs());
    session.settle();
    let _held = take_descriptors(1100);

    let launch = file_opener_launch(&mut session);
    let launcher = session.trusted_launcher(&launch);
    session.wait_for("the holder's bus to be registered", |session| {
        session.runtime.service_principal_relays.custody().1 == 1
    });
    assert_eq!(
        session.logged("application_bus_registration_refused"),
        Vec::<serde_json::Value>::new()
    );
    assert_eq!(
        soft_limit_of(launcher.process),
        "1024",
        "the launch's holder"
    );
    assert_eq!(
        soft_limit_of(launcher.caller.pid),
        "1024",
        "the application the holder started"
    );
}

#[test]
fn what_a_raised_broker_starts_keeps_the_login_descriptor_limit() {
    seeddesk_test_seal::seal_test!();
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: each call touches exactly this structure, in this test's process.
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
        0
    );
    limit.rlim_cur = 1024;
    // SAFETY: as above.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
    let raised = descriptor_limit::raise_for_broker().unwrap();
    assert!(
        raised.soft > 1024,
        "this check needs a hard limit above 1024: {raised:?}"
    );
    assert_eq!(soft_limit_of(std::process::id()), raised.soft.to_string());

    let mut session = file_opener_session(HeadlessStart::new(&display()));
    assert_eq!(
        soft_limit_of(session.generation_process_id() as u32),
        "1024",
        "the desktop generation"
    );
    let launch = file_opener_launch(&mut session);
    let launcher = session.trusted_launcher(&launch);
    assert_eq!(
        soft_limit_of(launcher.process),
        "1024",
        "the launch's holder"
    );
    assert_eq!(
        soft_limit_of(launcher.caller.pid),
        "1024",
        "the application the holder started"
    );
    assert_eq!(soft_limit_of(std::process::id()), raised.soft.to_string());
}

fn seqpacket_pair() -> (OwnedFd, OwnedFd) {
    let mut ends = [-1; 2];
    // SAFETY: ends receives both newly owned descriptors from socketpair.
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
    // SAFETY: socketpair transferred both descriptors on success.
    unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) }
}

fn registration_call(pid: u32) -> (IncomingServiceCall, OwnedFd, UnixStream) {
    let (registrar, connection) = seqpacket_pair();
    let (bus, broker_side) = UnixStream::pair().unwrap();
    let body = serde_json::to_vec(&seeddesk_core::desktop_service::launch_bus::Registration {
        socket: b"/run/never-reached/bus".to_vec(),
        guid: "0123456789abcdef0123456789abcdef".to_owned(),
    })
    .unwrap();
    (
        IncomingServiceCall {
            connection,
            peer_pid: pid,
            delegated_pid: None,
            delegated_process: None,
            register_principal_relay: false,
            register_launch_bus: true,
            thread_authority: false,
            active_desktop: false,
            body,
            descriptor: Some(broker_side.into()),
        },
        registrar,
        bus,
    )
}

fn live_bus_registration_call(
    pid: u32,
    bus_socket: &Path,
    guid_override: Option<&str>,
) -> (
    IncomingServiceCall,
    OwnedFd,
    seeddesk_core::dbus::Connection,
) {
    use seeddesk_core::dbus::{Connection, Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: getuid reads this test account only.
    let uid = unsafe { libc::getuid() };
    let mut connection = Connection::open(bus_socket, uid).unwrap();
    let serial = connection
        .send(Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetId"))
        .unwrap();
    let reply = connection.await_reply(serial).unwrap();
    let [Value::Str(actual_guid)] = reply.body.as_slice() else {
        panic!("private bus returned no GUID: {reply:?}");
    };
    let guid = guid_override
        .map(str::to_owned)
        .unwrap_or_else(|| actual_guid.clone());
    // SAFETY: duplicate the live authenticated verification connection.
    let duplicate = unsafe { libc::fcntl(connection.fd(), libc::F_DUPFD_CLOEXEC, 3) };
    assert!(duplicate >= 0, "{}", io::Error::last_os_error());
    // SAFETY: fcntl transferred this new descriptor.
    let descriptor = unsafe { OwnedFd::from_raw_fd(duplicate) };
    let (registrar, control) = seqpacket_pair();
    let body = serde_json::to_vec(&seeddesk_core::desktop_service::launch_bus::Registration {
        socket: bus_socket.as_os_str().as_bytes().to_vec(),
        guid,
    })
    .unwrap();
    (
        IncomingServiceCall {
            connection: control,
            peer_pid: pid,
            delegated_pid: None,
            delegated_process: None,
            register_principal_relay: false,
            register_launch_bus: true,
            thread_authority: false,
            active_desktop: false,
            body,
            descriptor: Some(descriptor),
        },
        registrar,
        connection,
    )
}

#[test]
fn a_registration_refused_for_lack_of_descriptors_says_so() {
    seeddesk_test_seal::seal_test!();
    let mut session = file_opener_session(HeadlessStart::new(&display()).capture_logs());
    let launch = file_opener_launch(&mut session);
    let bus = session.private_bus(&launch);
    let pid = u32::try_from(bus.process_id()).unwrap();
    let identity = session
        .runtime
        .application_identity_for_process(pid)
        .expect("the launch's process belongs to the launch");
    let origin = DesktopServiceOrigin {
        service_context: BTreeMap::new(),
        peer: described_process(pid),
        installed_program: None,
        confined_application: None,
        delegated: None,
        bus_application_id: None,
    };
    let (call, registrar, _bus) = registration_call(pid);
    session.settle();

    // Nothing is left to open: lower the limit near what is open, then take
    // the rest. The broker's other threads are waiting by now, holding theirs.
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: each call touches exactly this structure, in this test's process.
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
        0
    );
    let ordinary = limit;
    limit.rlim_cur = (open_descriptors() + 16) as libc::rlim_t;
    // SAFETY: as above.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
    let held = take_descriptors(i32::MAX);
    assert!(descriptor_limit::exhausted_now());

    session
        .runtime
        .register_application_bus(call, &identity, &origin);

    drop(held);
    // SAFETY: as above.
    assert_eq!(
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &ordinary) },
        0
    );

    let raw = desktop_service::harness_answer(&registrar)
        .expect("broker sends an explicit refusal even when descriptors are exhausted");
    let decoded = seeddesk_core::desktop_service::launch_bus::LaunchBusAnswer::decode(&raw)
        .expect("refusal answer decodes cleanly");
    assert_eq!(
        decoded,
        seeddesk_core::desktop_service::launch_bus::LaunchBusAnswer::Refused(
            seeddesk_core::desktop_service::launch_bus::LaunchBusRefusal {
                kind: seeddesk_core::desktop_service::launch_bus::LaunchBusRefusalKind::DescriptorsExhausted,
                reason: seeddesk_core::desktop_service::launch_bus::LaunchBusRefusalKind::DescriptorsExhausted
                    .default_reason()
                    .to_owned(),
            }
        )
    );
    assert!(desktop_service::connection_closed(&registrar));
    let logged = session.logged("application_bus_registration_refused");
    let [refused] = logged.as_slice() else {
        panic!("one refusal: {logged:?}");
    };
    assert_eq!(refused["reason"], "descriptors_exhausted");
    assert_eq!(refused["registration"], "bus");
    assert_eq!(refused["application_id"], "file-opener");
    assert_eq!(refused["descriptor_limit"], limit.rlim_cur);
    assert_eq!(refused["level"], "ERROR");
    let error = refused["error"].as_str().unwrap();
    assert!(
        error.contains("copy the caller's connection") && error.contains("os error 24"),
        "the failed step and the operating system's error: {error}"
    );
}

#[test]
fn a_bus_registration_refused_for_busy_launch_slots_answers_busy_and_succeeds_once_a_slot_frees() {
    use seeddesk_core::desktop_service::launch_bus::{
        LaunchBusAnswer, LaunchBusRefusal, LaunchBusRefusalKind,
    };
    seeddesk_test_seal::seal_test!();
    let mut session = file_opener_session(HeadlessStart::new(&display()).capture_logs());
    let launch = file_opener_launch(&mut session);
    let launcher = session.trusted_launcher(&launch);
    session.wait_for("the holder's bus to be registered", |session| {
        session.runtime.service_principal_relays.custody().1 == 1
    });
    let identity = session
        .runtime
        .application_identity_for_process(launcher.process)
        .expect("the holder belongs to the launch");
    assert!(session
        .runtime
        .clear_registered_bus_endpoint_for_test(identity.instance));
    assert_eq!(session.runtime.service_principal_relays.custody().1, 0);
    let origin = DesktopServiceOrigin {
        service_context: BTreeMap::new(),
        peer: described_process(launcher.process),
        installed_program: None,
        confined_application: None,
        delegated: None,
        bus_application_id: None,
    };

    let mut slots = (0..16)
        .map(|_| BrokerLaunchSlot::claim().unwrap())
        .collect::<Vec<_>>();
    let (busy_call, busy_registrar, _busy_bus_connection) =
        live_bus_registration_call(launcher.process, &launcher.socket, None);
    session
        .runtime
        .register_application_bus(busy_call, &identity, &origin);
    let busy_raw = desktop_service::harness_answer(&busy_registrar)
        .expect("busy launch slots must return an explicit busy answer instead of silent EOF");
    assert_eq!(
        LaunchBusAnswer::decode(&busy_raw).unwrap(),
        LaunchBusAnswer::Busy(LaunchBusRefusal {
            kind: LaunchBusRefusalKind::Busy,
            reason: LaunchBusRefusalKind::Busy.default_reason().to_owned(),
        })
    );
    assert!(desktop_service::connection_closed(&busy_registrar));
    assert_eq!(session.runtime.service_principal_relays.custody().1, 0);
    let logged = session.logged("application_bus_registration_refused");
    assert_eq!(logged.len(), 1, "expected one busy refusal log: {logged:?}");
    assert!(
        logged[0]["error"]
            .as_str()
            .is_some_and(|message| message.contains("program startup is busy")),
        "busy refusal journal entry should record launch-slot contention: {:?}",
        logged[0]
    );

    // Freeing one launch worker slot allows the retry to complete registration.
    drop(slots.pop());
    let (retry_call, retry_registrar, _retry_bus_connection) =
        live_bus_registration_call(launcher.process, &launcher.socket, None);
    session
        .runtime
        .register_application_bus(retry_call, &identity, &origin);
    session.settle();
    let ok_raw = desktop_service::harness_answer(&retry_registrar)
        .expect("retry after a slot frees must receive a positive acknowledgement");
    assert_eq!(
        LaunchBusAnswer::decode(&ok_raw).unwrap(),
        LaunchBusAnswer::Registered
    );
    assert!(!desktop_service::connection_closed(&retry_registrar));
    assert_eq!(session.runtime.service_principal_relays.custody().1, 1);
    drop(slots);
    drop(retry_registrar);
    drop(launcher);
}

#[test]
fn an_async_bus_verification_refusal_answers_explicitly_instead_of_closing_without_reply() {
    use seeddesk_core::desktop_service::launch_bus::{
        LaunchBusAnswer, LaunchBusRefusal, LaunchBusRefusalKind,
    };
    seeddesk_test_seal::seal_test!();
    let mut session = file_opener_session(HeadlessStart::new(&display()).capture_logs());
    let launch = file_opener_launch(&mut session);
    let launcher = session.trusted_launcher(&launch);
    session.wait_for("the holder's bus to be registered", |session| {
        session.runtime.service_principal_relays.custody().1 == 1
    });
    let identity = session
        .runtime
        .application_identity_for_process(launcher.process)
        .expect("the holder belongs to the launch");
    assert!(session
        .runtime
        .clear_registered_bus_endpoint_for_test(identity.instance));
    assert_eq!(session.runtime.service_principal_relays.custody().1, 0);
    let origin = DesktopServiceOrigin {
        service_context: BTreeMap::new(),
        peer: described_process(launcher.process),
        installed_program: None,
        confined_application: None,
        delegated: None,
        bus_application_id: None,
    };

    // Pass a valid-format GUID that does not match the live bus daemon's GetId
    // reply so preparation and worker startup succeed, and async verification refuses.
    let wrong_guid = "00000000000000000000000000000000";
    let (call, registrar, _bus_connection) =
        live_bus_registration_call(launcher.process, &launcher.socket, Some(wrong_guid));
    session
        .runtime
        .register_application_bus(call, &identity, &origin);
    session.settle();

    let raw = desktop_service::harness_answer(&registrar)
        .expect("async verification failure must send an explicit refusal instead of silent EOF");
    assert_eq!(
        LaunchBusAnswer::decode(&raw).unwrap(),
        LaunchBusAnswer::Refused(LaunchBusRefusal {
            kind: LaunchBusRefusalKind::VerificationFailed,
            reason: "the private bus identity did not match the registration".to_owned(),
        })
    );
    assert!(desktop_service::connection_closed(&registrar));
    assert_eq!(session.runtime.service_principal_relays.custody().1, 0);
    let logged = session.logged("application_bus_registration_refused");
    assert_eq!(
        logged.len(),
        1,
        "expected one async verification refusal log: {logged:?}"
    );
    drop(launcher);
}
