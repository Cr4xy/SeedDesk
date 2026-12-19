//! Bridges org.freedesktop.secrets on each app's private session bus (used to isolate apps and
//! Cinnamon portals/tray, which otherwise starts a locked per-bus keyring) to the unlocked login
//! keyring at one fixed destination, allowing only Secret Service interfaces, their Properties, and
//! Introspect/Ping.
//! Calls arriving before private-bus primary ownership wait in order and drop if lost; Prompt calls
//! always become Dismiss since no UI can verify a keyring password dialog.

use std::{
    collections::{HashMap, VecDeque},
    fs,
    os::fd::RawFd,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{bail, Context, Result};

use crate::{
    appearance,
    dbus::{Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE},
};

/// The argument that runs this binary as the bridge instead of as the desktop.
/// Only a service file this desktop wrote ever passes it.
pub const BRIDGE_ARGUMENT: &str = "--seeddesk-keyring";

/// The standard service applications use for passwords and other stored
/// secrets. It is both the private name this bridge owns and the one fixed
/// destination it permits on the login bus.
const SECRET_SERVICE_NAME: &str = "org.freedesktop.secrets";
/// The standard Secret Service prompt interface, where starting a provider
/// prompt is always turned into dismissing it.
const PROMPT_INTERFACE: &str = "org.freedesktop.Secret.Prompt";

/// Every interface whose calls the bridge forwards to the login keyring, and
/// how. This list is the whole of what a program reaches there: an interface
/// that is not in it, and a call that names none, is refused at the bridge.
const CARRIED_INTERFACES: [(&str, Carried); 8] = [
    ("org.freedesktop.Secret.Service", Carried::SecretService),
    ("org.freedesktop.Secret.Collection", Carried::SecretService),
    ("org.freedesktop.Secret.Item", Carried::SecretService),
    ("org.freedesktop.Secret.Session", Carried::SecretService),
    (PROMPT_INTERFACE, Carried::SecretService),
    ("org.freedesktop.DBus.Introspectable", Carried::Always),
    ("org.freedesktop.DBus.Peer", Carried::Always),
    (
        "org.freedesktop.DBus.Properties",
        Carried::PropertiesOfSecretService,
    ),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Carried {
    /// One of the standard Secret Service's own interfaces: every call, except
    /// on the prompt interface, where only `Prompt`, sent on as `Dismiss`, and
    /// `Dismiss` go through.
    SecretService,
    Always,
    /// Properties: only calls whose first argument names a Secret Service
    /// interface (`Get`, `GetAll` and `Set`).
    PropertiesOfSecretService,
}

/// The link a private bus's service file starts. It points at the running
/// generation through `/proc`, in the same way the appearance portal does.
const BRIDGE_EXECUTABLE: &str = "keyring";

/// A name request is answered from the bus's memory. This bounds a bus that
/// has stopped, not work that should take anywhere near this long.
const NAME_GRACE: Duration = Duration::from_secs(20);
const NAME_HANDOVER: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.keyring_name");
const PRIMARY_OWNER: i64 = 1;

/// Caps in-flight calls and pre-ownership queued calls per bridge at 4096.
/// The bus bounds queued bytes, so this independently stops a non-answering service from growing
/// relay bookkeeping without limit.
const MAX_PENDING_CALLS: usize = 4096;

/// The small part of an original call needed to put a login-bus reply back on
/// the connection that asked for it, and to address a prompt's `Completed`
/// signal to the waiting caller.
#[derive(Clone, Debug)]
struct Caller {
    serial: u32,
    sender: Option<String>,
    question: Option<String>,
}

/// The login session bus systemd exposes for this user. An application keeps
/// its private `XDG_RUNTIME_DIR`; naming this socket directly is what shares
/// the one service without sharing the directory or the rest of the bus.
fn login_bus_socket(uid: u32) -> PathBuf {
    PathBuf::from(format!("/run/user/{uid}/bus"))
}

/// Publishes the override only while a login session bus exists, and removes any service file left
/// by an earlier session.
/// Without a login bus, leaving the machine's service file first preserves per-bus keyring
/// activation.
pub fn publish(root: &Path, services: &Path, uid: u32) -> Result<()> {
    publish_for(root, services, &login_bus_socket(uid))
}

fn publish_for(root: &Path, services: &Path, login_bus: &Path) -> Result<()> {
    let service = services.join(format!("{SECRET_SERVICE_NAME}.service"));
    if !login_bus.exists() {
        match fs::remove_file(&service) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("remove the keyring bridge {}", service.display()));
            }
        }
        return Ok(());
    }

    let executable = root.join(BRIDGE_EXECUTABLE);
    let command = format!("{} {BRIDGE_ARGUMENT}", executable.display());
    if command.split_whitespace().count() != 2 {
        bail!(
            "the keyring bridge cannot be started from {}: a service file states its command as words",
            executable.display()
        );
    }

    let staged = root.join(format!("{BRIDGE_EXECUTABLE}.staged"));
    let _ = fs::remove_file(&staged);
    std::os::unix::fs::symlink(format!("/proc/{}/exe", std::process::id()), &staged)
        .with_context(|| format!("point {} at this generation", staged.display()))?;
    fs::rename(&staged, &executable)
        .with_context(|| format!("publish the keyring bridge at {}", executable.display()))?;

    let stated = format!("[D-BUS Service]\nName={SECRET_SERVICE_NAME}\nExec={command}\n");
    if fs::read_to_string(&service).ok().as_deref() != Some(stated.as_str()) {
        seeddesk_atomic_file::write(&service, &stated)
            .with_context(|| format!("write the service file {}", service.display()))?;
    }
    Ok(())
}

pub fn serve() -> Result<()> {
    let address = std::env::var("DBUS_STARTER_ADDRESS")
        .context("the keyring bridge is started by a message bus, and no bus named itself")?;
    // SAFETY: getuid always succeeds and reads nothing outside the caller.
    let uid = unsafe { libc::getuid() };
    serve_on(
        &appearance::socket_of(&address)?,
        &login_bus_socket(uid),
        uid,
    )
}

fn serve_on(private_socket: &Path, login_socket: &Path, uid: u32) -> Result<()> {
    let mut private = Connection::open(private_socket, uid)
        .context("join the private session bus that asked for the keyring")?;
    // Ask for the name at once, so the bus's answer is on its way while the
    // login bus is consulted.
    let requested = request_name(&mut private)?;
    let login = Connection::open(login_socket, uid)
        .context("join the login session bus that owns the unlocked keyring")?;
    relay(private, requested, login)
}

fn request_name(private: &mut Connection) -> Result<u32> {
    private.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName").with_body(vec![
            Value::Str(SECRET_SERVICE_NAME.to_owned()),
            Value::Uint32(0),
        ]),
    )
}

