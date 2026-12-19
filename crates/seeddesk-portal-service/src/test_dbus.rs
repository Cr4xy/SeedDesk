//! Shared crate-local D-Bus daemon, client, message, and policy-listener
//! fixtures for `seeddesk-portal-service` unit tests.

use crate::{
    dbus::{
        Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
        PROPERTIES_INTERFACE,
    },
    portal_dbus::{test_service, PolicyEndpoint, PORTAL_PATH},
};
use seeddesk_core::desktop_service;
use std::{
    os::fd::{AsRawFd, BorrowedFd},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

pub(crate) fn current_uid() -> u32 {
    // SAFETY: getuid always succeeds and reads no caller-provided memory.
    unsafe { libc::getuid() }
}

pub(crate) struct TestDbusDaemon {
    daemon: Child,
    directory: tempfile::TempDir,
}

impl TestDbusDaemon {
    #[track_caller]
    pub(crate) fn start() -> Self {
        let directory = tempfile::tempdir().expect("a directory for the bus socket");
        let socket = directory
            .path()
            .join(crate::dbus::TEST_SESSION_BUS_SOCKET_NAME);
        let daemon = Command::new("/usr/bin/dbus-daemon")
            .args([
                "--session",
                "--nofork",
                "--nopidfile",
                &format!("--address=unix:path={}", socket.display()),
            ])
            .env("XDG_RUNTIME_DIR", directory.path())
            .stdout(Stdio::null())
            .spawn()
            .expect("SeedDesk requires dbus-daemon, and so does this test");
        let bus = Self { daemon, directory };
        assert!(
            Connection::wait_until_listening(&bus.socket()),
            "the session bus never answered on its socket"
        );
        bus
    }

    pub(crate) fn directory(&self) -> &Path {
        self.directory.path()
    }

    pub(crate) fn socket(&self) -> PathBuf {
        self.directory
            .path()
            .join(crate::dbus::TEST_SESSION_BUS_SOCKET_NAME)
    }

    #[track_caller]
    pub(crate) fn open(&self) -> Connection {
        Connection::open(&self.socket(), current_uid()).expect("join the private session bus")
    }
}

impl Drop for TestDbusDaemon {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

#[track_caller]
pub(crate) fn wait_for_message(
    connection: &mut Connection,
    timeout: Duration,
    context: &str,
    predicate: impl Fn(&Message) -> bool,
) -> Message {
    let deadline = seeddesk_test_seal::hang_guard::deadline(timeout);
    while !seeddesk_test_seal::hang_guard::passed(deadline) {
        connection.flush().expect("write to the bus");
        if let Some(message) = connection
            .receive()
            .expect("read the bus")
            .into_iter()
            .find(&predicate)
        {
            return message;
        }
        if let Some(remaining) = seeddesk_test_seal::hang_guard::remaining(deadline) {
            connection.wait(Some(remaining));
        }
    }
    panic!("{context}");
}

#[track_caller]
pub(crate) fn wait_for_reply(
    connection: &mut Connection,
    serial: u32,
    timeout: Duration,
    context: &str,
) -> Message {
    wait_for_message(connection, timeout, context, |message| {
        message.reply_serial == Some(serial)
    })
}

#[track_caller]
pub(crate) fn ask(
    connection: &mut Connection,
    destination: &str,
    path: &str,
    interface: &str,
    member: &str,
    body: Vec<Value>,
) -> Message {
    let serial = connection
        .send(Message::call(destination, path, interface, member).with_body(body))
        .expect("send D-Bus method call");
    wait_for_reply(
        connection,
        serial,
        Duration::from_secs(20),
        "the D-Bus service never answered",
    )
}

#[track_caller]
pub(crate) fn wait_for_name_owner(connection: &mut Connection, name: &str, timeout: Duration) {
    let deadline = seeddesk_test_seal::hang_guard::deadline(timeout);
    loop {
        let reply = ask(
            connection,
            BUS_SERVICE,
            BUS_PATH,
            BUS_INTERFACE,
            "NameHasOwner",
            vec![Value::Str(name.to_owned())],
        );
        if reply.body.first() == Some(&Value::Bool(true)) {
            return;
        }
        // Each question is a round trip to the bus, which paces the asking.
        assert!(
            !seeddesk_test_seal::hang_guard::passed(deadline),
            "the service never took the bus name {name}"
        );
    }
}

#[track_caller]
pub(crate) fn request_name(connection: &mut Connection, name: &str, flags: u32) -> Message {
    let serial = connection
        .send(
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
                .with_body(vec![Value::Str(name.to_owned()), Value::Uint32(flags)]),
        )
        .expect("send RequestName");
    wait_for_reply(
        connection,
        serial,
        Duration::from_secs(60),
        "the private bus did not answer RequestName",
    )
}

#[track_caller]
pub(crate) fn add_match(connection: &mut Connection, rule: &str) {
    let serial = connection
        .send(
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch")
                .with_body(vec![Value::Str(rule.to_owned())]),
        )
        .expect("send AddMatch");
    let reply = wait_for_reply(
        connection,
        serial,
        Duration::from_secs(60),
        "the private bus did not answer AddMatch",
    );
    assert_eq!(reply.kind, MessageKind::MethodReturn, "AddMatch: {reply:?}");
}

#[track_caller]
pub(crate) fn query_sender_pid(connection: &mut Connection, sender: &str) -> u32 {
    let serial = connection
        .send(
            Message::call(
                BUS_SERVICE,
                BUS_PATH,
                BUS_INTERFACE,
                "GetConnectionUnixProcessID",
            )
            .with_body(vec![Value::Str(sender.to_owned())]),
        )
        .expect("send GetConnectionUnixProcessID");
    let reply = wait_for_reply(
        connection,
        serial,
        Duration::from_secs(60),
        "the private bus did not answer GetConnectionUnixProcessID",
    );
    assert_eq!(reply.kind, MessageKind::MethodReturn);
    assert_eq!(reply.sender.as_deref(), Some(BUS_SERVICE));
    match reply.body.as_slice() {
        [Value::Uint32(pid)] if *pid != 0 => *pid,
        other => panic!("unexpected GetConnectionUnixProcessID body: {other:?}"),
    }
}

#[track_caller]
pub(crate) fn poll_fd_readable(fd: BorrowedFd<'_>) -> bool {
    let mut descriptor = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: descriptor points to one initialized pollfd; timeout 0 observes
    // readiness without blocking or advancing time.
    let ready = unsafe { libc::poll(&raw mut descriptor, 1, 0) };
    assert!(ready >= 0);
    ready == 1 && descriptor.revents & libc::POLLIN != 0
}

pub(crate) fn object_call(
    sender: &str,
    serial: u32,
    path: &str,
    interface: &str,
    member: &str,
    body: Vec<Value>,
) -> Message {
    let mut call =
        Message::call("org.freedesktop.portal.Desktop", path, interface, member).with_body(body);
    call.sender = Some(sender.to_owned());
    call.serial = serial;
    call
}

pub(crate) fn portal_call(
    sender: &str,
    serial: u32,
    interface: &str,
    member: &str,
    body: Vec<Value>,
) -> Message {
    object_call(sender, serial, PORTAL_PATH, interface, member, body)
}

pub(crate) fn property_get(
    sender: &str,
    serial: u32,
    path: &str,
    interface: &str,
    property: &str,
) -> Message {
    object_call(
        sender,
        serial,
        path,
        PROPERTIES_INTERFACE,
        "Get",
        vec![
            Value::Str(interface.to_owned()),
            Value::Str(property.to_owned()),
        ],
    )
}

pub(crate) fn property_get_all(sender: &str, serial: u32, path: &str, interface: &str) -> Message {
    object_call(
        sender,
        serial,
        path,
        PROPERTIES_INTERFACE,
        "GetAll",
        vec![Value::Str(interface.to_owned())],
    )
}

pub(crate) struct PolicyServer {
    endpoint: PolicyEndpoint,
    stopped: Arc<AtomicBool>,
    on_stop: Option<Box<dyn FnOnce() + Send>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl PolicyServer {
    #[track_caller]
    pub(crate) fn start(
        purpose: &str,
        on_stop: Option<Box<dyn FnOnce() + Send>>,
        mut handle: impl FnMut(desktop_service::IncomingServiceCall) + Send + 'static,
    ) -> Self {
        let endpoint = test_service::endpoint_for(purpose);
        let uid = current_uid();
        let listener = desktop_service::bind_listener(endpoint.path(), uid).unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        let thread = thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let mut poll = libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: poll points to one initialized descriptor, bounded to 25 ms.
                if unsafe { libc::poll(&raw mut poll, 1, 25) } <= 0 {
                    continue;
                }
                let incoming = desktop_service::accept_call(&listener, uid).unwrap();
                handle(incoming);
            }
        });
        Self {
            endpoint,
            stopped,
            on_stop,
            thread: Some(thread),
        }
    }

    pub(crate) fn endpoint(&self) -> PolicyEndpoint {
        self.endpoint.clone()
    }
}

impl Drop for PolicyServer {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(on_stop) = self.on_stop.take() {
            on_stop();
        }
        self.thread.take().unwrap().join().unwrap();
    }
}
