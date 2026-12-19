//! Positive support and owner receipts distinguish unavailable discovery from no devices.
use super::*;
use crate::dbus::{Connection, Message, Value};
pub fn check(socket: &std::path::Path) -> Result<(), Failure> {
    // Both calls are bounded by the shared D-Bus transport watchdog. A newly
    // activated monitor must answer its public support method, and its unique
    // owner must stay the same across that answer.
    for name in [
        "org.gtk.vfs.MTPVolumeMonitor",
        "org.gtk.vfs.GPhoto2VolumeMonitor",
    ] {
        let mut connection = Connection::open(socket, account_uid()).map_err(|_| unavailable())?;
        let supported = call(
            &mut connection,
            Message::call(
                name,
                "/org/gtk/Private/RemoteVolumeMonitor",
                "org.gtk.Private.RemoteVolumeMonitor",
                "IsSupported",
            ),
        )?;
        if supported.body != [Value::Bool(true)] {
            return Err(unavailable());
        }
        let owner = crate::bus_call(
            &mut connection,
            "GetNameOwner",
            vec![Value::Str(name.into())],
        )
        .map_err(|_| unavailable())?;
        let unique = owner
            .body
            .first()
            .and_then(Value::as_str)
            .filter(|n| n.starts_with(':'))
            .ok_or_else(unavailable)?;
        let again = call(
            &mut connection,
            Message::call(
                unique,
                "/org/gtk/Private/RemoteVolumeMonitor",
                "org.gtk.Private.RemoteVolumeMonitor",
                "IsSupported",
            ),
        )?;
        if again.body != [Value::Bool(true)] {
            return Err(unavailable());
        }
        let after = crate::bus_call(
            &mut connection,
            "GetNameOwner",
            vec![Value::Str(name.into())],
        )
        .map_err(|_| unavailable())?;
        if after.body != owner.body {
            return Err(unavailable());
        }
    }
    Ok(())
}
fn account_uid() -> u32 {
    // SAFETY: getuid only reads the helper account identity.
    unsafe { libc::getuid() }
}
fn unavailable() -> Failure {
    Failure::new(FailureKind::MissingPackage, "Phone or camera discovery did not become available on the shared bus. Check the distribution GVfs packages and refresh the device list.")
}
fn call(connection: &mut Connection, message: Message) -> Result<Message, Failure> {
    let serial = connection.send(message).map_err(|_| unavailable())?;
    connection.await_reply(serial).map_err(|_| unavailable())
}
