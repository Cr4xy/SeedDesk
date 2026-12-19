//! Authentication for the document services on one application's private bus.
//!
//! A D-Bus well-known name is only a routing convenience: another process can
//! ask for the same name if its owner disappears. FileChooser sends selected
//! host objects as file descriptors, so it must never trust that convenience
//! as an identity. The session-bus holder starts these services before the
//! application and this module verifies that the resulting owner is the
//! root-installed executable in the bus daemon's own process session. Later
//! calls resolve that identity again and address its unique name, which cannot
//! be reused if the authenticated connection disappears.

use std::{fs, os::unix::fs::MetadataExt, path::Path};

use anyhow::{bail, Context, Result};

use crate::bus_call;
use crate::dbus::{Connection, Value, BUS_SERVICE};

pub const DOCUMENT_SERVICES_ARGUMENT: &str = "--document-services";
pub const DOCUMENTS_NAME: &str = "org.freedesktop.portal.Documents";
pub const PERMISSION_STORE_NAME: &str = "org.freedesktop.impl.portal.PermissionStore";

const START_REPLY_SUCCESS: i64 = 1;
const START_REPLY_ALREADY_RUNNING: i64 = 2;
const MAX_UNIQUE_NAME_BYTES: usize = 255;

#[derive(Clone, Copy)]
pub struct DocumentService {
    pub name: &'static str,
    pub executable: seeddesk_core::system_executables::SystemExecutable,
}

/// Dependency order matters: Documents asks PermissionStore while starting.
pub const DOCUMENT_SERVICES: [DocumentService; 2] = [
    DocumentService {
        name: PERMISSION_STORE_NAME,
        executable: seeddesk_core::system_executables::PERMISSION_STORE,
    },
    DocumentService {
        name: DOCUMENTS_NAME,
        executable: seeddesk_core::system_executables::DOCUMENT_PORTAL,
    },
];

