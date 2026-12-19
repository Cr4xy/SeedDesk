//! Establish the supervised daemon's identity before any client can activate GVfs.
use super::*;
use crate::dbus::{Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};
use std::{
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::process::ExitStatusExt,
    },
    process::{Child as Process, Command as Launch},
    time::Duration,
};

pub const NAME: &str = "org.gtk.vfs.Daemon";
const MATCH: &str = "type='signal',sender='org.freedesktop.DBus',path='/org/freedesktop/DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.gtk.vfs.Daemon'";

pub struct Child(pub Process);
impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Debug)]
pub struct StartFailure {
    pub failure: Failure,
    pub component: Option<lifecycle::Component>,
}
impl From<Failure> for StartFailure {
    fn from(failure: Failure) -> Self {
        Self {
            failure,
            component: None,
        }
    }
}
fn unavailable() -> StartFailure {
    Failure::new(FailureKind::Io, "The shared GVfs daemon did not establish its bus ownership. Refresh the source list to restart it.").into()
}
fn conflict() -> StartFailure {
    Failure::new(FailureKind::Busy, "A different daemon owns the private shared connection. Refresh the source list to restart it.").into()
}
fn changed() -> StartFailure {
    Failure::new(
        FailureKind::Disconnected,
        "The shared connection changed while starting. Refresh the source list to restart it.",
    )
    .into()
}
fn check(bound: &impl seeddesk_wait::Bound, child: Option<&mut Child>) -> Result<(), StartFailure> {
    if let Some(child) = child {
        if let Some(status) = child
            .0
            .try_wait()
            .map_err(|e| StartFailure::from(io_failure(e)))?
        {
            let component = lifecycle::Component::GvfsDaemon;
            return Err(StartFailure {
                failure: component.failure(status.into_raw()),
                component: Some(component),
            });
        }
    }
    if bound.remaining().is_none() {
        return Err(unavailable());
    }
    Ok(())
}

pub fn start<T>(
    socket: &std::path::Path,
    command: &mut Launch,
    dependent: impl FnOnce(Connection, String, &seeddesk_core::clock::Until) -> Result<T, Failure>,
) -> Result<(Child, T), StartFailure> {
    // GVfs 1.54.4 gvfsfusedaemon AUTO_STARTs the daemon asynchronously; own and start the daemon
    // first or a competitor can win the bus name.
    let connection = Connection::open(socket, account_uid()).map_err(|_| unavailable())?;
    let bound =
        seeddesk_core::clock::Watchdog::named("gvfs.daemon_owner").within(Duration::from_secs(5));
    Gate::prepare(connection, &bound)?.launch_with(command, &bound, dependent)
}
fn account_uid() -> u32 {
    // SAFETY: getuid only reads the isolated helper's identity.
    unsafe { libc::getuid() }
}

pub struct Gate {
    connection: Connection,
    owner: Option<String>,
}
impl Gate {
    pub fn prepare(
        connection: Connection,
        bound: &impl seeddesk_wait::Bound,
    ) -> Result<Self, StartFailure> {
        let mut gate = Self {
            connection,
            owner: None,
        };
        if !gate
            .call("AddMatch", vec![Value::Str(MATCH.into())], bound, None)?
            .body
            .is_empty()
        {
            return Err(unavailable());
        }
        // GetNameOwner is a bus-driver query: it never starts an absent service.
        let reply = gate.call("GetNameOwner", vec![Value::Str(NAME.into())], bound, None)?;
        if reply.error_name.as_deref() != Some("org.freedesktop.DBus.Error.NameHasNoOwner")
            || gate.owner.is_some()
        {
            return Err(conflict());
        }
        Ok(gate)
    }

    #[cfg(test)]
    pub fn launch<T>(
        self,
        start: impl FnOnce() -> std::io::Result<Process>,
        bound: &impl seeddesk_wait::Bound,
        dependent: impl FnOnce() -> Result<T, Failure>,
    ) -> Result<(Child, T), StartFailure> {
        self.launch_started(start, bound, |_, _, _| dependent())
    }

    pub fn launch_with<T, B: seeddesk_wait::Bound>(
        self,
        command: &mut Launch,
        bound: &B,
        dependent: impl FnOnce(Connection, String, &B) -> Result<T, Failure>,
    ) -> Result<(Child, T), StartFailure> {
        self.launch_started(|| command.spawn(), bound, dependent)
    }

    fn launch_started<T, B: seeddesk_wait::Bound>(
        mut self,
        start: impl FnOnce() -> std::io::Result<Process>,
        bound: &B,
        dependent: impl FnOnce(Connection, String, &B) -> Result<T, Failure>,
    ) -> Result<(Child, T), StartFailure> {
        check(bound, None)?;
        let mut child = Child(start().map_err(|e| StartFailure::from(io_failure(e)))?);
        let process = seeddesk_wait::Process::of_child(&child.0)
            .map_err(|e| StartFailure::from(io_failure(e)))?;
        while self.owner.is_none() {
            self.pump(bound, Some(&mut child))?;
            if self.owner.is_none() {
                self.wait(bound, Some((&mut child, &process)))?;
            }
        }
        let unique = self.owner.clone().ok_or_else(unavailable)?;
        self.verify_owner(&unique, bound, &mut child)?;
        let pid = self.call(
            "GetConnectionUnixProcessID",
            vec![Value::Str(unique.clone())],
            bound,
            Some((&mut child, &process)),
        )?;
        if pid.body != [Value::Uint32(child.0.id())] {
            return Err(conflict());
        }
        self.verify_owner(&unique, bound, &mut child)?;
        check(bound, Some(&mut child))?;
        let result = dependent(self.connection, unique, bound);
        // Preserve a real early child status even if tracker/bootstrap I/O
        // failed first. This only checks liveness; it adds no wait or budget.
        check(&seeddesk_wait::Forever, Some(&mut child))?;
        let result = result.map_err(StartFailure::from)?;
        check(bound, Some(&mut child))?;
        Ok((child, result))
    }

