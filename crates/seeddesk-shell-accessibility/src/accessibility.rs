//! Accessibility discovery relay for applications' private session buses; only `org.a11y.Bus` and
//! `org.a11y.Status` at the standard launcher object cross.
//! Applications join the returned accessibility bus directly and never receive connections to other
//! login-session services.
use crate::{
    appearance,
    dbus::{Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE},
};
use anyhow::{bail, Context, Result};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub const ARGUMENT: &str = "--seeddesk-accessibility";
const NAME: &str = "org.a11y.Bus";
const PATH: &str = "/org/a11y/bus";
const STATUS: &str = "org.a11y.Status";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const EXECUTABLE: &str = "accessibility";
const MAX_PENDING: usize = 64;

fn login_socket(uid: u32) -> PathBuf {
    PathBuf::from(format!("/run/user/{uid}/bus"))
}

pub fn publish(root: &Path, services: &Path, uid: u32) -> Result<()> {
    publish_for(root, services, &login_socket(uid))
}
fn publish_for(root: &Path, services: &Path, login: &Path) -> Result<()> {
    let service = services.join(format!("{NAME}.service"));
    if !login.exists() {
        match fs::remove_file(service) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        return Ok(());
    }
    let executable = root.join(EXECUTABLE);
    let command = format!("{} {ARGUMENT}", executable.display());
    if command.split_whitespace().count() != 2 {
        bail!("the accessibility service command requires two words");
    }
    let staged = root.join(format!("{EXECUTABLE}.staged"));
    let _ = fs::remove_file(&staged);
    std::os::unix::fs::symlink(format!("/proc/{}/exe", std::process::id()), &staged)?;
    fs::rename(staged, executable)?;
    let contents = format!("[D-BUS Service]\nName={NAME}\nExec={command}\n");
    if fs::read_to_string(&service).ok().as_deref() != Some(&contents) {
        seeddesk_atomic_file::write(service, contents)?;
    }
    Ok(())
}

/// Exact standard methods; this must never become a caller-selected login
/// destination, path, interface or arbitrary property route.
fn permitted(call: &Message) -> bool {
    if call.kind != MessageKind::MethodCall || call.path.as_deref() != Some(PATH) {
        return false;
    }
    match (
        call.interface.as_deref(),
        call.member.as_deref(),
        call.body.as_slice(),
    ) {
        (Some(NAME), Some("GetAddress"), []) => true,
        (Some(PROPERTIES), Some("GetAll"), [Value::Str(interface)]) => interface == STATUS,
        (Some(PROPERTIES), Some("Get"), [Value::Str(interface), Value::Str(property)]) => {
            interface == STATUS && matches!(property.as_str(), "IsEnabled" | "ScreenReaderEnabled")
        }
        (
            Some(PROPERTIES),
            Some("Set"),
            [Value::Str(interface), Value::Str(property), Value::Variant(value)],
        ) => {
            interface == STATUS
                && matches!(property.as_str(), "IsEnabled" | "ScreenReaderEnabled")
                && matches!(**value, Value::Bool(_))
        }
        _ => false,
    }
}

#[derive(Clone)]
struct Caller {
    serial: u32,
    sender: Option<String>,
}
struct PendingCaller {
    caller: Caller,
    owner: Option<String>,
}
fn outbound(mut call: Message) -> (Message, Caller) {
    let caller = Caller {
        serial: call.serial,
        sender: call.sender.take(),
    };
    call.serial = 0;
    call.reply_serial = None;
    call.destination = Some(NAME.into());
    (call, caller)
}
fn inbound(mut reply: Message, caller: Caller) -> Message {
    reply.serial = 0;
    reply.reply_serial = Some(caller.serial);
    reply.destination = caller.sender;
    reply.sender = None;
    reply
}

/// The login bus authenticates the launcher's unique owner. Never relay a
/// similarly shaped signal from another service, or from a retired owner.
#[derive(Default)]
struct StatusRelay {
    owner: Option<String>,
    query: Option<u32>,
    refresh: Option<(u32, String)>,
}

impl StatusRelay {
    fn owner_message(&mut self, message: &Message) -> bool {
        if message.sender.as_deref() != Some(BUS_SERVICE) {
            return false;
        }
        let owner = if self.query.is_some() && message.reply_serial == self.query {
            self.query = None;
            match (message.kind, message.body.as_slice()) {
                (MessageKind::MethodReturn, [Value::Str(owner)]) if owner.starts_with(':') => {
                    Some(owner.clone())
                }
                (MessageKind::Error, _) => None,
                _ => return false,
            }
        } else if message.kind == MessageKind::Signal
            && message.path.as_deref() == Some(BUS_PATH)
            && message.is(BUS_INTERFACE, "NameOwnerChanged")
        {
            let [Value::Str(name), Value::Str(_old), Value::Str(new)] = message.body.as_slice()
            else {
                return false;
            };
            if name != NAME || (!new.is_empty() && !new.starts_with(':')) {
                return false;
            }
            (!new.is_empty()).then(|| new.clone())
        } else {
            return false;
        };
        if self.owner == owner {
            return false;
        }
        self.owner = owner;
        self.refresh = None;
        true
    }