fn relay(mut private: Connection, requested: u32, mut login: Connection) -> Result<()> {
    // Reuse the login bus's running keyring even without an activation file.
    // If it is absent, read its owner only after activation has answered.
    let mut secret_owner = start_secret_service(&mut login)?;

    // Broadcast signals need an explicit match. Signals sent directly to this
    // connection arrive without one; those are used by Secret Service prompts.
    login.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch").with_body(vec![
            Value::Str(format!("type='signal',sender='{SECRET_SERVICE_NAME}'")),
        ]),
    )?;
    // Track a keyring that is deliberately replaced while this application is
    // still running. The signal comes from the bus itself and carries no user
    // content: name, old owner, new owner.
    login.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch").with_body(vec![
            Value::Str(format!(
                "type='signal',sender='{BUS_SERVICE}',interface='{BUS_INTERFACE}',member='NameOwnerChanged',arg0='{SECRET_SERVICE_NAME}'"
            )),
        ]),
    )?;

    let mut owned = false;
    let deadline = NAME_HANDOVER.deadline(NAME_GRACE);
    let mut pending = HashMap::<u32, Caller>::new();
    // Calls that arrived before the bus confirmed the name. None of them is
    // answered or relayed until it has; a refusal ends the bridge with them.
    let mut held = VecDeque::<Message>::new();
    loop {
        private.flush().context("write the private session bus")?;
        login.flush().context("write the login session bus")?;

        let from_private = match private.receive() {
            Ok(messages) => messages,
            Err(error) if owned => {
                eprintln!("keyring_private_bus_ended reason={error:#}");
                return Ok(());
            }
            Err(error) => return Err(error).context("read the private session bus"),
        };
        for message in from_private {
            if message.reply_serial == Some(requested) {
                owned = holds_name(&message)?;
                for call in std::mem::take(&mut held) {
                    relay_call(&mut private, &mut login, &mut pending, call)?;
                }
            } else if message.kind == MessageKind::MethodCall {
                if owned {
                    relay_call(&mut private, &mut login, &mut pending, message)?;
                } else if held.len() < MAX_PENDING_CALLS {
                    held.push_back(message);
                } else if message.expects_reply() {
                    private.send(Message::error_to(
                        &message,
                        "org.freedesktop.DBus.Error.LimitsExceeded",
                        "too many keyring calls are waiting for the keyring to start",
                    ))?;
                }
            }
        }

        let from_login = login
            .receive()
            .context("read the login session bus that owns the unlocked keyring")?;
        for message in from_login {
            match message.kind {
                MessageKind::MethodReturn | MessageKind::Error => {
                    if let Some(caller) = message
                        .reply_serial
                        .and_then(|serial| pending.remove(&serial))
                    {
                        return_reply(&mut private, message, caller)?;
                    }
                }
                MessageKind::Signal => {
                    if let Some(owner) = owner_changed(&message) {
                        secret_owner = owner.to_owned();
                    } else if message.sender.as_deref() == Some(secret_owner.as_str()) {
                        forward_signal(&mut private, &pending, message)?;
                    }
                }
                MessageKind::MethodCall => {
                    // Secret Service uses replies and signals, never callbacks into clients.
                    // Refusing inbound method calls from the login bus prevents routing to
                    // arbitrary objects an app exports on its private bus.
                    login.send(Message::error_to(
                        &message,
                        "org.freedesktop.DBus.Error.UnknownMethod",
                        "the keyring bridge does not expose application objects",
                    ))?;
                }
            }
        }

        if !owned && NAME_HANDOVER.expired(deadline) {
            bail!("the private session bus never handed the keyring bridge its name");
        }
        private.flush().context("write the private session bus")?;
        login.flush().context("write the login session bus")?;
        wait_for_buses(
            &private,
            &login,
            if owned { None } else { Some(NAME_GRACE) },
        );
    }
}

/// Sends a call on to the login keyring, refuses it when it is not part of the
/// standard Secret Service, and turns a call that would start a question into
/// one that dismisses it. Only called once the bridge owns its name.
fn relay_call(
    private: &mut Connection,
    login: &mut Connection,
    pending: &mut HashMap<u32, Caller>,
    mut call: Message,
) -> Result<()> {
    if !carried(&call) {
        // Whatever else the login keyring's owner offers on its connection
        // is not part of the Secret Service and stays out of reach. The text
        // is plain because programs show it in their error dialogs.
        if call.expects_reply() {
            private.send(Message::error_to(
                &call,
                "org.freedesktop.DBus.Error.UnknownInterface",
                "SeedDesk passes on only the standard keyring functions.",
            ))?;
        }
        return Ok(());
    }
    if !dismiss_question(&mut call) {
        if call.expects_reply() {
            private.send(Message::error_to(
                &call,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "SeedDesk passes on only the standard keyring functions.",
            ))?;
        }
        return Ok(());
    }
    forward_call(private, login, pending, call)
}

/// Handles calls on [`PROMPT_INTERFACE`]: turns `Prompt` into `Dismiss` with an
/// empty body so no provider prompt ever starts, leaves `Dismiss` unchanged,
/// and refuses any other member. Non-prompt calls pass through untouched.
fn dismiss_question(call: &mut Message) -> bool {
    if call.interface.as_deref() != Some(PROMPT_INTERFACE) {
        return true;
    }
    match call.member.as_deref() {
        Some("Prompt") => {
            // Rebuilding as a fresh call drops any arguments and attached file
            // descriptors while keeping path, serial, reply flag and sender.
            let mut dismiss = Message::call(
                SECRET_SERVICE_NAME,
                call.path.as_deref().unwrap_or_default(),
                PROMPT_INTERFACE,
                "Dismiss",
            );
            dismiss.flags = call.flags;
            dismiss.serial = call.serial;
            dismiss.path = call.path.clone();
            dismiss.sender = call.sender.clone();
            *call = dismiss;
            true
        }
        Some("Dismiss") => true,
        _ => false,
    }
}

/// Whether `call` belongs to the standard Secret Service: a call on one of its
/// interfaces, a Properties call naming one of them, or the bus's
/// introspection and ping. A call without an interface is never carried.
fn carried(call: &Message) -> bool {
    let carried_as = |name: &str| {
        CARRIED_INTERFACES
            .iter()
            .find(|(interface, _)| *interface == name)
            .map(|(_, carried)| *carried)
    };
    let Some(interface) = call.interface.as_deref() else {
        return false;
    };
    match carried_as(interface) {
        Some(Carried::SecretService | Carried::Always) => true,
        Some(Carried::PropertiesOfSecretService) => matches!(
            call.body.first(),
            Some(Value::Str(named)) if carried_as(named) == Some(Carried::SecretService)
        ),
        None => false,
    }
}

/// Makes sure the login bus's Secret Service is running and returns the unique
/// connection name whose signals this bridge is allowed to relay.
fn start_secret_service(login: &mut Connection) -> Result<String> {
    secret_service_owner_with(|request| {
        let serial = login.send(request)?;
        login.await_reply(serial)
    })
}

fn secret_service_owner_with(mut call: impl FnMut(Message) -> Result<Message>) -> Result<String> {
    // An owned name need not have an activation file. StartServiceByName can
    // refuse such a name even while its service is running, so ask first.
    let present = call(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "NameHasOwner")
            .with_body(vec![Value::Str(SECRET_SERVICE_NAME.to_owned())]),
    )
    .context("find whether the login session's Secret Service is running")?;
    let [Value::Bool(present)] = present.body.as_slice() else {
        bail!("the login bus did not say whether its Secret Service has an owner");
    };
    if !present {
        call(
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "StartServiceByName").with_body(
                vec![Value::Str(SECRET_SERVICE_NAME.to_owned()), Value::Uint32(0)],
            ),
        )
        .context("start the login session's Secret Service")?;
    }
    call(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
            .with_body(vec![Value::Str(SECRET_SERVICE_NAME.to_owned())]),
    )
    .context("find the login session's Secret Service")?
    .body
    .first()
    .and_then(Value::as_str)
    .map(ToOwned::to_owned)
    .context("the login bus named no owner for its Secret Service")
}

fn owner_changed(message: &Message) -> Option<&str> {
    (message.sender.as_deref() == Some(BUS_SERVICE)
        && message.is(BUS_INTERFACE, "NameOwnerChanged")
        && message.body.first().and_then(Value::as_str) == Some(SECRET_SERVICE_NAME))
    .then(|| message.body.get(2).and_then(Value::as_str))
    .flatten()
}

