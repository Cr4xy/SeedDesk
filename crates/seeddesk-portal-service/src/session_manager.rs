//! The standard unsandboxed session-management surface offered on each
//! application's private bus.
//!
//! GTK applications use `org.gnome.SessionManager` for both
//! inhibitors and the query/end response protocol. SeedDesk implements only
//! the methods and client signals it completes; application-provided names and
//! reasons stay inside this helper, while a bounded state record crosses to
//! the broker under the launch identity the broker already trusts.

use std::{
    collections::BTreeSet,
    fs,
    os::fd::AsFd,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{bail, Context, Result};
use seeddesk_core::session_control::{
    self, EndSessionCommand, EndSessionPhase, ParticipantState, PublishedInhibitor,
    PublishedParticipant, Publisher, ServiceKind, ServiceRecord, MAX_APPLICATION_LABEL_BYTES,
    MAX_DBUS_CALLERS, MAX_DBUS_REQUESTS, MAX_DBUS_SENDER_BYTES, MAX_END_SESSION_PARTICIPANTS,
    MAX_REASON_BYTES, SESSION_MANAGER_INHIBIT_FLAGS,
};

use crate::{
    appearance::{disappeared_sender, socket_of, subscribe_to_name_disappearance},
    dbus::{
        Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
        INTROSPECTABLE_INTERFACE, PEER_INTERFACE,
    },
};

pub const ARGUMENT: &str = "--seeddesk-session-manager";

const NAME: &str = "org.gnome.SessionManager";
const PATH: &str = "/org/gnome/SessionManager";
const INTERFACE: &str = "org.gnome.SessionManager";
const CLIENT_INTERFACE: &str = "org.gnome.SessionManager.ClientPrivate";
const SERVICE_EXECUTABLE: &str = "session-manager";
const NAME_GRACE: Duration = Duration::from_secs(20);
const NAME_HANDOVER: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.session_manager_name");
const PRIMARY_OWNER: i64 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Inhibitor {
    sender: String,
    cookie: u32,
    flags: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Participant {
    sender: String,
    path: String,
    transaction: Option<u64>,
    state: ParticipantState,
}

struct State {
    inhibitors: Vec<Inhibitor>,
    participants: Vec<Participant>,
    next_cookie: u32,
    next_client: u64,
    command: Option<EndSessionCommand>,
    runtime: PathBuf,
    publisher: Publisher,
}

impl State {
    fn new(runtime: PathBuf, publisher: Publisher) -> Self {
        Self {
            inhibitors: Vec::new(),
            participants: Vec::new(),
            next_cookie: 1,
            next_client: 1,
            command: None,
            runtime,
            publisher,
        }
    }

    fn publish(&self) -> Result<()> {
        if self.inhibitors.is_empty() && self.participants.is_empty() {
            self.publisher.clear();
            return Ok(());
        }
        self.publisher.publish(
            &ServiceRecord::for_current_process(
                self.inhibitors
                    .iter()
                    .map(|inhibitor| PublishedInhibitor {
                        flags: inhibitor.flags,
                    })
                    .collect(),
                self.participants
                    .iter()
                    .map(|participant| PublishedParticipant {
                        transaction: participant.transaction,
                        state: participant.state,
                    })
                    .collect(),
            )?,
            ServiceKind::SessionManager,
        )
    }

    fn publish_or_retain(&self) {
        if let Err(error) = self.publish() {
            // A previously published pending response or inhibitor is the
            // fail-closed answer. The user can still use the shell's explicit
            // override; erasing it here could silently discard a live claim.
            eprintln!("session_manager_publication_failed error={error:#}");
        }
    }

    fn remove_sender(&mut self, sender: &str) {
        let inhibitors = self.inhibitors.len();
        let participants = self.participants.len();
        self.inhibitors
            .retain(|inhibitor| inhibitor.sender != sender);
        self.participants
            .retain(|participant| participant.sender != sender);
        if inhibitors != self.inhibitors.len() || participants != self.participants.len() {
            self.publish_or_retain();
        }
    }

    fn sync_command(&mut self, connection: &mut Connection) -> Result<()> {
        let command = match session_control::read_end_session_command(&self.runtime) {
            Ok(command) => command,
            Err(error) => {
                eprintln!("session_manager_command_rejected error={error:#}");
                None
            }
        };
        if command == self.command {
            return Ok(());
        }
        self.command = command;
        let Some(command) = command else {
            return Ok(());
        };
        for participant in &mut self.participants {
            // End is valid only for a participant that approved Query in this same transaction.
            // A client admitted just before the command was written may read as newly Registered,
            // telling the generation to run Query again.
            if command.phase == EndSessionPhase::End
                && !matches!(
                    (participant.transaction, participant.state),
                    (Some(transaction), ParticipantState::QueryApproved)
                        if transaction == command.transaction
                )
            {
                continue;
            }
            apply_command(connection, participant, command)?;
        }
        self.publish_or_retain();
        Ok(())
    }
}

pub fn publish(root: &Path, services: &Path) -> Result<()> {
    fs::create_dir_all(services).context("prepare the session-manager service directory")?;
    let executable =
        crate::dbus_endpoint::stage_service_executable(root, SERVICE_EXECUTABLE, ARGUMENT)?;
    let command = format!("{} {ARGUMENT}", executable.display());
    crate::dbus_endpoint::write_dbus_service_file(services, NAME, &command)
}

pub fn serve() -> Result<()> {
    let address = std::env::var("DBUS_STARTER_ADDRESS")
        .context("the session manager is started by a private message bus")?;
    let runtime = PathBuf::from(
        std::env::var_os("XDG_RUNTIME_DIR")
            .context("XDG_RUNTIME_DIR is missing from the private session bus")?,
    );
    // SAFETY: getuid always succeeds and reads nothing outside the caller.
    let uid = unsafe { libc::getuid() };
    let publisher = Publisher::from_environment(ServiceKind::SessionManager)?;
    serve_on(&socket_of(&address)?, uid, runtime, publisher)
}

fn serve_on(socket: &Path, uid: u32, runtime: PathBuf, publisher: Publisher) -> Result<()> {
    let changes = seeddesk_wait::Changes::of(&runtime.join(session_control::RECORD_DIRECTORY))?;
    let mut connection =
        Connection::open(socket, uid).context("join the application's private session bus")?;
    let requested = connection.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
            .with_body(vec![Value::Str(NAME.to_owned()), Value::Uint32(0)]),
    )?;
    subscribe_to_name_disappearance(&mut connection)?;
    let mut state = State::new(runtime, publisher);
    let mut owned = false;
    let deadline = NAME_HANDOVER.deadline(NAME_GRACE);
    loop {
        connection.flush()?;
        let arrived = match connection.receive() {
            Ok(arrived) => arrived,
            Err(error) if owned => {
                eprintln!("session_manager_bus_ended reason={error:#}");
                return Ok(());
            }
            Err(error) => return Err(error).context("read the private session bus"),
        };
        for message in arrived {
            if message.reply_serial == Some(requested) {
                if message.kind == MessageKind::Error
                    || message.body.first().and_then(Value::as_i64) != Some(PRIMARY_OWNER)
                {
                    bail!("the private bus refused the session manager service name");
                }
                owned = true;
            } else if let Some(sender) = disappeared_sender(&message) {
                state.remove_sender(sender);
            } else if message.kind == MessageKind::MethodCall {
                let reply = answer(&message, &mut state);
                connection.send(reply)?;
            }
        }
        if session_control_changed(&changes)? {
            state.sync_command(&mut connection)?;
        }
        if !owned && NAME_HANDOVER.expired(deadline) {
            bail!("the private bus never handed over the session manager service name");
        }
        connection.flush()?;
        wait_for_session_control(&connection, &changes, (!owned).then_some(NAME_GRACE));
    }
}

/// Call before reading replacement records so events arriving during the read remain a wake-up.
pub fn session_control_changed(changes: &seeddesk_wait::Changes) -> Result<bool> {
    let ready = seeddesk_wait::ready(
        changes,
        seeddesk_wait::Interest::Readable,
        &seeddesk_wait::Now,
    )?;
    if ready {
        changes.forget()?;
    }
    Ok(ready)
}

pub fn wait_for_session_control(
    connection: &Connection,
    changes: &seeddesk_wait::Changes,
    timeout: Option<Duration>,
) {
    wait_for_session_control_with_wake(connection, changes, timeout, None);
}

pub fn wait_for_session_control_with_wake(
    connection: &Connection,
    changes: &seeddesk_wait::Changes,
    timeout: Option<Duration>,
    wake: Option<std::os::fd::BorrowedFd<'_>>,
) {
    let mut wakes = vec![changes.as_fd()];
    wakes.extend(wake);
    connection.wait_with_wakes(timeout, &wakes);
}

fn invalid_args(call: &Message, message: &str) -> Message {
    Message::error_to(call, "org.freedesktop.DBus.Error.InvalidArgs", message)
}

fn general_error(call: &Message, message: &str) -> Message {
    Message::error_to(call, "org.gnome.SessionManager.GeneralError", message)
}

fn unique_sender(call: &Message) -> Option<&str> {
    crate::dbus_endpoint::strict_unique_sender(call, MAX_DBUS_SENDER_BYTES)
}

fn next_cookie(state: &mut State) -> Option<u32> {
    for _ in 0..=MAX_DBUS_REQUESTS {
        let cookie = state.next_cookie.max(1);
        state.next_cookie = cookie.wrapping_add(1).max(1);
        if state
            .inhibitors
            .iter()
            .all(|inhibitor| inhibitor.cookie != cookie)
        {
            return Some(cookie);
        }
    }
    None
}

fn answer(call: &Message, state: &mut State) -> Message {
    let Some(sender) = unique_sender(call) else {
        return invalid_args(
            call,
            "the session manager requires a bounded unique D-Bus sender",
        );
    };
    if call.path.as_deref() == Some(PATH) && call.is(INTERFACE, "Inhibit") {
        let [Value::Str(app_id), Value::Uint32(_window), Value::Str(reason), Value::Uint32(flags)] =
            call.body.as_slice()
        else {
            return invalid_args(call, "Inhibit expects app ID, window, reason, and flags");
        };
        if app_id.len() > MAX_APPLICATION_LABEL_BYTES
            || reason.is_empty()
            || reason.len() > MAX_REASON_BYTES
            || *flags == 0
            || *flags & !SESSION_MANAGER_INHIBIT_FLAGS != 0
        {
            return general_error(call, "Inhibit contains invalid text or flags");
        }
        if state.inhibitors.len() >= MAX_DBUS_REQUESTS {
            return Message::error_to(
                call,
                "org.gnome.SessionManager.GeneralError",
                "this private bus has reached its inhibitor limit",
            );
        }
        let callers = state
            .inhibitors
            .iter()
            .map(|inhibitor| inhibitor.sender.as_str())
            .chain(
                state
                    .participants
                    .iter()
                    .map(|participant| participant.sender.as_str()),
            )
            .collect::<BTreeSet<_>>();
        if !callers.contains(sender) && callers.len() >= MAX_DBUS_CALLERS {
            return Message::error_to(
                call,
                "org.gnome.SessionManager.GeneralError",
                "this private bus has reached its caller limit",
            );
        }
        let Some(cookie) = next_cookie(state) else {
            return Message::error_to(
                call,
                "org.gnome.SessionManager.GeneralError",
                "no inhibitor cookie is available",
            );
        };
        state.inhibitors.push(Inhibitor {
            sender: sender.to_owned(),
            cookie,
            flags: *flags,
        });
        if let Err(error) = state.publish() {
            state.inhibitors.pop();
            return Message::error_to(
                call,
                "org.gnome.SessionManager.GeneralError",
                &format!("the inhibitor could not be published: {error:#}"),
            );
        }
        Message::reply_to(call, vec![Value::Uint32(cookie)])
    } else if call.path.as_deref() == Some(PATH) && call.is(INTERFACE, "Uninhibit") {
        let [Value::Uint32(cookie)] = call.body.as_slice() else {
            return invalid_args(call, "Uninhibit expects one cookie");
        };
        let Some(index) = state
            .inhibitors
            .iter()
            .position(|inhibitor| inhibitor.cookie == *cookie)
        else {
            return general_error(call, "the inhibitor cookie is not active");
        };
        if state.inhibitors[index].sender != sender {
            return Message::error_to(
                call,
                "org.freedesktop.DBus.Error.AccessDenied",
                "only the caller that created an inhibitor may remove it",
            );
        }
        state.inhibitors.remove(index);
        state.publish_or_retain();
        Message::reply_to(call, Vec::new())
    } else if call.path.as_deref() == Some(PATH) && call.is(INTERFACE, "IsInhibited") {
        let [Value::Uint32(flags)] = call.body.as_slice() else {
            return invalid_args(call, "IsInhibited expects one flags value");
        };
        if *flags & !SESSION_MANAGER_INHIBIT_FLAGS != 0 {
            return general_error(call, "IsInhibited contains unknown flags");
        }
        Message::reply_to(
            call,
            vec![Value::Bool(
                state
                    .inhibitors
                    .iter()
                    .any(|inhibitor| inhibitor.flags & *flags != 0),
            )],
        )
    } else if call.path.as_deref() == Some(PATH) && call.is(INTERFACE, "RegisterClient") {
        let [Value::Str(app_id), Value::Str(ignored)] = call.body.as_slice() else {
            return invalid_args(call, "RegisterClient expects app ID and startup ID");
        };
        if app_id.len() > MAX_APPLICATION_LABEL_BYTES || ignored.len() > MAX_APPLICATION_LABEL_BYTES
        {
            return general_error(call, "RegisterClient contains oversized text");
        }
        if state.participants.len() >= MAX_END_SESSION_PARTICIPANTS {
            return Message::error_to(
                call,
                "org.gnome.SessionManager.GeneralError",
                "this private bus has reached its end-session client limit",
            );
        }
        if state
            .participants
            .iter()
            .any(|participant| participant.sender == sender)
        {
            return Message::error_to(
                call,
                "org.gnome.SessionManager.AlreadyRegistered",
                "this D-Bus sender already registered an end-session client",
            );
        }
        let callers = state
            .inhibitors
            .iter()
            .map(|inhibitor| inhibitor.sender.as_str())
            .chain(
                state
                    .participants
                    .iter()
                    .map(|participant| participant.sender.as_str()),
            )
            .collect::<BTreeSet<_>>();
        if !callers.contains(sender) && callers.len() >= MAX_DBUS_CALLERS {
            return Message::error_to(
                call,
                "org.gnome.SessionManager.GeneralError",
                "this private bus has reached its caller limit",
            );
        }
        // GNOME/GTK clients subscribe to the returned path only after this reply; refuse
        // registration from Query onward and re-read disk state to avoid stale cache.
        match session_control::read_end_session_command(&state.runtime) {
            Ok(Some(command))
                if matches!(command.phase, EndSessionPhase::Query | EndSessionPhase::End) =>
            {
                return Message::error_to(
                    call,
                    "org.gnome.SessionManager.NotInRunning",
                    "The session is ending, so new applications cannot register for shutdown.",
                );
            }
            Ok(_) => {}
            Err(error) => {
                return general_error(
                    call,
                    &format!("The session shutdown state could not be read: {error:#}"),
                )
            }
        }
        let path = format!("{PATH}/Client{}", state.next_client);
        state.next_client = state.next_client.saturating_add(1);
        let participant = Participant {
            sender: sender.to_owned(),
            path: path.clone(),
            transaction: None,
            state: ParticipantState::Registered,
        };
        state.participants.push(participant);
        if let Err(error) = state.publish() {
            state.participants.pop();
            return Message::error_to(
                call,
                "org.gnome.SessionManager.GeneralError",
                &format!("the end-session client could not be published: {error:#}"),
            );
        }
        Message::reply_to(call, vec![Value::ObjectPath(path)])
    } else if call.path.as_deref() == Some(PATH) && call.is(INTERFACE, "UnregisterClient") {
        let [Value::ObjectPath(path)] = call.body.as_slice() else {
            return invalid_args(call, "UnregisterClient expects one client object path");
        };
        let Some(index) = state
            .participants
            .iter()
            .position(|participant| participant.path == *path)
        else {
            return Message::error_to(
                call,
                "org.gnome.SessionManager.NotRegistered",
                "the end-session client is not registered",
            );
        };
        if state.participants[index].sender != sender {
            return Message::error_to(
                call,
                "org.freedesktop.DBus.Error.AccessDenied",
                "only the registering sender may unregister this client",
            );
        }
        state.participants.remove(index);
        state.publish_or_retain();
        Message::reply_to(call, Vec::new())
    } else if call.is(CLIENT_INTERFACE, "EndSessionResponse") {
        let [Value::Bool(approved), Value::Str(reason)] = call.body.as_slice() else {
            return invalid_args(call, "EndSessionResponse expects approval and a reason");
        };
        if reason.len() > MAX_REASON_BYTES {
            return invalid_args(call, "EndSessionResponse contains an oversized reason");
        }
        let Some(participant) = state.participants.iter_mut().find(|participant| {
            participant.path == call.path.as_deref().unwrap_or_default()
                && participant.sender == sender
        }) else {
            return Message::error_to(
                call,
                "org.gnome.SessionManager.NotRegistered",
                "the end-session client is not registered to this sender",
            );
        };
        participant.state = match participant.state {
            ParticipantState::QueryPending | ParticipantState::QueryRejected if *approved => {
                ParticipantState::QueryApproved
            }
            ParticipantState::QueryPending => ParticipantState::QueryRejected,
            ParticipantState::EndPending | ParticipantState::EndRejected if *approved => {
                ParticipantState::EndApproved
            }
            ParticipantState::EndPending => ParticipantState::EndRejected,
            _ => {
                return invalid_args(
                    call,
                    "EndSessionResponse does not match a pending end-session signal",
                );
            }
        };
        state.publish_or_retain();
        Message::reply_to(call, Vec::new())
    } else if call.is(INTROSPECTABLE_INTERFACE, "Introspect") {
        let xml = if call.path.as_deref() == Some(PATH) {
            INTROSPECTION
        } else if state
            .participants
            .iter()
            .any(|participant| Some(participant.path.as_str()) == call.path.as_deref())
        {
            CLIENT_INTROSPECTION
        } else {
            return Message::error_to(
                call,
                "org.freedesktop.DBus.Error.UnknownObject",
                "the session manager has no such object",
            );
        };
        Message::reply_to(call, vec![Value::Str(xml.to_owned())])
    } else if call.is(PEER_INTERFACE, "Ping") {
        Message::reply_to(call, Vec::new())
    } else if call.path.as_deref() != Some(PATH)
        && !state
            .participants
            .iter()
            .any(|participant| Some(participant.path.as_str()) == call.path.as_deref())
    {
        Message::error_to(
            call,
            "org.freedesktop.DBus.Error.UnknownObject",
            "the session manager has no such object",
        )
    } else {
        Message::error_to(
            call,
            "org.freedesktop.DBus.Error.UnknownMethod",
            "the session manager does not implement that method",
        )
    }
}

fn apply_command(
    connection: &mut Connection,
    participant: &mut Participant,
    command: EndSessionCommand,
) -> Result<()> {
    let mut signal = match command.phase {
        EndSessionPhase::Query => {
            participant.transaction = Some(command.transaction);
            participant.state = ParticipantState::QueryPending;
            Message::signal(&participant.path, CLIENT_INTERFACE, "QueryEndSession")
                .with_body(vec![Value::Uint32(0)])
        }
        EndSessionPhase::End => {
            participant.transaction = Some(command.transaction);
            participant.state = ParticipantState::EndPending;
            Message::signal(&participant.path, CLIENT_INTERFACE, "EndSession")
                .with_body(vec![Value::Uint32(0)])
        }
        EndSessionPhase::Cancel => {
            participant.transaction = None;
            participant.state = ParticipantState::Registered;
            Message::signal(&participant.path, CLIENT_INTERFACE, "CancelEndSession")
        }
    };
    signal.destination = Some(participant.sender.clone());
    connection.send(signal)?;
    Ok(())
}

const INTROSPECTION: &str = "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n\
<node>\n\
\x20 <interface name=\"org.gnome.SessionManager\">\n\
\x20   <method name=\"Inhibit\"><arg type=\"s\" direction=\"in\"/><arg type=\"u\" direction=\"in\"/><arg type=\"s\" direction=\"in\"/><arg type=\"u\" direction=\"in\"/><arg type=\"u\" direction=\"out\"/></method>\n\
\x20   <method name=\"Uninhibit\"><arg type=\"u\" direction=\"in\"/></method>\n\
\x20   <method name=\"IsInhibited\"><arg type=\"u\" direction=\"in\"/><arg type=\"b\" direction=\"out\"/></method>\n\
\x20   <method name=\"RegisterClient\"><arg type=\"s\" direction=\"in\"/><arg type=\"s\" direction=\"in\"/><arg type=\"o\" direction=\"out\"/></method>\n\
\x20   <method name=\"UnregisterClient\"><arg type=\"o\" direction=\"in\"/></method>\n\
\x20 </interface>\n\
\x20 <interface name=\"org.freedesktop.DBus.Introspectable\"><method name=\"Introspect\"><arg type=\"s\" direction=\"out\"/></method></interface>\n\
\x20 <interface name=\"org.freedesktop.DBus.Peer\"><method name=\"Ping\"/></interface>\n\
</node>\n";

const CLIENT_INTROSPECTION: &str = "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n\
<node>\n\
\x20 <interface name=\"org.gnome.SessionManager.ClientPrivate\">\n\
\x20   <method name=\"EndSessionResponse\"><arg type=\"b\" direction=\"in\"/><arg type=\"s\" direction=\"in\"/></method>\n\
\x20   <signal name=\"QueryEndSession\"><arg type=\"u\"/></signal>\n\
\x20   <signal name=\"EndSession\"><arg type=\"u\"/></signal>\n\
\x20   <signal name=\"CancelEndSession\"/>\n\
\x20 </interface>\n\
\x20 <interface name=\"org.freedesktop.DBus.Introspectable\"><method name=\"Introspect\"><arg type=\"s\" direction=\"out\"/></method></interface>\n\
\x20 <interface name=\"org.freedesktop.DBus.Peer\"><method name=\"Ping\"/></interface>\n\
</node>\n";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dbus::{self, current_uid, TestDbusDaemon};
    use std::thread;

    #[track_caller]
    fn ask(
        connection: &mut Connection,
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<Value>,
    ) -> Message {
        test_dbus::ask(connection, NAME, path, interface, member, body)
    }

    #[track_caller]
    fn wait_for_manager(connection: &mut Connection) {
        test_dbus::wait_for_name_owner(connection, NAME, NAME_GRACE);
    }

    #[track_caller]
    fn wait_for_signal(connection: &mut Connection, path: &str, member: &str) -> Message {
        test_dbus::wait_for_message(
            connection,
            Duration::from_secs(20),
            &format!("the session manager never sent {member}"),
            |message| {
                message.kind == MessageKind::Signal
                    && message.path.as_deref() == Some(path)
                    && message.interface.as_deref() == Some(CLIENT_INTERFACE)
                    && message.member.as_deref() == Some(member)
            },
        )
    }

    fn wait_for_record(
        runtime: &Path,
        predicate: impl Fn(&ServiceRecord) -> bool,
    ) -> ServiceRecord {
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
        loop {
            if let Some(record) =
                session_control::read_service_record(runtime, ServiceKind::SessionManager)
                    .expect("read the session-manager publication")
            {
                if predicate(&record) {
                    return record;
                }
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "the expected publication never appeared"
            );
            // The record lands in a directory the service makes itself; look
            // again.
            thread::yield_now();
        }
    }

    #[track_caller]
    fn start_service() -> (
        TestDbusDaemon,
        PathBuf,
        PathBuf,
        std::thread::JoinHandle<Result<()>>,
    ) {
        let bench = TestDbusDaemon::start();
        let socket = bench.socket();
        let runtime = bench.directory().to_path_buf();
        let publisher = Publisher::at(&runtime, ServiceKind::SessionManager, None)
            .expect("prepare a session-manager publication");
        let served = socket.clone();
        let service_runtime = runtime.clone();
        let service =
            thread::spawn(move || serve_on(&served, current_uid(), service_runtime, publisher));
        (bench, socket, runtime, service)
    }

    #[test]
    fn introspection_advertises_only_the_completed_session_protocol() {
        assert!(INTROSPECTION.contains("Inhibit"));
        assert!(INTROSPECTION.contains("RegisterClient"));
        assert!(!INTROSPECTION.contains("Shutdown"));
        assert!(CLIENT_INTROSPECTION.contains("EndSessionResponse"));
        assert!(CLIENT_INTROSPECTION.contains("CancelEndSession"));
        assert!(!CLIENT_INTROSPECTION.contains("signal name=\"Stop\""));
    }

    #[test]
    fn inhibitors_are_owned_queried_uninhibited_and_released_on_disconnect() {
        let (bench, socket, runtime, service) = start_service();
        let mut first = Connection::open(&socket, current_uid()).unwrap();
        wait_for_manager(&mut first);
        let mut second = Connection::open(&socket, current_uid()).unwrap();

        let first_cookie = ask(
            &mut first,
            PATH,
            INTERFACE,
            "Inhibit",
            vec![
                Value::Str("untrusted label".to_owned()),
                Value::Uint32(0),
                Value::Str("Saving work".to_owned()),
                Value::Uint32(1),
            ],
        )
        .body[0]
            .as_i64()
            .expect("Inhibit returns a cookie") as u32;
        let second_cookie = ask(
            &mut second,
            PATH,
            INTERFACE,
            "Inhibit",
            vec![
                Value::Str("another label".to_owned()),
                Value::Uint32(0),
                Value::Str("Background operation".to_owned()),
                Value::Uint32(1 | 8),
            ],
        )
        .body[0]
            .as_i64()
            .expect("Inhibit returns a cookie") as u32;
        let record = wait_for_record(&runtime, |record| record.inhibitors.len() == 2);
        assert_eq!(
            record.inhibitors,
            vec![
                PublishedInhibitor { flags: 1 },
                PublishedInhibitor { flags: 9 }
            ]
        );
        assert_eq!(
            ask(
                &mut first,
                PATH,
                INTERFACE,
                "IsInhibited",
                vec![Value::Uint32(1)],
            )
            .body,
            vec![Value::Bool(true)]
        );
        let foreign = ask(
            &mut second,
            PATH,
            INTERFACE,
            "Uninhibit",
            vec![Value::Uint32(first_cookie)],
        );
        assert_eq!(
            foreign.error_name.as_deref(),
            Some("org.freedesktop.DBus.Error.AccessDenied")
        );
        assert_eq!(
            ask(
                &mut first,
                PATH,
                INTERFACE,
                "Uninhibit",
                vec![Value::Uint32(first_cookie)],
            )
            .kind,
            MessageKind::MethodReturn
        );
        let record = wait_for_record(&runtime, |record| record.inhibitors.len() == 1);
        assert_eq!(record.inhibitors, vec![PublishedInhibitor { flags: 9 }]);

        drop(second);
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
        loop {
            if session_control::read_service_record(&runtime, ServiceKind::SessionManager)
                .expect("read disconnect cleanup")
                .is_none()
            {
                break;
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "disconnect kept inhibitor {second_cookie}"
            );
            let _ = ask(
                &mut first,
                PATH,
                INTERFACE,
                "IsInhibited",
                vec![Value::Uint32(1)],
            );
        }

        drop(first);
        drop(bench);
        assert!(service.join().expect("the service thread ran").is_ok());
    }

    #[test]
    fn registered_clients_answer_query_end_and_cancel_on_their_own_object() {
        let (bench, socket, runtime, service) = start_service();
        let mut program = Connection::open(&socket, current_uid()).unwrap();
        wait_for_manager(&mut program);
        let registration = ask(
            &mut program,
            PATH,
            INTERFACE,
            "RegisterClient",
            vec![
                Value::Str("untrusted label".to_owned()),
                Value::Str(String::new()),
            ],
        );
        let client_path = registration.body[0]
            .as_str()
            .expect("RegisterClient returns an object path")
            .to_owned();
        let registered = wait_for_record(&runtime, |record| record.participants.len() == 1);
        assert_eq!(
            registered.participants[0].state,
            ParticipantState::Registered
        );

        session_control::write_end_session_command(
            &runtime,
            EndSessionCommand::new(41, EndSessionPhase::Query),
        )
        .unwrap();
        assert_eq!(
            wait_for_signal(&mut program, &client_path, "QueryEndSession").body,
            vec![Value::Uint32(0)]
        );
        let pending = wait_for_record(&runtime, |record| {
            record.participants[0].state == ParticipantState::QueryPending
        });
        assert_eq!(pending.participants[0].transaction, Some(41));
        assert_eq!(
            ask(
                &mut program,
                &client_path,
                CLIENT_INTERFACE,
                "EndSessionResponse",
                vec![Value::Bool(false), Value::Str("not yet".to_owned())],
            )
            .kind,
            MessageKind::MethodReturn
        );
        wait_for_record(&runtime, |record| {
            record.participants[0].state == ParticipantState::QueryRejected
        });
        assert_eq!(
            ask(
                &mut program,
                &client_path,
                CLIENT_INTERFACE,
                "EndSessionResponse",
                vec![Value::Bool(true), Value::Str(String::new())],
            )
            .kind,
            MessageKind::MethodReturn
        );
        wait_for_record(&runtime, |record| {
            record.participants[0].state == ParticipantState::QueryApproved
        });

        session_control::write_end_session_command(
            &runtime,
            EndSessionCommand::new(41, EndSessionPhase::End),
        )
        .unwrap();
        assert_eq!(
            wait_for_signal(&mut program, &client_path, "EndSession").body,
            vec![Value::Uint32(0)]
        );
        assert_eq!(
            ask(
                &mut program,
                &client_path,
                CLIENT_INTERFACE,
                "EndSessionResponse",
                vec![Value::Bool(true), Value::Str(String::new())],
            )
            .kind,
            MessageKind::MethodReturn
        );
        wait_for_record(&runtime, |record| {
            record.participants[0].state == ParticipantState::EndApproved
        });

        session_control::write_end_session_command(
            &runtime,
            EndSessionCommand::new(41, EndSessionPhase::Cancel),
        )
        .unwrap();
        wait_for_signal(&mut program, &client_path, "CancelEndSession");
        wait_for_record(&runtime, |record| {
            record.participants[0].state == ParticipantState::Registered
                && record.participants[0].transaction.is_none()
        });
        assert_eq!(
            ask(
                &mut program,
                PATH,
                INTERFACE,
                "UnregisterClient",
                vec![Value::ObjectPath(client_path)],
            )
            .kind,
            MessageKind::MethodReturn
        );

        drop(program);
        drop(bench);
        assert!(service.join().expect("the service thread ran").is_ok());
    }

    #[test]
    fn malformed_and_oversized_session_manager_calls_never_publish_state() {
        let (bench, socket, runtime, service) = start_service();
        let mut program = Connection::open(&socket, current_uid()).unwrap();
        wait_for_manager(&mut program);
        let malformed = ask(
            &mut program,
            PATH,
            INTERFACE,
            "Inhibit",
            vec![Value::Str(String::new())],
        );
        assert_eq!(
            malformed.error_name.as_deref(),
            Some("org.freedesktop.DBus.Error.InvalidArgs")
        );
        for refused in [
            ask(
                &mut program,
                PATH,
                INTERFACE,
                "Inhibit",
                vec![
                    Value::Str("app".to_owned()),
                    Value::Uint32(0),
                    Value::Str("reason".to_owned()),
                    Value::Uint32(1 << 31),
                ],
            ),
            ask(
                &mut program,
                PATH,
                INTERFACE,
                "Inhibit",
                vec![
                    Value::Str("app".to_owned()),
                    Value::Uint32(0),
                    Value::Str(String::new()),
                    Value::Uint32(1),
                ],
            ),
            ask(
                &mut program,
                PATH,
                INTERFACE,
                "Inhibit",
                vec![
                    Value::Str("a".repeat(MAX_APPLICATION_LABEL_BYTES + 1)),
                    Value::Uint32(0),
                    Value::Str("reason".to_owned()),
                    Value::Uint32(1),
                ],
            ),
            ask(
                &mut program,
                PATH,
                INTERFACE,
                "RegisterClient",
                vec![
                    Value::Str("app".to_owned()),
                    Value::Str("s".repeat(MAX_APPLICATION_LABEL_BYTES + 1)),
                ],
            ),
        ] {
            assert_eq!(
                refused.error_name.as_deref(),
                Some("org.gnome.SessionManager.GeneralError")
            );
        }
        assert!(
            session_control::read_service_record(&runtime, ServiceKind::SessionManager)
                .unwrap()
                .is_none()
        );

        drop(program);
        drop(bench);
        assert!(service.join().expect("the service thread ran").is_ok());
    }
    fn registration_call() -> Message {
        let mut call = Message::call(NAME, PATH, INTERFACE, "RegisterClient").with_body(vec![
            Value::Str("application".into()),
            Value::Str(String::new()),
        ]);
        call.sender = Some(":1.42".into());
        call.serial = 1;
        call
    }

    #[test]
    fn registration_reads_the_latest_shutdown_command_before_allocating_any_participant() {
        for phase in [EndSessionPhase::Query, EndSessionPhase::End] {
            for cached in [
                None,
                Some(EndSessionCommand::new(3, EndSessionPhase::Cancel)),
            ] {
                let directory = tempfile::tempdir().unwrap();
                let runtime = directory.path().to_path_buf();
                let publisher = Publisher::at(&runtime, ServiceKind::SessionManager, None).unwrap();
                let mut state = State::new(runtime.clone(), publisher);
                state.command = cached;
                session_control::write_end_session_command(
                    &runtime,
                    EndSessionCommand::new(4, phase),
                )
                .unwrap();
                let refused = answer(&registration_call(), &mut state);
                assert_eq!(
                    refused.error_name.as_deref(),
                    Some("org.gnome.SessionManager.NotInRunning")
                );
                assert!(state.participants.is_empty());
                assert!(state.inhibitors.is_empty());
                assert_eq!(state.next_client, 1);
                assert_eq!(state.next_cookie, 1);
                assert_eq!(state.command, cached);
                assert!(session_control::read_service_record(
                    &runtime,
                    ServiceKind::SessionManager
                )
                .unwrap()
                .is_none());
            }
        }
        for latest in [None, Some(EndSessionPhase::Cancel)] {
            let directory = tempfile::tempdir().unwrap();
            let runtime = directory.path().to_path_buf();
            let publisher = Publisher::at(&runtime, ServiceKind::SessionManager, None).unwrap();
            let mut state = State::new(runtime.clone(), publisher);
            state.command = Some(EndSessionCommand::new(3, EndSessionPhase::Query));
            if let Some(phase) = latest {
                session_control::write_end_session_command(
                    &runtime,
                    EndSessionCommand::new(4, phase),
                )
                .unwrap();
            }
            let reply = answer(&registration_call(), &mut state);
            assert_eq!(reply.kind, MessageKind::MethodReturn);
            assert_eq!(reply.body, [Value::ObjectPath(format!("{PATH}/Client1"))]);
            assert_eq!(state.next_client, 2);
            assert_eq!(state.participants.len(), 1);
            assert_eq!(state.participants[0].state, ParticipantState::Registered);
            assert_eq!(state.participants[0].transaction, None);
        }
    }

    #[test]
    fn registration_with_unreadable_shutdown_state_fails_without_publication() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = directory.path().to_path_buf();
        let publisher = Publisher::at(&runtime, ServiceKind::SessionManager, None).unwrap();
        let mut state = State::new(runtime.clone(), publisher);
        session_control::write_end_session_command(
            &runtime,
            EndSessionCommand::new(4, EndSessionPhase::Query),
        )
        .unwrap();
        let command = runtime
            .join(session_control::RECORD_DIRECTORY)
            .join(session_control::COMMAND_RECORD);
        for invalid in [
            "not JSON",
            r#"{"schema":1,"transaction":0,"phase":"query"}"#,
        ] {
            seeddesk_atomic_file::write(&command, invalid).unwrap();
            let reply = answer(&registration_call(), &mut state);
            assert_eq!(
                reply.error_name.as_deref(),
                Some("org.gnome.SessionManager.GeneralError")
            );
            assert!(state.participants.is_empty());
            assert!(state.inhibitors.is_empty());
            assert_eq!(state.next_client, 1);
            assert!(
                session_control::read_service_record(&runtime, ServiceKind::SessionManager)
                    .unwrap()
                    .is_none()
            );
        }
        fs::remove_file(&command).unwrap();
        fs::create_dir(&command).unwrap();
        assert_eq!(
            answer(&registration_call(), &mut state)
                .error_name
                .as_deref(),
            Some("org.gnome.SessionManager.GeneralError")
        );
        assert_eq!(state.next_client, 1);
        assert!(state.participants.is_empty());
    }
}