    fn changed(&mut self, message: &Message) -> Option<Message> {
        if message.kind != MessageKind::Signal
            || message.sender.as_deref() != self.owner.as_deref()
            || self.owner.is_none()
            || message.path.as_deref() != Some(PATH)
            || !message.is(PROPERTIES, "PropertiesChanged")
        {
            return None;
        }
        let [Value::Str(interface), changed, Value::Array { element, items }] =
            message.body.as_slice()
        else {
            return None;
        };
        if interface != STATUS || element != "s" {
            return None;
        }
        let changed = status_values(changed)?;
        let mut invalidated = Vec::new();
        for item in items {
            let Value::Str(property) = item else {
                return None;
            };
            if status_property(property) && !invalidated.contains(item) {
                invalidated.push(item.clone());
            }
        }
        if changed.is_empty() && invalidated.is_empty() {
            return None;
        }
        // A queued bootstrap reply must not undo a live transition that
        // arrived after its request. Readers can re-read invalidated values.
        self.refresh = None;
        Some(status_signal(changed, invalidated))
    }

    fn refreshed(&mut self, message: &Message) -> Option<Message> {
        let (serial, owner) = self.refresh.as_ref()?;
        if message.reply_serial != Some(*serial)
            || message.sender.as_deref() != Some(owner.as_str())
        {
            return None;
        }
        self.refresh = None;
        if message.kind != MessageKind::MethodReturn {
            return None;
        }
        let [values] = message.body.as_slice() else {
            return None;
        };
        let changed = status_values(values)?;
        (!changed.is_empty()).then(|| status_signal(changed, Vec::new()))
    }
}

fn status_property(property: &str) -> bool {
    matches!(property, "IsEnabled" | "ScreenReaderEnabled")
}

fn status_values(value: &Value) -> Option<Vec<Value>> {
    let Value::Array { element, items } = value else {
        return None;
    };
    if element != "{sv}" {
        return None;
    }
    let mut result = Vec::new();
    let mut names = Vec::new();
    for item in items {
        let Value::DictEntry(key, value) = item else {
            return None;
        };
        let Value::Str(property) = key.as_ref() else {
            return None;
        };
        if !status_property(property) {
            continue;
        }
        if !matches!(value.as_ref(), Value::Variant(value) if matches!(value.as_ref(), Value::Bool(_)))
            || names.contains(property)
        {
            return None;
        }
        names.push(property.clone());
        result.push(item.clone());
    }
    Some(result)
}

fn status_signal(changed: Vec<Value>, invalidated: Vec<Value>) -> Message {
    Message::signal(PATH, PROPERTIES, "PropertiesChanged").with_body(vec![
        Value::Str(STATUS.into()),
        Value::Array {
            element: "{sv}".into(),
            items: changed,
        },
        Value::Array {
            element: "s".into(),
            items: invalidated,
        },
    ])
}