fn holds_name(reply: &Message) -> Result<bool> {
    if reply.kind == MessageKind::Error {
        bail!(
            "the private session bus refused the keyring bridge its name: {}",
            reply.error_name.clone().unwrap_or_default()
        );
    }
    if reply.body.first().and_then(Value::as_i64) != Some(PRIMARY_OWNER) {
        bail!("another service on the private session bus already owns the keyring name");
    }
    Ok(true)
}

/// Sends one private-bus call to the one permitted login-bus destination.
fn forward_call(
    private: &mut Connection,
    login: &mut Connection,
    pending: &mut HashMap<u32, Caller>,
    mut call: Message,
) -> Result<()> {
    let expects_reply = call.expects_reply();
    if expects_reply && pending.len() >= MAX_PENDING_CALLS {
        private.send(Message::error_to(
            &call,
            "org.freedesktop.DBus.Error.LimitsExceeded",
            "too many keyring calls are still waiting for replies",
        ))?;
        return Ok(());
    }
    let question = (call.interface.as_deref() == Some(PROMPT_INTERFACE))
        .then(|| call.path.clone())
        .flatten();
    let caller = Caller {
        serial: call.serial,
        sender: call.sender.clone(),
        question,
    };
    call.serial = 0;
    call.reply_serial = None;
    call.destination = Some(SECRET_SERVICE_NAME.to_owned());
    call.sender = None;
    let serial = login.send(call)?;
    if expects_reply {
        pending.insert(serial, caller);
    }
    Ok(())
}

fn return_reply(private: &mut Connection, mut reply: Message, caller: Caller) -> Result<()> {
    reply.serial = 0;
    reply.reply_serial = Some(caller.serial);
    reply.destination = caller.sender;
    reply.sender = None;
    private.send(reply)?;
    Ok(())
}

/// Address prompt Completed signals directly to callers with pending calls on that prompt so
/// clients without a bus match still receive them.
fn forward_signal(
    private: &mut Connection,
    pending: &HashMap<u32, Caller>,
    mut signal: Message,
) -> Result<()> {
    signal.serial = 0;
    signal.destination = None;
    signal.sender = None;
    if signal.is(PROMPT_INTERFACE, "Completed") {
        if let Some(path) = signal.path.as_deref() {
            let mut addressed = false;
            for caller in pending.values() {
                if caller.question.as_deref() == Some(path) {
                    if let Some(sender) = &caller.sender {
                        let mut copy = signal.clone();
                        copy.destination = Some(sender.clone());
                        private.send(copy)?;
                        addressed = true;
                    }
                }
            }
            if addressed {
                return Ok(());
            }
        }
    }
    private.send(signal)?;
    Ok(())
}

/// Waits until either bus can make progress. Both connections are nonblocking,
/// so waiting on only one could strand a reply already ready on the other.
fn wait_for_buses(private: &Connection, login: &Connection, timeout: Option<Duration>) {
    let mut watched = [
        pollfd(private.fd(), private.wants_write()),
        pollfd(login.fd(), login.wants_write()),
    ];
    let milliseconds = match timeout {
        Some(timeout) => i32::try_from(timeout.as_millis())
            .unwrap_or(i32::MAX)
            .max(1),
        None => -1,
    };
    // SAFETY: `watched` is a live array for the duration of poll.
    unsafe {
        libc::poll(
            watched.as_mut_ptr(),
            watched.len() as libc::nfds_t,
            milliseconds,
        )
    };
}

