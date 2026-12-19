//! Fault-only generic relay probe, activated by the launch's real daemon.
//! The daemon's authenticated sender facts and kernel birth are revalidated;
//! the control client cannot supply a PID, application ID or principal.

use crate::dbus::{Connection, Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};
use crate::service_identity::AuthenticatedBusPeer;
use anyhow::{ensure, Context, Result};
use seeddesk_core::{desktop_service, service_principal::DelegatedProcessIdentity};
use std::{fs, time::Duration};

pub(super) const ARGUMENT: &str = "--seeddesk-headless-service-relay";
pub(super) const UNREGISTERED_ARGUMENT: &str = "--seeddesk-headless-unregistered-relay";
const NAME: &str = "org.seeddesk.HeadlessRelay";
pub(super) const UNREGISTERED_NAME: &str = "org.seeddesk.HeadlessUnregisteredRelay";

fn caller(connection: &mut Connection, sender: &str) -> Result<u32> {
    let serial = connection.send(
        Message::call(
            BUS_SERVICE,
            BUS_PATH,
            BUS_INTERFACE,
            "GetConnectionUnixProcessID",
        )
        .with_body(vec![Value::Str(sender.to_owned())]),
    )?;
    let reply = connection.await_reply(serial)?;
    match reply.body.as_slice() {
        [Value::Uint32(pid)] if *pid > 0 => Ok(*pid),
        _ => anyhow::bail!("bus did not attest a caller process"),
    }
}

fn birth(pid: u32) -> Result<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    ensure!(
        stat.rsplit_once(')')
            .and_then(|(_, tail)| tail.split_whitespace().next())
            .is_some_and(|state| !matches!(state, "Z" | "X" | "x")),
        "caller ended"
    );
    seeddesk_core::session_control::process_start_ticks(&stat)
}

pub(super) fn run(register: bool) -> Result<()> {
    let name = if register { NAME } else { UNREGISTERED_NAME };
    let socket = crate::appearance::socket_of(&std::env::var("DBUS_SESSION_BUS_ADDRESS")?)?;
    // SAFETY: getuid only reads this process's credentials.
    let uid = unsafe { libc::getuid() };
    let mut service = Connection::open(&socket, uid)?;
    let mut identity = Connection::open(&socket, uid)?;
    let service_peer = AuthenticatedBusPeer::authenticate(&service)?;
    let identity_peer = AuthenticatedBusPeer::authenticate(&identity)?;
    ensure!(
        service_peer.same_process(&identity_peer),
        "identity bus differs"
    );
    let endpoint = desktop_service::socket_path(uid);
    if register {
        ensure!(
            desktop_service::register_principal_relay(&endpoint, Duration::from_secs(120))?,
            "relay registration refused"
        );
    }
    let serial = service.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
            .with_body(vec![Value::Str(name.to_owned()), Value::Uint32(4)]),
    )?;
    ensure!(
        service.await_reply(serial)?.body == vec![Value::Uint32(1)],
        "probe name unavailable"
    );
    loop {
        service.flush()?;
        for call in service.receive()? {
            if call.is(name, "Register") {
                let registered =
                    desktop_service::register_principal_relay(&endpoint, Duration::from_secs(120))?;
                service.send(Message::reply_to(&call, vec![Value::Bool(registered)]))?;
                continue;
            }
            if !call.is(name, "Call") {
                continue;
            }
            let [Value::Bytes(body)] = call.body.as_slice() else {
                anyhow::bail!("malformed probe call");
            };
            service_peer.revalidate(&service)?;
            identity_peer.revalidate(&identity)?;
            let sender = call
                .sender
                .as_deref()
                .context("caller has no unique sender")?;
            let pid = caller(&mut identity, sender)?;
            let start_ticks = birth(pid)?;
            ensure!(
                caller(&mut identity, sender)? == pid && birth(pid)? == start_ticks,
                "caller changed"
            );
            service_peer.revalidate(&service)?;
            identity_peer.revalidate(&identity)?;
            let answer = desktop_service::call_as_process(
                &endpoint,
                body,
                None,
                Some(DelegatedProcessIdentity { pid, start_ticks }),
                Duration::from_secs(120),
            )?;
            service.send(Message::reply_to(&call, vec![Value::Bytes(answer)]))?;
        }
        ensure!(!service.is_closed(), "probe bus ended");
        service.wait(None);
    }
}