pub fn serve() -> Result<()> {
    let address = std::env::var("DBUS_STARTER_ADDRESS")
        .context("accessibility discovery must be activated by a bus")?;
    // SAFETY: getuid always succeeds.
    let uid = unsafe { libc::getuid() };
    let mut private = Connection::open(&appearance::socket_of(&address)?, uid)?;
    let mut login = Connection::open(&login_socket(uid), uid)?;
    // Install both matches before resolving the owner. Bus ordering closes
    // the initial discovery/enable race without a status poll.
    let mut subscriptions = Vec::new();
    for rule in [
        format!("type='signal',sender='{BUS_SERVICE}',path='{BUS_PATH}',interface='{BUS_INTERFACE}',member='NameOwnerChanged',arg0='{NAME}'"),
        format!("type='signal',sender='{NAME}',path='{PATH}',interface='{PROPERTIES}',member='PropertiesChanged',arg0='{STATUS}'"),
    ] {
        subscriptions.push(login.send(
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch")
                .with_body(vec![Value::Str(rule)]),
        )?);
    }
    let mut status = StatusRelay {
        query: Some(
            login.send(
                Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
                    .with_body(vec![Value::Str(NAME.into())]),
            )?,
        ),
        ..StatusRelay::default()
    };
    let requested = private.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
            .with_body(vec![Value::Str(NAME.into()), Value::Uint32(0)]),
    )?;
    let watchdog = seeddesk_core::clock::Watchdog::named("desktop.accessibility_name");
    let deadline = watchdog.deadline(Duration::from_secs(20));
    let mut owned = false;
    let mut pending = HashMap::new();
    loop {
        private.flush()?;
        login.flush()?;
        let calls = match private.receive() {
            Ok(calls) => calls,
            Err(_) if owned => return Ok(()),
            Err(error) => return Err(error),
        };
        for call in calls {
            if call.reply_serial == Some(requested) {
                if call.kind != MessageKind::MethodReturn
                    || call.body.first().and_then(Value::as_i64) != Some(1)
                {
                    bail!("accessibility discovery name was refused");
                }
                owned = true;
            } else if call.kind == MessageKind::MethodCall {
                if !permitted(&call) {
                    private.send(Message::error_to(
                        &call,
                        "org.freedesktop.DBus.Error.UnknownMethod",
                        "only standard accessibility discovery and status are relayed",
                    ))?;
                } else if call.expects_reply() && pending.len() >= MAX_PENDING {
                    private.send(Message::error_to(
                        &call,
                        "org.freedesktop.DBus.Error.LimitsExceeded",
                        "too many accessibility discovery requests",
                    ))?;
                } else {
                    let expects_reply = call.expects_reply();
                    let (out, caller) = outbound(call);
                    let serial = login.send(out)?;
                    if expects_reply {
                        pending.insert(
                            serial,
                            PendingCaller {
                                caller,
                                owner: status.owner.clone(),
                            },
                        );
                    }
                }
            }
        }
        for reply in login.receive()? {
            if let Some(index) = subscriptions
                .iter()
                .position(|serial| reply.reply_serial == Some(*serial))
            {
                if reply.kind != MessageKind::MethodReturn
                    || reply.sender.as_deref() != Some(BUS_SERVICE)
                {
                    bail!("accessibility status subscription was refused");
                }
                subscriptions.remove(index);
                continue;
            }
            if status.owner_message(&reply) {
                // Readers that cached an older provider must re-read. A new
                // provider may not emit any change until after registration.
                private.send(status_signal(
                    Vec::new(),
                    vec![
                        Value::Str("IsEnabled".into()),
                        Value::Str("ScreenReaderEnabled".into()),
                    ],
                ))?;
                if let Some(owner) = status.owner.clone() {
                    let serial = login.send(
                        Message::call(&owner, PATH, PROPERTIES, "GetAll")
                            .with_body(vec![Value::Str(STATUS.into())]),
                    )?;
                    status.refresh = Some((serial, owner));
                }
            }
            if let Some(signal) = status.changed(&reply).or_else(|| status.refreshed(&reply)) {
                private.send(signal)?;
            }
            if matches!(reply.kind, MessageKind::MethodReturn | MessageKind::Error) {
                if let Some(pending) = reply
                    .reply_serial
                    .and_then(|serial| pending.remove(&serial))
                {
                    // A method queued on the old launcher must not publish
                    // its stale address or status after replacement.
                    let current = reply.sender.as_deref() == status.owner.as_deref()
                        && status.owner.is_some()
                        && (pending.owner.is_none() || pending.owner == status.owner);
                    let bus_error = reply.kind == MessageKind::Error
                        && reply.sender.as_deref() == Some(BUS_SERVICE);
                    let reply = if current || bus_error {
                        reply
                    } else {
                        Message::error_to(
                            &Message::call(NAME, PATH, NAME, "GetAddress"),
                            "org.freedesktop.DBus.Error.Disconnected",
                            "the accessibility launcher changed; try again",
                        )
                    };
                    private.send(inbound(reply, pending.caller))?;
                }
            } else if reply.kind == MessageKind::MethodCall {
                login.send(Message::error_to(
                    &reply,
                    "org.freedesktop.DBus.Error.UnknownMethod",
                    "discovery exposes no application objects",
                ))?;
            }
        }
        if !owned && watchdog.expired(deadline) {
            bail!("accessibility discovery name was never handed over");
        }
        private.flush()?;
        login.flush()?;
        let mut watched = [private_poll(&private), private_poll(&login)];
        // SAFETY: watched is a live array, and poll retains no pointers.
        unsafe {
            libc::poll(
                watched.as_mut_ptr(),
                watched.len() as libc::nfds_t,
                if owned { -1 } else { 100 },
            );
        }
    }
}
fn private_poll(connection: &Connection) -> libc::pollfd {
    libc::pollfd {
        fd: connection.fd(),
        events: libc::POLLIN
            | if connection.wants_write() {
                libc::POLLOUT
            } else {
                0
            },
        revents: 0,
    }
}
#[cfg(test)]
#[path = "accessibility_tests.rs"]
mod tests;