fn pollfd(fd: RawFd, wants_write: bool) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN | if wants_write { libc::POLLOUT } else { 0 },
        revents: 0,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        process::{Child, Command, Stdio},
        sync::mpsc,
        thread,
    };

    use super::*;
    use crate::dbus::PROPERTIES_INTERFACE;

    const SECRET_PATH: &str = "/org/freedesktop/secrets";
    const SECRET_INTERFACE: &str = "org.freedesktop.Secret.Service";
    const PROMPT_PATH: &str = "/org/freedesktop/secrets/prompt/1";

    #[test]
    fn a_running_secret_service_needs_no_activation_file() {
        let mut called = Vec::new();
        let owner = secret_service_owner_with(|request| {
            assert_eq!(request.destination.as_deref(), Some(BUS_SERVICE));
            assert_eq!(request.path.as_deref(), Some(BUS_PATH));
            assert_eq!(request.interface.as_deref(), Some(BUS_INTERFACE));
            assert_eq!(request.body, [Value::Str(SECRET_SERVICE_NAME.to_owned())]);
            let member = request.member.as_deref().unwrap();
            called.push(member.to_owned());
            let body = match member {
                "NameHasOwner" => vec![Value::Bool(true)],
                "GetNameOwner" => vec![Value::Str(":1.42".to_owned())],
                "StartServiceByName" => bail!("no activation file exists"),
                _ => panic!("unexpected bus call {member}"),
            };
            Ok(Message::reply_to(&request, body))
        })
        .unwrap();
        assert_eq!(owner, ":1.42");
        assert_eq!(called, ["NameHasOwner", "GetNameOwner"]);
    }

    #[test]
    fn an_absent_secret_service_is_activated_before_its_owner_is_read() {
        let mut called = Vec::new();
        let owner = secret_service_owner_with(|request| {
            let member = request.member.as_deref().unwrap();
            called.push(member.to_owned());
            let body = match member {
                "NameHasOwner" => vec![Value::Bool(false)],
                "StartServiceByName" => {
                    assert_eq!(
                        request.body,
                        [Value::Str(SECRET_SERVICE_NAME.to_owned()), Value::Uint32(0)]
                    );
                    vec![Value::Uint32(1)]
                }
                "GetNameOwner" => {
                    assert_eq!(
                        called,
                        ["NameHasOwner", "StartServiceByName", "GetNameOwner"]
                    );
                    vec![Value::Str(":1.43".to_owned())]
                }
                _ => panic!("unexpected bus call {member}"),
            };
            Ok(Message::reply_to(&request, body))
        })
        .unwrap();
        assert_eq!(owner, ":1.43");
        assert_eq!(
            called,
            ["NameHasOwner", "StartServiceByName", "GetNameOwner"]
        );
    }

    #[test]
    fn a_refused_or_malformed_secret_lookup_never_invents_an_owner() {
        for (broken_at, malformed, expected_calls) in [
            ("NameHasOwner", false, 1),
            ("NameHasOwner", true, 1),
            ("StartServiceByName", false, 2),
            ("GetNameOwner", false, 3),
            ("GetNameOwner", true, 3),
        ] {
            let mut calls = 0;
            let result = secret_service_owner_with(|request| {
                calls += 1;
                let member = request.member.as_deref().unwrap();
                if member == broken_at {
                    if malformed {
                        return Ok(Message::reply_to(&request, Vec::new()));
                    }
                    bail!("injected refusal of {member}");
                }
                let body = match member {
                    "NameHasOwner" => vec![Value::Bool(false)],
                    "StartServiceByName" => vec![Value::Uint32(1)],
                    _ => panic!("a refused call must stop the lookup"),
                };
                Ok(Message::reply_to(&request, body))
            });
            assert!(result.is_err(), "{broken_at}, malformed={malformed}");
            assert_eq!(calls, expected_calls);
        }
    }

    struct Bus {
        daemon: Child,
        _directory: tempfile::TempDir,
    }

    impl Bus {
        fn start() -> (Self, PathBuf) {
            let directory = tempfile::tempdir().expect("a directory for a session bus");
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
            assert!(
                Connection::wait_until_listening(&socket),
                "the session bus never answered on its socket"
            );
            (
                Self {
                    daemon,
                    _directory: directory,
                },
                socket,
            )
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    fn reply(connection: &mut Connection, serial: u32) -> Message {
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
        loop {
            connection.flush().expect("write to the session bus");
            for message in connection.receive().expect("read the session bus") {
                if message.reply_serial == Some(serial) {
                    return message;
                }
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "the session bus never returned the method call"
            );
            connection.wait(Some(Duration::from_millis(20)));
        }
    }

    fn take_name(connection: &mut Connection, name: &str) {
        let serial = connection
            .send(
                Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
                    .with_body(vec![Value::Str(name.to_owned()), Value::Uint32(0)]),
            )
            .expect("ask for a bus name");
        assert_eq!(
            reply(connection, serial)
                .body
                .first()
                .and_then(Value::as_i64),
            Some(PRIMARY_OWNER),
            "the test service did not receive its name"
        );
    }

    /// Serves enough of the real Secret Service shape to prove that method
    /// returns, errors, encrypted-session values, and targeted prompt signals
    /// all cross the bridge without the private client joining the login bus.
    fn fake_secret_service(socket: PathBuf, uid: u32, ready: mpsc::Sender<()>) -> Result<()> {
        let mut service = Connection::open(&socket, uid)?;
        take_name(&mut service, SECRET_SERVICE_NAME);
        ready.send(()).ok();

        loop {
            service.flush()?;
            let messages = match service.receive() {
                Ok(messages) => messages,
                Err(_) => return Ok(()),
            };
            for call in messages
                .into_iter()
                .filter(|message| message.kind == MessageKind::MethodCall)
            {
                assert_eq!(
                    call.destination.as_deref(),
                    Some(SECRET_SERVICE_NAME),
                    "the bridge permits no caller-selected login-bus destination"
                );
                match call.member.as_deref() {
                    Some("OpenSession") => {
                        assert_eq!(
                            call.body,
                            vec![
                                Value::Str("plain".to_owned()),
                                Value::Variant(Box::new(Value::Str(String::new()))),
                            ]
                        );
                        service.send(Message::reply_to(
                            &call,
                            vec![
                                Value::Variant(Box::new(Value::Str("server-output".to_owned()))),
                                Value::ObjectPath("/org/freedesktop/secrets/session/1".to_owned()),
                            ],
                        ))?;
                    }
                    Some("ReadAlias") => {
                        service.send(Message::error_to(
                            &call,
                            "org.freedesktop.Secret.Error.NoSuchObject",
                            "the test alias does not exist",
                        ))?;
                    }
                    Some("Dismiss") => {
                        assert_eq!(call.path.as_deref(), Some(PROMPT_PATH));
                        assert_eq!(call.interface.as_deref(), Some(PROMPT_INTERFACE));
                        assert!(
                            call.body.is_empty(),
                            "a dismissed prompt call carries no arguments"
                        );
                        let destination = call.sender.clone();
                        let mut completed =
                            Message::signal(PROMPT_PATH, PROMPT_INTERFACE, "Completed").with_body(
                                vec![
                                    Value::Bool(true),
                                    Value::Variant(Box::new(Value::Array {
                                        element: "o".to_owned(),
                                        items: Vec::new(),
                                    })),
                                ],
                            );
                        completed.destination = destination;
                        service.send(completed)?;
                        service.send(Message::reply_to(&call, Vec::new()))?;
                    }
                    other => panic!("the private program made an unexpected call {other:?}"),
                }
            }
            service.flush()?;
            service.wait(None);
        }
    }

    fn wait_for_name(connection: &mut Connection, name: &str) {
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
        loop {
            let serial = connection
                .send(
                    Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "NameHasOwner")
                        .with_body(vec![Value::Str(name.to_owned())]),
                )
                .expect("ask whether the bridge owns its name");
            if reply(connection, serial).body.first() == Some(&Value::Bool(true)) {
                return;
            }
            // Each question is a round trip to the bus, which paces the asking.
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "the bridge never took its name"
            );
        }
    }

    fn ask(
        connection: &mut Connection,
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<Value>,
    ) -> Message {
        let serial = connection
            .send(Message::call(SECRET_SERVICE_NAME, path, interface, member).with_body(body))
            .expect("call the bridged Secret Service");
        reply(connection, serial)
    }

    /// The bridge's complete promise over two real buses: an application sees
    /// the login bus's Secret Service API and signals, but addresses every call
    /// only to the private bus it was launched with.
    #[test]
    fn a_private_application_uses_the_login_sessions_secret_service() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().expect("a harness clock directory");
        seeddesk_core::clock::harness::HarnessClock::install(directory.path());

        // SAFETY: getuid always succeeds and reads nothing outside the caller.
        let uid = unsafe { libc::getuid() };
        let (login_bus, login_socket) = Bus::start();
        let (private_bus, private_socket) = Bus::start();

        let (ready, service_ready) = mpsc::channel();
        let served = login_socket.clone();
        let secret_service = thread::spawn(move || fake_secret_service(served, uid, ready));
        service_ready
            .recv_timeout(Duration::from_secs(20))
            .expect("the login keyring never took its name");

        let from_private = private_socket.clone();
        let to_login = login_socket.clone();
        let bridge = thread::spawn(move || {
            let result = serve_on(&from_private, &to_login, uid);
            if let Err(error) = &result {
                // The readiness assertion stays unchanged. Retain the early
                // refusal it previously discarded while waiting for the name.
                let detail = format!("{error:#}").chars().take(2_000).collect::<String>();
                eprintln!("private keyring bridge ended before cleanup: {detail}");
            }
            result
        });

        let mut program = Connection::open(&private_socket, uid).expect("join the private bus");
        wait_for_name(&mut program, SECRET_SERVICE_NAME);

        let opened = ask(
            &mut program,
            SECRET_PATH,
            SECRET_INTERFACE,
            "OpenSession",
            vec![
                Value::Str("plain".to_owned()),
                Value::Variant(Box::new(Value::Str(String::new()))),
            ],
        );
        assert_eq!(
            opened.body,
            vec![
                Value::Variant(Box::new(Value::Str("server-output".to_owned()))),
                Value::ObjectPath("/org/freedesktop/secrets/session/1".to_owned()),
            ],
            "the private application did not receive the login keyring's answer"
        );

        let missing = ask(
            &mut program,
            SECRET_PATH,
            SECRET_INTERFACE,
            "ReadAlias",
            vec![Value::Str("missing".to_owned())],
        );
        assert_eq!(
            missing.error_name.as_deref(),
            Some("org.freedesktop.Secret.Error.NoSuchObject"),
            "a keyring error was changed or lost at the bridge"
        );

        let prompted = program
            .send(
                Message::call(SECRET_SERVICE_NAME, PROMPT_PATH, PROMPT_INTERFACE, "Prompt")
                    .with_body(vec![Value::Str(String::new())]),
            )
            .expect("tell the keyring prompt to begin");
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
        let mut answered = false;
        let mut completed = None;
        while !seeddesk_test_seal::hang_guard::passed(deadline)
            && (!answered || completed.is_none())
        {
            program.flush().expect("write the private bus");
            for message in program.receive().expect("read the private bus") {
                if message.reply_serial == Some(prompted) {
                    answered = message.kind == MessageKind::MethodReturn;
                } else if message.is(PROMPT_INTERFACE, "Completed") {
                    completed = Some(message);
                }
            }
            program.wait(Some(Duration::from_millis(20)));
        }
        assert!(answered, "the prompt call never returned across the bridge");
        assert_eq!(
            completed.map(|signal| signal.body),
            Some(vec![
                Value::Bool(true),
                Value::Variant(Box::new(Value::Array {
                    element: "o".to_owned(),
                    items: Vec::new(),
                })),
            ]),
            "a targeted login-keyring signal did not reach the private application"
        );

        drop(program);
        drop(private_bus);
        assert!(
            bridge.join().expect("the bridge thread ran").is_ok(),
            "the bridge did not end cleanly with the private bus"
        );
        drop(login_bus);
        assert!(
            secret_service
                .join()
                .expect("the fake Secret Service thread ran")
                .is_ok(),
            "the fake Secret Service did not end cleanly with the login bus"
        );
    }

    struct PlayedBus {
        connection: Connection,
        inbox: VecDeque<Message>,
    }

    fn played_bus() -> (Connection, PlayedBus) {
        let (bridge, bus) = std::os::unix::net::UnixStream::pair().expect("a socket pair");
        (
            Connection::from_peer(bridge).expect("the bridge's end"),
            PlayedBus {
                connection: Connection::from_peer(bus).expect("the bus's end"),
                inbox: VecDeque::new(),
            },
        )
    }

    impl PlayedBus {
        /// Queues `message` exactly as written, including its sender, and
        /// writes everything queued.
        fn send(&mut self, message: Message) -> u32 {
            let serial = self
                .connection
                .send_from_peer(message)
                .expect("queue a message for the bridge");
            self.flush();
            serial
        }

        fn flush(&mut self) {
            let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
            self.connection.flush().expect("write to the bridge");
            while self.connection.wants_write() {
                assert!(
                    !seeddesk_test_seal::hang_guard::passed(deadline),
                    "the bridge stopped reading"
                );
                self.connection.wait(Some(Duration::from_millis(20)));
                self.connection.flush().expect("write to the bridge");
            }
        }

        /// The next message from the bridge that `wanted` accepts; messages
        /// before it are dropped.
        fn next(&mut self, wanted: impl Fn(&Message) -> bool) -> Message {
            let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
            loop {
                while let Some(message) = self.inbox.pop_front() {
                    if wanted(&message) {
                        return message;
                    }
                }
                self.inbox
                    .extend(self.connection.receive().expect("read the bridge"));
                if self.inbox.is_empty() {
                    assert!(
                        !seeddesk_test_seal::hang_guard::passed(deadline),
                        "the bridge never sent the expected message"
                    );
                    self.connection.wait(Some(Duration::from_millis(20)));
                }
            }
        }

        /// Everything the bridge sent that is still unread, up to the moment
        /// it closed its end.
        fn rest(&mut self) -> Vec<Message> {
            let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
            loop {
                match self.connection.receive() {
                    Ok(batch) => self.inbox.extend(batch),
                    Err(_) => break,
                }
                if self.connection.is_closed() {
                    break;
                }
                assert!(
                    !seeddesk_test_seal::hang_guard::passed(deadline),
                    "the bridge never closed its bus"
                );
                self.connection.wait(Some(Duration::from_millis(20)));
            }
            self.inbox.drain(..).collect()
        }
    }

    const PROGRAM: &str = ":1.8";
    const LOGIN_KEYRING: &str = ":1.42";
    const HELD_CALLS: usize = 32;

    fn item(index: usize) -> String {
        format!("/org/freedesktop/secrets/collection/login/{index}")
    }

    /// Send two signals so the second is guaranteed to be processed on a loop pass after the bridge
    /// has read the private bus.
    fn bridge_has_read_the_program(private: &mut PlayedBus, login: &mut PlayedBus) {
        for _ in 0..2 {
            let mut changed = Message::signal(
                "/org/freedesktop/secrets",
                "org.freedesktop.Secret.Service",
                "CollectionChanged",
            )
            .with_body(vec![Value::ObjectPath(item(0))]);
            changed.sender = Some(LOGIN_KEYRING.to_owned());
            login.send(changed);
            private
                .next(|message| message.is("org.freedesktop.Secret.Service", "CollectionChanged"));
        }
    }

    /// Verifies pre-ownership queuing: a name refusal ends the bridge before any held call reaches
    /// the login keyring, while a grant relays all of them in order.
    /// Because the test plays both buses, calls are guaranteed to arrive before the bus's answer.
    #[test]
    fn calls_reach_the_login_keyring_only_once_the_bus_grants_the_name() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().expect("a harness clock directory");
        seeddesk_core::clock::harness::HarnessClock::install(directory.path());

        for answer in ["granted", "refused", "queued"] {
            let (mut bridge_private, mut private) = played_bus();
            let (bridge_login, mut login) = played_bus();
            let requested = request_name(&mut bridge_private).expect("ask for the name");
            let bridge = thread::spawn(move || relay(bridge_private, requested, bridge_login));

            for member in ["NameHasOwner", "GetNameOwner"] {
                let asked = login.next(|message| message.is(BUS_INTERFACE, member));
                let body = match member {
                    "NameHasOwner" => vec![Value::Bool(true)],
                    _ => vec![Value::Str(LOGIN_KEYRING.to_owned())],
                };
                login.send(Message::reply_to(&asked, body));
            }
            let request = private.next(|message| message.is(BUS_INTERFACE, "RequestName"));
            assert_eq!(request.serial, requested);

            let mut sent = Vec::new();
            for index in 0..HELD_CALLS {
                let mut delete = Message::call(
                    SECRET_SERVICE_NAME,
                    &item(index),
                    "org.freedesktop.Secret.Item",
                    "Delete",
                );
                delete.sender = Some(PROGRAM.to_owned());
                sent.push(private.send(delete));
            }
            bridge_has_read_the_program(&mut private, &mut login);

            let answered = match answer {
                "granted" => Message::reply_to(&request, vec![Value::Uint32(1)]),
                "queued" => Message::reply_to(&request, vec![Value::Uint32(2)]),
                _ => Message::error_to(
                    &request,
                    "org.freedesktop.DBus.Error.AccessDenied",
                    "the test bus refuses the name",
                ),
            };
            private.send(answered);

            if answer != "granted" {
                assert!(
                    bridge.join().expect("the bridge thread ran").is_err(),
                    "{answer}: a bridge without its name must end"
                );
                let deletes = login
                    .rest()
                    .into_iter()
                    .filter(|message| message.is("org.freedesktop.Secret.Item", "Delete"))
                    .count();
                assert_eq!(
                    deletes, 0,
                    "{answer}: a held call reached the login keyring"
                );
                let answers = private
                    .rest()
                    .into_iter()
                    .filter(|message| {
                        message
                            .reply_serial
                            .is_some_and(|serial| sent.contains(&serial))
                    })
                    .count();
                assert_eq!(answers, 0, "{answer}: a held call was answered");
                continue;
            }

            for index in 0..HELD_CALLS {
                let delete = login.next(|message| {
                    message.kind == MessageKind::MethodCall
                        && message.is("org.freedesktop.Secret.Item", "Delete")
                });
                assert_eq!(
                    delete.path.as_deref(),
                    Some(item(index).as_str()),
                    "the held calls were relayed out of order"
                );
                assert_eq!(delete.destination.as_deref(), Some(SECRET_SERVICE_NAME));
                let mut done = Message::reply_to(&delete, vec![Value::ObjectPath("/".into())]);
                done.sender = Some(LOGIN_KEYRING.to_owned());
                login.send(done);
            }
            for serial in &sent {
                let reply = private.next(|message| {
                    message.kind == MessageKind::MethodReturn
                        && message
                            .reply_serial
                            .is_some_and(|serial| sent.contains(&serial))
                });
                assert_eq!(reply.reply_serial, Some(*serial), "replies out of order");
                assert_eq!(reply.destination.as_deref(), Some(PROGRAM));
            }

            drop(private);
            assert!(
                bridge.join().expect("the bridge thread ran").is_ok(),
                "the bridge did not end cleanly with its private bus"
            );
        }
    }

    /// Verifies only standard Secret Service calls reach the login keyring (provider extra
    /// interfaces, private object interfaces, missing-interface calls, and non-Secret-Service
    /// Properties calls get UnknownInterface or drop if no-reply).
    /// Sequential private-bus reads guarantee all refusals go out before any relayed answer
    /// arrives.
    #[test]
    fn only_standard_secret_service_calls_reach_the_login_keyring() {
        seeddesk_test_seal::seal_test!();
        // Neither the bus-reply nor the name-handover watchdog may end the
        // bridge while the test answers its login-bus questions.
        let directory = tempfile::tempdir().expect("a harness clock directory");
        seeddesk_core::clock::harness::HarnessClock::install(directory.path());

        const PROVIDER_INTERFACE: &str =
            "org.gnome.keyring.InternalUnsupportedGuiltRiddenInterface";
        const PORTAL_SECRET_INTERFACE: &str = "org.freedesktop.impl.portal.Secret";
        const COLLECTION_PATH: &str = "/org/freedesktop/secrets/collection/login";
        const SESSION_PATH: &str = "/org/freedesktop/secrets/session/1";
        const UNKNOWN_INTERFACE: &str = "org.freedesktop.DBus.Error.UnknownInterface";

        let (mut bridge_private, mut private) = played_bus();
        let (bridge_login, mut login) = played_bus();
        let requested = request_name(&mut bridge_private).expect("ask for the name");
        let bridge = thread::spawn(move || relay(bridge_private, requested, bridge_login));
        for member in ["NameHasOwner", "GetNameOwner"] {
            let asked = login.next(|message| message.is(BUS_INTERFACE, member));
            let body = match member {
                "NameHasOwner" => vec![Value::Bool(true)],
                _ => vec![Value::Str(LOGIN_KEYRING.to_owned())],
            };
            login.send(Message::reply_to(&asked, body));
        }
        let request = private.next(|message| message.is(BUS_INTERFACE, "RequestName"));
        assert_eq!(request.serial, requested);
        private.send(Message::reply_to(&request, vec![Value::Uint32(1)]));

        let call = |path: &str, interface: Option<&str>, member: &str, body: Vec<Value>| {
            let mut message = Message::call(SECRET_SERVICE_NAME, path, "", member).with_body(body);
            message.interface = interface.map(ToOwned::to_owned);
            message.sender = Some(PROGRAM.to_owned());
            message
        };
        let mut refused = Vec::new();
        for member in [
            "ChangeWithMasterPassword",
            "UnlockWithMasterPassword",
            "ChangeWithPrompt",
        ] {
            refused.push(private.send(call(
                SECRET_PATH,
                Some(PROVIDER_INTERFACE),
                member,
                Vec::new(),
            )));
        }
        refused.push(private.send(call(
            "/org/freedesktop/portal/desktop",
            Some(PORTAL_SECRET_INTERFACE),
            "RetrieveSecret",
            Vec::new(),
        )));
        refused.push(private.send(call(
            SECRET_PATH,
            None,
            "ChangeWithMasterPassword",
            Vec::new(),
        )));
        refused.push(private.send(call(
            SECRET_PATH,
            Some(PROPERTIES_INTERFACE),
            "Get",
            vec![
                Value::Str(PROVIDER_INTERFACE.to_owned()),
                Value::Str("Version".to_owned()),
            ],
        )));
        let unanswered = private.send(
            call(
                SECRET_PATH,
                Some(PROVIDER_INTERFACE),
                "ChangeWithMasterPassword",
                Vec::new(),
            )
            .without_reply(),
        );
        let item_path = item(0);
        let standard = [
            (
                SECRET_PATH,
                SECRET_INTERFACE,
                "OpenSession",
                vec![
                    Value::Str("plain".to_owned()),
                    Value::Variant(Box::new(Value::Str(String::new()))),
                ],
            ),
            (
                COLLECTION_PATH,
                "org.freedesktop.Secret.Collection",
                "SearchItems",
                vec![Value::Array {
                    element: "{ss}".to_owned(),
                    items: Vec::new(),
                }],
            ),
            (
                item_path.as_str(),
                "org.freedesktop.Secret.Item",
                "GetSecret",
                vec![Value::ObjectPath(SESSION_PATH.to_owned())],
            ),
            (
                COLLECTION_PATH,
                PROPERTIES_INTERFACE,
                "Get",
                vec![
                    Value::Str("org.freedesktop.Secret.Collection".to_owned()),
                    Value::Str("Label".to_owned()),
                ],
            ),
            (
                SECRET_PATH,
                "org.freedesktop.DBus.Introspectable",
                "Introspect",
                Vec::new(),
            ),
        ];
        let mut relayed = Vec::new();
        for (path, interface, member, body) in &standard {
            relayed.push(private.send(call(path, Some(*interface), member, body.clone())));
        }

        for (path, interface, member, body) in &standard {
            let forwarded = login.next(|message| {
                message.kind == MessageKind::MethodCall
                    && message.destination.as_deref() == Some(SECRET_SERVICE_NAME)
            });
            assert_eq!(
                (
                    forwarded.path.as_deref(),
                    forwarded.interface.as_deref(),
                    forwarded.member.as_deref(),
                    &forwarded.body,
                ),
                (Some(*path), Some(*interface), Some(*member), body),
                "a call other than the next standard one reached the login keyring"
            );
            let mut answer = Message::reply_to(&forwarded, Vec::new());
            answer.sender = Some(LOGIN_KEYRING.to_owned());
            login.send(answer);
        }

        let answered_serials: Vec<u32> = refused
            .iter()
            .chain([&unanswered])
            .chain(&relayed)
            .copied()
            .collect();
        for serial in &refused {
            let answer = private.next(|message| {
                message
                    .reply_serial
                    .is_some_and(|answered| answered_serials.contains(&answered))
            });
            assert_eq!(
                answer.reply_serial,
                Some(*serial),
                "the refusals did not come first, in order, or a call without a reply was answered"
            );
            assert_eq!(answer.kind, MessageKind::Error);
            assert_eq!(answer.error_name.as_deref(), Some(UNKNOWN_INTERFACE));
            assert_eq!(answer.destination.as_deref(), Some(PROGRAM));
        }
        for serial in &relayed {
            let answer = private.next(|message| {
                message
                    .reply_serial
                    .is_some_and(|answered| answered_serials.contains(&answered))
            });
            assert_eq!(
                answer.reply_serial,
                Some(*serial),
                "a standard call's answer was lost, reordered, or a call without a reply was answered"
            );
            assert_eq!(answer.kind, MessageKind::MethodReturn);
        }

        drop(private);
        assert!(
            bridge.join().expect("the bridge thread ran").is_ok(),
            "the bridge did not end cleanly with its private bus"
        );
        let leaked: Vec<_> = login
            .rest()
            .into_iter()
            .filter(|message| message.kind == MessageKind::MethodCall)
            .filter(|message| match message.interface.as_deref() {
                None => true,
                Some(interface) => {
                    [PROVIDER_INTERFACE, PORTAL_SECRET_INTERFACE].contains(&interface)
                }
            })
            .map(|message| message.member)
            .collect();
        assert!(
            leaked.is_empty(),
            "refused calls reached the login keyring: {leaked:?}"
        );
    }

    fn start_played_bridge() -> (PlayedBus, PlayedBus, thread::JoinHandle<Result<()>>) {
        let (mut bridge_private, mut private) = played_bus();
        let (bridge_login, mut login) = played_bus();
        let requested = request_name(&mut bridge_private).expect("ask for the name");
        let bridge = thread::spawn(move || relay(bridge_private, requested, bridge_login));
        for member in ["NameHasOwner", "GetNameOwner"] {
            let asked = login.next(|message| message.is(BUS_INTERFACE, member));
            let body = match member {
                "NameHasOwner" => vec![Value::Bool(true)],
                _ => vec![Value::Str(LOGIN_KEYRING.to_owned())],
            };
            login.send(Message::reply_to(&asked, body));
        }
        let request = private.next(|message| message.is(BUS_INTERFACE, "RequestName"));
        assert_eq!(request.serial, requested);
        private.send(Message::reply_to(&request, vec![Value::Uint32(1)]));
        (private, login, bridge)
    }

    /// Verifies prompt suppression: Unlock passes unchanged, Prompt becomes Dismiss with an empty
    /// body (preserving path, serial, and reply flag), Completed targets a waiting caller or
    /// broadcasts if none, provider errors and Dismiss pass unchanged, and unknown prompt members
    /// are refused.
    #[test]
    fn no_keyring_question_starts_and_its_program_hears_dismissed() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().expect("a harness clock directory");
        seeddesk_core::clock::harness::HarnessClock::install(directory.path());

        const COLLECTION_PATH: &str = "/org/freedesktop/secrets/collection/other";
        const U1: &str = "/org/freedesktop/secrets/prompt/u1";
        const P1: &str = "/org/freedesktop/secrets/prompt/p1";
        const ENDED: &str = "/org/freedesktop/secrets/prompt/ended";
        const P2: &str = "/org/freedesktop/secrets/prompt/p2";
        const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";

        let (mut private, mut login, bridge) = start_played_bridge();
        let program_call = |path: &str, interface: &str, member: &str, body: Vec<Value>| {
            let mut message =
                Message::call(SECRET_SERVICE_NAME, path, interface, member).with_body(body);
            message.sender = Some(PROGRAM.to_owned());
            message
        };
        let next_keyring_call = |login: &mut PlayedBus| {
            login.next(|message| {
                message.kind == MessageKind::MethodCall
                    && message.destination.as_deref() == Some(SECRET_SERVICE_NAME)
            })
        };
        let empty_object_paths = || Value::Array {
            element: "o".to_owned(),
            items: Vec::new(),
        };
        let dismissed_body = || {
            vec![
                Value::Bool(true),
                Value::Variant(Box::new(empty_object_paths())),
            ]
        };

        let unlock_body = vec![Value::Array {
            element: "o".to_owned(),
            items: vec![
                Value::ObjectPath("/".to_owned()),
                Value::ObjectPath(COLLECTION_PATH.to_owned()),
            ],
        }];
        let unlock_serial = private.send(program_call(
            SECRET_PATH,
            SECRET_INTERFACE,
            "Unlock",
            unlock_body.clone(),
        ));
        let forwarded_unlock = next_keyring_call(&mut login);
        assert_eq!(
            (
                forwarded_unlock.path.as_deref(),
                forwarded_unlock.interface.as_deref(),
                forwarded_unlock.member.as_deref(),
                &forwarded_unlock.body,
            ),
            (
                Some(SECRET_PATH),
                Some(SECRET_INTERFACE),
                Some("Unlock"),
                &unlock_body,
            )
        );
        let unlock_reply_body = vec![empty_object_paths(), Value::ObjectPath(U1.to_owned())];
        let mut unlock_reply = Message::reply_to(&forwarded_unlock, unlock_reply_body.clone());
        unlock_reply.sender = Some(LOGIN_KEYRING.to_owned());
        login.send(unlock_reply);
        let returned_unlock = private.next(|_| true);
        assert_eq!(returned_unlock.kind, MessageKind::MethodReturn);
        assert_eq!(returned_unlock.reply_serial, Some(unlock_serial));
        assert_eq!(returned_unlock.destination.as_deref(), Some(PROGRAM));
        assert_eq!(returned_unlock.body, unlock_reply_body);

        let prompt_serial = private.send(program_call(
            U1,
            PROMPT_INTERFACE,
            "Prompt",
            vec![Value::Str(String::new())],
        ));
        let forwarded_dismiss = next_keyring_call(&mut login);
        assert_eq!(
            (
                forwarded_dismiss.path.as_deref(),
                forwarded_dismiss.interface.as_deref(),
                forwarded_dismiss.member.as_deref(),
                forwarded_dismiss.body.as_slice(),
                forwarded_dismiss.expects_reply(),
            ),
            (
                Some(U1),
                Some(PROMPT_INTERFACE),
                Some("Dismiss"),
                &[][..],
                true,
            )
        );
        let mut completed =
            Message::signal(U1, PROMPT_INTERFACE, "Completed").with_body(dismissed_body());
        completed.sender = Some(LOGIN_KEYRING.to_owned());
        login.send(completed);
        let mut dismiss_reply = Message::reply_to(&forwarded_dismiss, Vec::new());
        dismiss_reply.sender = Some(LOGIN_KEYRING.to_owned());
        login.send(dismiss_reply);
        let received_signal = private.next(|_| true);
        assert!(received_signal.is(PROMPT_INTERFACE, "Completed"));
        assert_eq!(received_signal.destination.as_deref(), Some(PROGRAM));
        assert_eq!(received_signal.path.as_deref(), Some(U1));
        assert_eq!(received_signal.body, dismissed_body());
        let received_reply = private.next(|_| true);
        assert_eq!(received_reply.kind, MessageKind::MethodReturn);
        assert_eq!(received_reply.reply_serial, Some(prompt_serial));
        assert_eq!(received_reply.destination.as_deref(), Some(PROGRAM));
        assert!(received_reply.body.is_empty());

        private.send(
            program_call(
                P1,
                PROMPT_INTERFACE,
                "Prompt",
                vec![Value::Str(String::new())],
            )
            .without_reply(),
        );
        let no_reply_dismiss = next_keyring_call(&mut login);
        assert_eq!(
            (
                no_reply_dismiss.path.as_deref(),
                no_reply_dismiss.interface.as_deref(),
                no_reply_dismiss.member.as_deref(),
                no_reply_dismiss.body.as_slice(),
                no_reply_dismiss.expects_reply(),
            ),
            (
                Some(P1),
                Some(PROMPT_INTERFACE),
                Some("Dismiss"),
                &[][..],
                false,
            )
        );
        let mut broadcast_completed =
            Message::signal(P1, PROMPT_INTERFACE, "Completed").with_body(dismissed_body());
        broadcast_completed.sender = Some(LOGIN_KEYRING.to_owned());
        login.send(broadcast_completed);
        let received_broadcast = private.next(|_| true);
        assert!(received_broadcast.is(PROMPT_INTERFACE, "Completed"));
        assert_eq!(received_broadcast.destination, None);
        assert_eq!(received_broadcast.path.as_deref(), Some(P1));
        assert_eq!(received_broadcast.body, dismissed_body());

        let ended_serial = private.send(program_call(
            ENDED,
            PROMPT_INTERFACE,
            "Prompt",
            vec![Value::Str(String::new())],
        ));
        let ended_dismiss = next_keyring_call(&mut login);
        assert_eq!(
            (
                ended_dismiss.path.as_deref(),
                ended_dismiss.interface.as_deref(),
                ended_dismiss.member.as_deref(),
                ended_dismiss.body.as_slice(),
            ),
            (
                Some(ENDED),
                Some(PROMPT_INTERFACE),
                Some("Dismiss"),
                &[][..]
            )
        );
        let mut ended_error = Message::error_to(
            &ended_dismiss,
            UNKNOWN_METHOD,
            "Object does not exist at path",
        );
        ended_error.sender = Some(LOGIN_KEYRING.to_owned());
        login.send(ended_error);
        let received_error = private.next(|_| true);
        assert_eq!(received_error.kind, MessageKind::Error);
        assert_eq!(received_error.reply_serial, Some(ended_serial));
        assert_eq!(received_error.destination.as_deref(), Some(PROGRAM));
        assert_eq!(received_error.error_name.as_deref(), Some(UNKNOWN_METHOD));

        let unknown_serial = private.send(program_call(
            P2,
            PROMPT_INTERFACE,
            "UnexpectedPromptMethod",
            Vec::new(),
        ));
        let dismiss_serial =
            private.send(program_call(P2, PROMPT_INTERFACE, "Dismiss", Vec::new()));
        let direct_dismiss = next_keyring_call(&mut login);
        assert_eq!(
            (
                direct_dismiss.path.as_deref(),
                direct_dismiss.interface.as_deref(),
                direct_dismiss.member.as_deref(),
                direct_dismiss.body.as_slice(),
            ),
            (Some(P2), Some(PROMPT_INTERFACE), Some("Dismiss"), &[][..])
        );
        let mut direct_reply = Message::reply_to(&direct_dismiss, Vec::new());
        direct_reply.sender = Some(LOGIN_KEYRING.to_owned());
        login.send(direct_reply);
        let refused_unknown = private.next(|_| true);
        assert_eq!(refused_unknown.kind, MessageKind::Error);
        assert_eq!(refused_unknown.reply_serial, Some(unknown_serial));
        assert_eq!(refused_unknown.destination.as_deref(), Some(PROGRAM));
        assert_eq!(refused_unknown.error_name.as_deref(), Some(UNKNOWN_METHOD));
        let received_direct = private.next(|_| true);
        assert_eq!(received_direct.kind, MessageKind::MethodReturn);
        assert_eq!(received_direct.reply_serial, Some(dismiss_serial));
        assert_eq!(received_direct.destination.as_deref(), Some(PROGRAM));

        drop(private);
        assert!(
            bridge.join().expect("the bridge thread ran").is_ok(),
            "the bridge did not end cleanly with its private bus"
        );
        let remaining: Vec<_> = login
            .rest()
            .into_iter()
            .filter(|message| {
                message.kind == MessageKind::MethodCall
                    && message.destination.as_deref() == Some(SECRET_SERVICE_NAME)
            })
            .collect();
        assert!(
            remaining.is_empty(),
            "unexpected extra keyring calls: {remaining:?}"
        );
    }

    /// A program that pipelines `Prompt` on a guessed prompt path right behind
    /// `Unlock`, before any answer arrives, still sees only `Dismiss` reach the
    /// login keyring.
    #[test]
    fn a_question_started_before_its_number_is_known_is_dismissed() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().expect("a harness clock directory");
        seeddesk_core::clock::harness::HarnessClock::install(directory.path());

        const COLLECTION_PATH: &str = "/org/freedesktop/secrets/collection/other";
        const U1: &str = "/org/freedesktop/secrets/prompt/u1";

        let (mut private, mut login, bridge) = start_played_bridge();
        let program_call = |path: &str, interface: &str, member: &str, body: Vec<Value>| {
            let mut message =
                Message::call(SECRET_SERVICE_NAME, path, interface, member).with_body(body);
            message.sender = Some(PROGRAM.to_owned());
            message
        };
        let next_keyring_call = |login: &mut PlayedBus| {
            login.next(|message| {
                message.kind == MessageKind::MethodCall
                    && message.destination.as_deref() == Some(SECRET_SERVICE_NAME)
            })
        };

        let unlock_body = vec![Value::Array {
            element: "o".to_owned(),
            items: vec![Value::ObjectPath(COLLECTION_PATH.to_owned())],
        }];
        let unlock_serial = private.send(program_call(
            SECRET_PATH,
            SECRET_INTERFACE,
            "Unlock",
            unlock_body.clone(),
        ));
        let prompt_serial = private.send(program_call(
            U1,
            PROMPT_INTERFACE,
            "Prompt",
            vec![Value::Str(String::new())],
        ));

        let first = next_keyring_call(&mut login);
        assert_eq!(
            (
                first.path.as_deref(),
                first.interface.as_deref(),
                first.member.as_deref(),
                &first.body,
            ),
            (
                Some(SECRET_PATH),
                Some(SECRET_INTERFACE),
                Some("Unlock"),
                &unlock_body,
            )
        );
        let second = next_keyring_call(&mut login);
        assert_eq!(
            (
                second.path.as_deref(),
                second.interface.as_deref(),
                second.member.as_deref(),
                second.body.as_slice(),
            ),
            (Some(U1), Some(PROMPT_INTERFACE), Some("Dismiss"), &[][..])
        );

        let empty_paths = Value::Array {
            element: "o".to_owned(),
            items: Vec::new(),
        };
        let mut unlock_reply = Message::reply_to(
            &first,
            vec![empty_paths.clone(), Value::ObjectPath(U1.to_owned())],
        );
        unlock_reply.sender = Some(LOGIN_KEYRING.to_owned());
        login.send(unlock_reply);
        let mut completed = Message::signal(U1, PROMPT_INTERFACE, "Completed").with_body(vec![
            Value::Bool(true),
            Value::Variant(Box::new(empty_paths)),
        ]);
        completed.sender = Some(LOGIN_KEYRING.to_owned());
        login.send(completed);
        let mut dismiss_reply = Message::reply_to(&second, Vec::new());
        dismiss_reply.sender = Some(LOGIN_KEYRING.to_owned());
        login.send(dismiss_reply);

        let returned_unlock = private.next(|_| true);
        assert_eq!(returned_unlock.kind, MessageKind::MethodReturn);
        assert_eq!(returned_unlock.reply_serial, Some(unlock_serial));
        let received_signal = private.next(|_| true);
        assert!(received_signal.is(PROMPT_INTERFACE, "Completed"));
        assert_eq!(received_signal.destination.as_deref(), Some(PROGRAM));
        let received_prompt = private.next(|_| true);
        assert_eq!(received_prompt.kind, MessageKind::MethodReturn);
        assert_eq!(received_prompt.reply_serial, Some(prompt_serial));

        drop(private);
        assert!(
            bridge.join().expect("the bridge thread ran").is_ok(),
            "the bridge did not end cleanly with its private bus"
        );
        let remaining: Vec<_> = login
            .rest()
            .into_iter()
            .filter(|message| {
                message.kind == MessageKind::MethodCall
                    && message.destination.as_deref() == Some(SECRET_SERVICE_NAME)
            })
            .collect();
        assert!(
            remaining.is_empty(),
            "unexpected extra keyring calls: {remaining:?}"
        );
    }

    #[test]
    fn the_bridge_is_published_only_when_there_is_a_login_bus_to_reuse() {
        let root = tempfile::tempdir().expect("a session runtime directory");
        let services = root.path().join("services");
        fs::create_dir(&services).expect("a service directory");
        let login_bus = root.path().join("login-bus");
        seeddesk_atomic_file::write(&login_bus, []).expect("stand in for the login bus socket");

        publish_for(root.path(), &services, &login_bus).expect("publish the keyring bridge");
        let service = services.join(format!("{SECRET_SERVICE_NAME}.service"));
        let executable = root.path().join(BRIDGE_EXECUTABLE);
        assert_eq!(
            fs::read_to_string(&service).expect("read the service file"),
            format!(
                "[D-BUS Service]\nName={SECRET_SERVICE_NAME}\nExec={} {BRIDGE_ARGUMENT}\n",
                executable.display()
            )
        );
        assert_eq!(
            fs::read_link(&executable).expect("read the bridge link"),
            PathBuf::from(format!("/proc/{}/exe", std::process::id()))
        );

        fs::remove_file(&login_bus).expect("remove the stand-in login bus");
        publish_for(root.path(), &services, &login_bus).unwrap();
        assert!(
            !service.exists(),
            "a stale bridge would replace the machine's keyring when no login bus exists"
        );
    }
}
