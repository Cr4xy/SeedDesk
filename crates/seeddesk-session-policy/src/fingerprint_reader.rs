//! Queries root fprintd on the system bus once per desktop process on a background thread so the
//! shell never waits on D-Bus activation or slow hardware.
//! Unknown-service errors are treated as transient (retried next start), whereas fprintd's
//! NoSuchDevice reply is final because it enumerates all attached readers first.

#[cfg(not(test))]
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// No fprintd, no answer, or an answer this module does not understand.
    NoReader,
    /// fprintd answered that it has no fingerprint reader at all
    /// (`net.reactivated.Fprint.Error.NoSuchDevice`). Final for the
    /// invitation.
    NoDevice,
    /// A reader, and at least one of this account's fingers on it.
    Enrolled,
    /// A reader with none of this account's fingers on it.
    NothingEnrolled,
}

#[cfg(not(test))]
const SYSTEM_BUS: &str = "/run/dbus/system_bus_socket";
#[cfg(not(test))]
const SERVICE: &str = "net.reactivated.Fprint";
#[cfg(not(test))]
const MANAGER_PATH: &str = "/net/reactivated/Fprint/Manager";
#[cfg(not(test))]
const MANAGER_INTERFACE: &str = "net.reactivated.Fprint.Manager";
#[cfg(not(test))]
const DEVICE_INTERFACE: &str = "net.reactivated.Fprint.Device";

#[cfg(not(test))]
fn slot() -> &'static Mutex<(bool, Option<Reading>)> {
    static SLOT: OnceLock<Mutex<(bool, Option<Reading>)>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new((false, None)))
}

/// Starts the question, the first time it is asked for in this process.
#[cfg(not(test))]
pub fn request() {
    let mut held = slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if held.0 {
        return;
    }
    held.0 = true;
    let spawned = std::thread::Builder::new()
        .name("seeddesk-fingerprint-reader".to_owned())
        .spawn(|| {
            let reading = probe().unwrap_or(Reading::NoReader);
            slot()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .1 = Some(reading);
        });
    if spawned.is_err() {
        held.1 = Some(Reading::NoReader);
    }
}

#[cfg(not(test))]
pub fn take() -> Option<Reading> {
    slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .1
        .take()
}

#[cfg(test)]
pub fn request() {}

#[cfg(test)]
pub fn take() -> Option<Reading> {
    None
}

#[cfg(not(test))]
fn probe() -> anyhow::Result<Reading> {
    use crate::dbus::{Connection, Message, Value};
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let mut connection = Connection::open(std::path::Path::new(SYSTEM_BUS), uid)?;
    let serial = connection.send(Message::call(
        SERVICE,
        MANAGER_PATH,
        MANAGER_INTERFACE,
        "GetDefaultDevice",
    ))?;
    let reply = match connection.await_reply(serial) {
        Ok(reply) => reply,
        Err(error) => return Ok(default_device_refused(&format!("{error:#}"))),
    };
    let Some(Value::ObjectPath(device)) = reply.body.first() else {
        return Ok(Reading::NoReader);
    };
    // The empty name is fprintd's "the account asking", which is this one.
    let serial = connection.send(
        Message::call(SERVICE, device, DEVICE_INTERFACE, "ListEnrolledFingers")
            .with_body(vec![Value::Str(String::new())]),
    )?;
    Ok(match connection.await_reply(serial) {
        Ok(reply) => enrolled(&reply.body),
        Err(error) => refused(&format!("{error:#}")),
    })
}

#[cfg_attr(test, allow(dead_code))]
fn enrolled(body: &[crate::dbus::Value]) -> Reading {
    match body.first().and_then(crate::dbus::Value::as_array) {
        Some(fingers) if !fingers.is_empty() => Reading::Enrolled,
        Some(_) => Reading::NothingEnrolled,
        None => Reading::NoReader,
    }
}

/// fprintd errors with NoEnrolledPrints instead of returning an empty array.
#[cfg_attr(test, allow(dead_code))]
fn refused(error: &str) -> Reading {
    if error.contains("net.reactivated.Fprint.Error.NoEnrolledPrints") {
        Reading::NothingEnrolled
    } else {
        Reading::NoReader
    }
}

/// What a refused `GetDefaultDevice` says. fprintd refuses it with
/// `NoSuchDevice` once it has enumerated its readers and found none; any other
/// refusal, such as fprintd not being installed, says nothing final.
#[cfg_attr(test, allow(dead_code))]
fn default_device_refused(error: &str) -> Reading {
    if error.contains("net.reactivated.Fprint.Error.NoSuchDevice") {
        Reading::NoDevice
    } else {
        Reading::NoReader
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbus::Value;

    #[test]
    fn enrolled_fingers_and_refusals_read_as_the_invitation_needs() {
        assert_eq!(
            enrolled(&[Value::strings(["right-index-finger".to_owned()])]),
            Reading::Enrolled
        );
        assert_eq!(
            enrolled(&[Value::strings(Vec::<String>::new())]),
            Reading::NothingEnrolled
        );
        assert_eq!(enrolled(&[]), Reading::NoReader);
        assert_eq!(
            refused("the message bus refused a call: net.reactivated.Fprint.Error.NoEnrolledPrints: Failed to discover prints"),
            Reading::NothingEnrolled
        );
        assert_eq!(
            refused(
                "the message bus refused a call: net.reactivated.Fprint.Error.PermissionDenied"
            ),
            Reading::NoReader
        );
        assert_eq!(
            default_device_refused("the message bus refused a call: net.reactivated.Fprint.Error.NoSuchDevice: No devices available"),
            Reading::NoDevice
        );
        assert_eq!(
            default_device_refused("the message bus refused a call: org.freedesktop.DBus.Error.ServiceUnknown: The name net.reactivated.Fprint was not provided by any .service files"),
            Reading::NoReader
        );
        assert_eq!(
            default_device_refused(
                "the message bus refused a call: org.freedesktop.DBus.Error.NoReply"
            ),
            Reading::NoReader
        );
    }
}