/// Starts and authenticates both helpers before the holder starts the app.
#[allow(dead_code)]
pub fn preactivate(socket: &Path, uid: u32, expected_process_group: i32) -> Result<()> {
    let services = DOCUMENT_SERVICES
        .iter()
        .map(|service| {
            Ok((
                service.name,
                service.executable.resolve("private-bus document service")?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let services = services
        .iter()
        .map(|(name, executable)| (*name, executable.as_path()))
        .collect::<Vec<_>>();
    preactivate_named(socket, uid, expected_process_group, &services)
}

/// Activates declared helpers before any application can claim their names.
/// The executable paths are supplied by the desktop's declaration, never by
/// a bus client. The existing holder owns and retires their execution domain.
#[allow(dead_code)]
pub fn preactivate_named(
    socket: &Path,
    uid: u32,
    expected_process_group: i32,
    services: &[(&str, &Path)],
) -> Result<()> {
    let mut connection = Connection::open(socket, uid).context("join the new application bus")?;
    let domain = bus_execution_domain(&mut connection)?;
    if domain.process_group != expected_process_group {
        bail!("the new application bus is outside its holder's process group");
    }
    for (name, executable) in services {
        start_service(&mut connection, name)?;
        authenticated_executable_owner_in_domain(&mut connection, name, executable, domain)?;
    }
    Ok(())
}

/// Resolves the current Documents owner and binds it to the bus's execution
/// domain and the installed executable. The returned unique name is the only
/// destination to which a selected descriptor may be sent.
#[allow(dead_code)]
pub fn authenticated_documents_owner(connection: &mut Connection) -> Result<String> {
    let domain = bus_execution_domain(connection)?;
    let mut documents = None;
    for service in DOCUMENT_SERVICES {
        // A helper may have exited since launch. D-Bus activation restarts it
        // in the daemon's protected execution domain; authentication below
        // refuses a competing owner or a modified activation entry.
        start_service(connection, service.name)?;
        let owner = authenticated_owner_in_domain(connection, service, domain)?;
        if service.name == DOCUMENTS_NAME {
            documents = Some(owner);
        }
    }
    documents.context("the document service set has no Documents owner")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ExecutionDomain {
    process_group: i32,
    session: i32,
}

fn bus_execution_domain(connection: &mut Connection) -> Result<ExecutionDomain> {
    let pid = connection_process_id(connection, BUS_SERVICE)
        .context("identify the private application bus")?;
    process_execution_domain(pid).context("inspect the private application bus")
}

fn start_service(connection: &mut Connection, name: &str) -> Result<()> {
    let reply = bus_call(
        connection,
        "StartServiceByName",
        vec![Value::Str(name.to_owned()), Value::Uint32(0)],
    )
    .with_context(|| format!("start the private-bus service {name}"))?;
    match reply.body.first().and_then(Value::as_i64) {
        Some(START_REPLY_SUCCESS | START_REPLY_ALREADY_RUNNING) => Ok(()),
        _ => bail!("the private bus returned an invalid service-start result"),
    }
}

fn authenticated_owner_in_domain(
    connection: &mut Connection,
    service: DocumentService,
    domain: ExecutionDomain,
) -> Result<String> {
    let executable = service.executable.resolve("private-bus document service")?;
    authenticated_executable_owner_in_domain(connection, service.name, &executable, domain)
}

fn authenticated_executable_owner_in_domain(
    connection: &mut Connection,
    name: &str,
    executable: &Path,
    domain: ExecutionDomain,
) -> Result<String> {
    let owner = name_owner(connection, name)
        .with_context(|| format!("find the private-bus service {name}"))?;
    let pid = connection_process_id(connection, &owner)
        .with_context(|| format!("identify the private-bus service {name}"))?;
    if process_execution_domain(pid)? != domain {
        bail!("the {name} service is outside the private bus's execution domain");
    }
    if !process_runs_executable(pid, executable)? {
        bail!("the {name} service is not the declared helper");
    }
    // Bind all of the observations to the same well-known owner. Even if it
    // disappears immediately after this, a call to `owner` fails rather than
    // being rerouted to whoever acquires the well-known name next.
    if name_owner(connection, name)? != owner {
        bail!("the {name} service changed while its identity was checked");
    }
    Ok(owner)
}

fn name_owner(connection: &mut Connection, name: &str) -> Result<String> {
    let reply = bus_call(
        connection,
        "GetNameOwner",
        vec![Value::Str(name.to_owned())],
    )?;
    reply
        .body
        .first()
        .and_then(Value::as_str)
        .filter(|owner| {
            owner.starts_with(':')
                && owner.len() <= MAX_UNIQUE_NAME_BYTES
                && owner.bytes().all(|byte| !byte.is_ascii_control())
        })
        .map(ToOwned::to_owned)
        .context("the private bus returned an invalid unique owner")
}

fn connection_process_id(connection: &mut Connection, name: &str) -> Result<u32> {
    let reply = bus_call(
        connection,
        "GetConnectionUnixProcessID",
        vec![Value::Str(name.to_owned())],
    )?;
    reply
        .body
        .first()
        .and_then(Value::as_i64)
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid != 0)
        .context("the private bus returned an invalid process identifier")
}

fn process_execution_domain(pid: u32) -> Result<ExecutionDomain> {
    let pid = i32::try_from(pid).context("a private-bus process identifier is too large")?;
    // SAFETY: getpgid and getsid read kernel process metadata for the stated
    // positive PID and change no process state.
    let process_group = unsafe { libc::getpgid(pid) };
    if process_group < 0 {
        return Err(std::io::Error::last_os_error()).context("read a process group");
    }
    // SAFETY: see above.
    let session = unsafe { libc::getsid(pid) };
    if session < 0 {
        return Err(std::io::Error::last_os_error()).context("read a process session");
    }
    Ok(ExecutionDomain {
        process_group,
        session,
    })
}

fn process_runs_executable(pid: u32, expected: &Path) -> Result<bool> {
    let actual = fs::metadata(format!("/proc/{pid}/exe"))
        .context("inspect a document service executable")?;
    let expected = fs::metadata(expected).context("inspect the installed document helper")?;
    Ok(actual.is_file()
        && expected.is_file()
        && (actual.dev(), actual.ino()) == (expected.dev(), expected.ino()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executable_identity_uses_the_open_kernel_object() {
        let executable = std::env::current_exe().unwrap();
        assert!(process_runs_executable(std::process::id(), &executable).unwrap());
        assert!(!process_runs_executable(std::process::id(), Path::new("/bin/sh")).unwrap());
    }

    #[test]
    fn the_current_process_has_one_complete_execution_domain() {
        let domain = process_execution_domain(std::process::id()).unwrap();
        assert!(domain.process_group > 0);
        assert!(domain.session > 0);
    }
}
