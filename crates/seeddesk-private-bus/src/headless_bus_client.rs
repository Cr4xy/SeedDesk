//! Fault-only bus traffic from an actual launch root or same-image descendant.
//! The control connection carries messages, never process attribution.

use super::*;
use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;

pub const ARGUMENT: &str = "--seeddesk-headless-bus-client";
pub const ROOT_ARGUMENT: &str = "--seeddesk-headless-root-bus-client";
const INTERFACE: &str = "org.seeddesk.HeadlessClient";

pub fn run(path: &Path) -> Result<()> {
    let socket = unix_socket_from_bus_address(&env::var(SESSION_BUS_ADDRESS_ENVIRONMENT)?)?;
    // SAFETY: getuid only reads this process's credentials.
    let mut bus = Connection::open(&socket, unsafe { libc::getuid() })?;
    let stream = UnixStream::connect(path)?;
    let _end = seeddesk_core::socket_end::EndOnDrop::new(stream.try_clone()?);
    let mut control = Connection::from_peer(stream)?;
    control.send(
        Message::signal("/org/seeddesk/HeadlessClient", INTERFACE, "Ready").with_body(vec![
            Value::Uint32(std::process::id()),
            Value::Str(bus.unique_name().to_owned()),
            Value::Str(socket.to_string_lossy().into_owned()),
        ]),
    )?;
    let mut replies = BTreeMap::new();
    loop {
        control.flush()?;
        bus.flush()?;
        for message in control.receive()? {
            if message.is(INTERFACE, "RegisterRelay") {
                ensure!(
                    message.body.is_empty() && message.unix_fd_count() == 0,
                    "malformed relay registration"
                );
                let registered = service_relay_launcher::register_original_domain()?;
                control.send(Message::reply_to(&message, vec![Value::Bool(registered)]))?;
                continue;
            }
            if message.is(INTERFACE, "DelegatedServiceCall") {
                let [Value::Bytes(body)] = message.body.as_slice() else {
                    bail!("malformed delegated service call");
                };
                ensure!(
                    message.unix_fd_count() == 0,
                    "delegated service call carried descriptors"
                );
                let pid = std::process::id();
                let process =
                    seeddesk_core::process_facts::reference(Path::new("/proc/self"), pid)?
                        .context("headless client process disappeared")?;
                let endpoint =
                    seeddesk_core::desktop_service::socket_path(unsafe { libc::getuid() });
                let answer = seeddesk_core::desktop_service::call_as_process(
                    &endpoint,
                    body,
                    None,
                    Some(seeddesk_core::service_principal::DelegatedProcessIdentity {
                        pid: process.pid,
                        start_ticks: process.start_ticks,
                    }),
                    Duration::from_secs(120),
                )?;
                control.send(Message::reply_to(&message, vec![Value::Bytes(answer)]))?;
                continue;
            }
            if message.is(INTERFACE, "ServiceCall") {
                let [Value::Bytes(body)] = message.body.as_slice() else {
                    bail!("malformed direct service call");
                };
                // SAFETY: getuid only reads this process's credentials.
                let endpoint =
                    seeddesk_core::desktop_service::socket_path(unsafe { libc::getuid() });
                let answer = seeddesk_core::desktop_service::call(
                    &endpoint,
                    body,
                    None,
                    None,
                    Duration::from_secs(120),
                )?;
                control.send(Message::reply_to(&message, vec![Value::Bytes(answer)]))?;
                continue;
            }
            let serial = message.serial;
            let expects_reply = message.expects_reply();
            let forwarded = bus.send(message)?;
            if expects_reply {
                replies.insert(forwarded, serial);
            }
        }
        for mut message in bus.receive()? {
            if let Some(serial) = message.reply_serial {
                message.reply_serial =
                    Some(replies.remove(&serial).context("unmatched bus reply")?);
            }
            control.send(message)?;
        }
        if control.is_closed() || bus.is_closed() {
            return Ok(());
        }
        control.flush()?;
        bus.flush()?;
        let mut descriptors = [
            libc::pollfd {
                fd: control.fd(),
                events: libc::POLLIN
                    | if control.wants_write() {
                        libc::POLLOUT
                    } else {
                        0
                    },
                revents: 0,
            },
            libc::pollfd {
                fd: bus.fd(),
                events: libc::POLLIN | if bus.wants_write() { libc::POLLOUT } else { 0 },
                revents: 0,
            },
        ];
        // SAFETY: both connections retain these descriptors throughout poll.
        if unsafe { libc::poll(descriptors.as_mut_ptr(), 2, -1) } < 0
            && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
        {
            return Err(io::Error::last_os_error().into());
        }
    }
}