    fn verify_owner(
        &mut self,
        unique: &str,
        bound: &impl seeddesk_wait::Bound,
        child: &mut Child,
    ) -> Result<(), StartFailure> {
        let process = seeddesk_wait::Process::of_child(&child.0)
            .map_err(|e| StartFailure::from(io_failure(e)))?;
        let reply = self.call(
            "GetNameOwner",
            vec![Value::Str(NAME.into())],
            bound,
            Some((child, &process)),
        )?;
        if reply.body != [Value::Str(unique.into())] || self.owner.as_deref() != Some(unique) {
            return Err(changed());
        }
        Ok(())
    }

    fn observe(&mut self, message: &Message) -> Result<(), StartFailure> {
        if message.kind != MessageKind::Signal
            || message.sender.as_deref() != Some(BUS_SERVICE)
            || message.path.as_deref() != Some(BUS_PATH)
            || !message.is(BUS_INTERFACE, "NameOwnerChanged")
        {
            return Ok(());
        }
        let [Value::Str(name), Value::Str(old), Value::Str(new)] = message.body.as_slice() else {
            return Err(unavailable());
        };
        if name != NAME {
            return Ok(());
        }
        if !old.is_empty() || self.owner.is_some() {
            return Err(changed());
        }
        let valid = new.strip_prefix(':').is_some_and(|name| {
            name.contains('.')
                && name.split('.').all(|part| {
                    !part.is_empty()
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                })
        });
        if !valid || new.len() > 255 {
            return Err(unavailable());
        }
        self.owner = Some(new.clone());
        Ok(())
    }

    fn pump(
        &mut self,
        bound: &impl seeddesk_wait::Bound,
        mut child: Option<&mut Child>,
    ) -> Result<Vec<Message>, StartFailure> {
        check(bound, child.as_deref_mut())?;
        self.connection.flush().map_err(|_| unavailable())?;
        let messages = self.connection.receive().map_err(|_| unavailable())?;
        for message in &messages {
            self.observe(message)?;
        }
        if self.connection.is_closed() {
            return Err(unavailable());
        }
        check(bound, child)?;
        Ok(messages)
    }

    fn wait(
        &self,
        bound: &impl seeddesk_wait::Bound,
        mut child: Option<(&mut Child, &seeddesk_wait::Process)>,
    ) -> Result<(), StartFailure> {
        check(bound, child.as_mut().map(|(c, _)| &mut **c))?;
        if self.connection.has_buffered_message() {
            return Ok(());
        }
        // SAFETY: the connection remains alive and is not mutated during poll.
        let socket = unsafe { BorrowedFd::borrow_raw(self.connection.as_raw_fd()) };
        let interest = if self.connection.wants_write() {
            seeddesk_wait::Interest::Writable
        } else {
            seeddesk_wait::Interest::Readable
        };
        let mut descriptors = vec![(socket, interest)];
        if let Some((_, process)) = &child {
            descriptors.push((process.as_fd(), seeddesk_wait::Interest::Readable));
        }
        if seeddesk_wait::first_ready(&descriptors, bound)
            .map_err(|_| unavailable())?
            .is_none()
        {
            return Err(unavailable());
        }
        check(bound, child.map(|(c, _)| c))
    }

    fn call(
        &mut self,
        member: &str,
        body: Vec<Value>,
        bound: &impl seeddesk_wait::Bound,
        mut child: Option<(&mut Child, &seeddesk_wait::Process)>,
    ) -> Result<Message, StartFailure> {
        check(bound, child.as_mut().map(|(c, _)| &mut **c))?;
        let mut request =
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, member).with_body(body);
        request.flags |= 2; // D-Bus NO_AUTO_START; only the already-running driver is addressed.
        let serial = self.connection.send(request).map_err(|_| unavailable())?;
        loop {
            let messages = self.pump(bound, child.as_mut().map(|(c, _)| &mut **c))?;
            for message in messages {
                if message.reply_serial == Some(serial) {
                    if message.sender.as_deref() != Some(BUS_SERVICE) {
                        return Err(unavailable());
                    }
                    if message.kind == MessageKind::Error {
                        if member != "GetNameOwner"
                            || message.error_name.as_deref()
                                != Some("org.freedesktop.DBus.Error.NameHasNoOwner")
                        {
                            return Err(unavailable());
                        }
                    } else if message.kind != MessageKind::MethodReturn {
                        return Err(unavailable());
                    }
                    return Ok(message);
                }
            }
            self.wait(bound, child.as_mut().map(|(c, p)| (&mut **c, *p)))?;
        }
    }
}
