//! One private bus connection owns ordered tracker facts and exact native calls.
use super::*;
use crate::dbus::{Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};
use endpoint::{Client, Operations, Request};
use seeddesk_wait::Bound;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use tracker_protocol::{invalid, INTERFACE, PATH};
pub struct Actor {
    connection: Connection,
    daemon: String,
    registry: Arc<Mutex<lease_registry::Registry>>,
    operations: Operations,
    native: Option<std::sync::Weak<native::Native>>,
    verified: std::collections::BTreeSet<String>,
}
impl Actor {
    pub fn bootstrap(
        connection: Connection,
        daemon: String,
        bound: &impl Bound,
    ) -> Result<Self, Failure> {
        let mut actor = Self {
            connection,
            daemon,
            registry: Arc::new(Mutex::new(lease_registry::Registry::new())),
            operations: Operations::new(),
            native: None,
            verified: std::collections::BTreeSet::new(),
        };
        for rule in [
            format!("type='signal',sender='{}',path='{PATH}',interface='{INTERFACE}'",actor.daemon),
            format!("type='signal',sender='{BUS_SERVICE}',path='{BUS_PATH}',interface='{BUS_INTERFACE}',member='NameOwnerChanged'"),
        ] {
            let reply=actor.control(BUS_SERVICE,BUS_PATH,BUS_INTERFACE,"AddMatch",vec![Value::Str(rule)],bound)?;
            if !reply.body.is_empty() { return Err(invalid()); }
        }
        let reply = actor.control(
            BUS_SERVICE,
            BUS_PATH,
            BUS_INTERFACE,
            "GetNameOwner",
            vec![Value::Str(daemon_owner::NAME.into())],
            bound,
        )?;
        if reply.body != [Value::Str(actor.daemon.clone())] {
            return Err(endpoint::lost());
        }
        Ok(actor)
    }
    pub fn register_fuse(&mut self, bound: &impl Bound) -> Result<(), Failure> {
        let daemon = self.daemon.clone();
        let reply = self.control(&daemon, PATH, INTERFACE, "RegisterFuse", Vec::new(), bound)?;
        if !reply.body.is_empty() {
            return Err(invalid());
        }
        self.refresh(bound)
    }
    pub fn client(
        &self,
        output: native::Output,
    ) -> Result<(Client, mpsc::Receiver<Request>), Failure> {
        let (sender, received) = mpsc::sync_channel(32).map_err(io_failure)?;
        Ok((
            Client {
                sender,
                registry: Arc::clone(&self.registry),
                output,
            },
            received,
        ))
    }
    pub fn run(mut self, native: &Arc<native::Native>, received: mpsc::Receiver<Request>) {
        self.native = Some(Arc::downgrade(native));
        let output = native.endpoint.output.clone();
        std::thread::spawn(move || {
            if let Err(failure) = self.drive(received) {
                native::terminal_receipt(&output, failure, None);
                // Pending native stages stay owned until supervisor descendant reaping.
                std::process::exit(1);
            }
        });
    }
    fn retire(&self, handles: Vec<Handle>) {
        if let Some(native) = self.native.as_ref().and_then(std::sync::Weak::upgrade) {
            native.retire(handles);
        }
    }
    fn owner_lost(&mut self, owner: &str) -> Result<(), Failure> {
        let handles = self.registry.lock().unwrap().owner_lost(owner)?;
        self.retire(handles);
        self.verified.remove(owner);
        self.operations.owner_lost(owner)
    }
    fn signal(&mut self, message: &Message) -> Result<(), Failure> {
        if message.kind != MessageKind::Signal {
            return Ok(());
        }
        if message.sender.as_deref() == Some(BUS_SERVICE)
            && message.path.as_deref() == Some(BUS_PATH)
            && message.is(BUS_INTERFACE, "NameOwnerChanged")
        {
            if message.unix_fd_count() != 0 {
                return Err(invalid());
            }
            let [Value::Str(name), Value::Str(old), Value::Str(new)] = message.body.as_slice()
            else {
                return Err(invalid());
            };
            if name == daemon_owner::NAME && new != &self.daemon {
                return Err(endpoint::lost());
            }
            if name == &self.daemon && !old.is_empty() && new.is_empty() {
                return Err(endpoint::lost());
            }
            if tracker_protocol::unique(name) && !old.is_empty() && new.is_empty() {
                // Unique-owner loss is real route death, unlike a presentation wrapper.
                self.owner_lost(name)?;
            }
        } else if message.sender.as_deref() == Some(&self.daemon)
            && message.path.as_deref() == Some(PATH)
            && message.interface.as_deref() == Some(INTERFACE)
        {
            if message.unix_fd_count() != 0 {
                return Err(invalid());
            }
            let [value] = message.body.as_slice() else {
                return Err(invalid());
            };
            let record = tracker_protocol::record(value)?;
            match message.member.as_deref() {
                Some("Mounted") => {
                    let known = self.verified.contains(&record.key.owner);
                    let mut registry = self.registry.lock().unwrap();
                    registry.add(record)?;
                    if !known {
                        registry.complete = false;
                    }
                }
                Some("Unmounted") => {
                    let handles = self.registry.lock().unwrap().remove(&record.key)?;
                    self.retire(handles);
                    // Keep original calls pending. Unmounted may precede either
                    // the successful OR failed original Unmount method reply.
                }
                _ => return Err(invalid()),
            }
        }
        Ok(())
    }
    fn pump(&mut self) -> Result<Vec<Message>, Failure> {
        self.connection.flush().map_err(|_| endpoint::lost())?;
        let messages = self.connection.receive().map_err(|_| endpoint::lost())?;
        if self.connection.is_closed() {
            return Err(endpoint::lost());
        }
        Ok(messages)
    }
    fn wait(&self, bound: &impl Bound, wake: Option<BorrowedFd<'_>>) -> Result<(), Failure> {
        if bound.remaining().is_none() {
            return Err(endpoint::lost());
        }
        if self.connection.has_buffered_message() {
            return Ok(());
        }
        // SAFETY: connection owns this socket throughout the wait; no mutation occurs.
        let socket = unsafe { BorrowedFd::borrow_raw(self.connection.as_raw_fd()) };
        let interest = if self.connection.wants_write() {
            seeddesk_wait::Interest::Writable
        } else {
            seeddesk_wait::Interest::Readable
        };
        let mut fds = vec![(socket, interest)];
        if let Some(wake) = wake {
            fds.push((wake, seeddesk_wait::Interest::Readable));
        }
        let operation = self.operations.deadline();
        let combined = Combined {
            outer: bound,
            operation,
        };
        if seeddesk_wait::first_ready(&fds, &combined)
            .map_err(io_failure)?
            .is_none()
        {
            return Err(endpoint::lost());
        }
        Ok(())
    }
    fn control(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<Value>,
        bound: &impl Bound,
    ) -> Result<Message, Failure> {
        if bound.remaining().is_none() {
            return Err(endpoint::lost());
        }
        let mut request = Message::call(destination, path, interface, member).with_body(body);
        request.flags |= 2;
        let serial = self
            .connection
            .send(request)
            .map_err(|_| endpoint::lost())?;
        loop {
            if bound.remaining().is_none() {
                return Err(endpoint::lost());
            }
            let mut answer = None;
            for message in self.pump()? {
                self.signal(&message)?;
                if message.reply_serial == Some(serial) {
                    if message.sender.as_deref() != Some(destination)
                        || !(message.kind == MessageKind::MethodReturn
                            || member == "GetNameOwner"
                                && message.kind == MessageKind::Error
                                && message.error_name.as_deref()
                                    == Some("org.freedesktop.DBus.Error.NameHasNoOwner")
                                && matches!(message.body.as_slice(),[Value::Str(s)] if s.len()<=MAX_TEXT))
                        || message.unix_fd_count() != 0
                    {
                        return Err(invalid());
                    }
                    if member == "ListMounts2" {
                        let records = tracker_protocol::records(&message.body)?;
                        let handles = {
                            let mut registry = self.registry.lock().unwrap();
                            let retired = registry.reconcile(records)?;
                            registry.complete = false;
                            retired
                        };
                        self.retire(handles);
                    }
                    answer = Some(message);
                } else {
                    self.operations.observe(message, &mut self.connection)?;
                }
            }
            self.operations.check()?;
            if let Some(answer) = answer {
                return Ok(answer);
            }
            self.wait(bound, None)?;
        }
    }
    fn refresh(&mut self, bound: &impl Bound) -> Result<(), Failure> {
        self.registry.lock().unwrap().complete = false;
        let daemon = self.daemon.clone();
        let reply = self.control(
            &daemon,
            PATH,
            INTERFACE,
            "ListMounts2",
            vec![Value::Bool(false)],
            bound,
        )?;
        tracker_protocol::records(&reply.body)?;
        let reply = self.control(
            BUS_SERVICE,
            BUS_PATH,
            BUS_INTERFACE,
            "GetNameOwner",
            vec![Value::Str(daemon_owner::NAME.into())],
            bound,
        )?;
        if reply.body != [Value::Str(self.daemon.clone())] {
            return Err(endpoint::lost());
        }
        loop {
            let next = self
                .registry
                .lock()
                .unwrap()
                .keys()
                .into_iter()
                .map(|k| k.owner)
                .find(|owner| !self.verified.contains(owner));
            let Some(owner) = next else {
                break;
            };
            let reply = self.control(
                BUS_SERVICE,
                BUS_PATH,
                BUS_INTERFACE,
                "GetNameOwner",
                vec![Value::Str(owner.clone())],
                bound,
            )?;
            if reply.kind == MessageKind::Error {
                self.owner_lost(&owner)?;
            } else if reply.body == [Value::Str(owner.clone())] {
                self.verified.insert(owner);
            } else {
                return Err(invalid());
            }
        }
        self.registry.lock().unwrap().complete = true;
        Ok(())
    }
    fn drive(&mut self, received: mpsc::Receiver<Request>) -> Result<(), Failure> {
        loop {
            self.operations.check()?;
            for _ in 0..32 {
                match received.try_recv() {
                    Ok(Request::Call(call)) => {
                        if !self.registry.lock().unwrap().valid(&call.lease) {
                            let _ = call.answer.try_send(Err(stale()));
                            continue;
                        }
                        self.operations.admit(*call, &mut self.connection)?;
                    }
                    Ok(Request::Refresh(bound, reply)) => {
                        self.refresh(&*bound)?;
                        let _ = reply.try_send(());
                    }
                    Ok(Request::Fence(bound, done)) => {
                        if self.operations.fences.len() >= 12 {
                            return Err(busy());
                        }
                        self.operations.fences.push((bound, done));
                    }
                    Ok(Request::Forget(handle)) => {
                        self.operations.forget(&handle);
                    }
                    Ok(Request::Cancel(handle)) => {
                        self.operations.cancel(&handle, &mut self.connection)?
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(()),
                }
            }
            for message in self.pump()? {
                self.signal(&message)?;
                self.operations.observe(message, &mut self.connection)?;
            }
            self.operations.check()?;
            if let Some(bound) = self.operations.deadline() {
                self.wait(bound, Some(received.as_fd()))?;
            } else {
                self.wait(&seeddesk_wait::Forever, Some(received.as_fd()))?;
            }
        }
    }
}

struct Combined<'a, B> {
    outer: &'a B,
    operation: Option<&'a seeddesk_core::clock::Until>,
}
impl<B: Bound> Bound for Combined<'_, B> {
    fn remaining(&self) -> Option<std::time::Duration> {
        let outer = self.outer.remaining()?;
        match self.operation {
            Some(operation) => Some(outer.min(operation.remaining()?)),
            None => Some(outer),
        }
    }
    fn moved(&self) -> Option<&seeddesk_wait::Wake> {
        self.outer
            .moved()
            .or_else(|| self.operation.and_then(Bound::moved))
    }
}
#[cfg(test)]
#[path = "test_tracker.rs"]
mod tests;
