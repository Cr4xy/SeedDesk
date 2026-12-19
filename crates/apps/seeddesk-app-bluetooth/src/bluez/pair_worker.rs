//! One temporary connection per Pair. Its dispatcher waits on the bus, reply
//! channel and cancellation flag together; a pending human answer blocks none.
use super::{
    pairing::{Answer, Conversation, Prompt, RequestId, CAPABILITY},
    Trouble, ADAPTER_INTERFACE, DEVICE_INTERFACE, SERVICE,
};
use seeddesk_app_services::{
    dbus::{
        self, asynchronous::Channel, Connection, Message, Value, MESSAGE_TYPE_ERROR,
        MESSAGE_TYPE_METHOD_CALL, MESSAGE_TYPE_METHOD_RETURN, MESSAGE_TYPE_SIGNAL,
    },
    owned_work::RunWorkers,
    wait::{self, Interest},
};
use seeddesk_app_storage::wake_channel::Sender as UiSender;
use std::{
    os::fd::AsFd,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

const SETUP_BUDGET: Duration = Duration::from_secs(5);
const PAIR_BUDGET: Duration = Duration::from_secs(120);
const CLEANUP_BUDGET: Duration = Duration::from_secs(5);
const BUS: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const OBJECTS: &str = "org.freedesktop.DBus.ObjectManager";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Unavailable,
    Connection,
    Registration,
    DeviceGone,
    Canceled,
    /// The person left the Bluetooth page while it ran.
    Left,
    /// Settings was asked to close while it ran.
    Closing,
    /// The device called it off (`AuthenticationCanceled`).
    RemoteCanceled,
    /// BlueZ withdrew its question before it was answered (`Agent1.Cancel`),
    /// for a reason it does not say.
    Ended,
    Rejected,
    Authentication,
    Timeout,
    Link(Trouble),
    Pairing,
    Trust,
}

/// What BlueZ said when it refused a call of this pairing: its error name and
/// text, kept for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub name: String,
    pub text: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Prompt(Option<Prompt>),
    Finished(Result<(), Failure>),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub operation: u64,
    pub change: Change,
}
#[derive(Clone, Debug)]
struct Reply {
    id: RequestId,
    answer: Answer,
}

/// Dropping a page revokes authority immediately. Thread cleanup continues on
/// its own bounded lease, without blocking the UI on a service's reply.
pub struct Handle {
    replies: wait::Sender<Reply>,
    stop: Arc<wait::Flag>,
}
impl Handle {
    pub fn start(
        workers: &RunWorkers,
        operation: u64,
        adapter: String,
        device: String,
        address: String,
        updates: UiSender<Event>,
    ) -> Result<Self, Failure> {
        let (replies, queue) = wait::sync_channel(8).map_err(|_| Failure::Connection)?;
        let stop = Arc::new(wait::Flag::new().map_err(|_| Failure::Connection)?);
        let stopped = stop.clone();
        workers
            .spawn("bluetooth-pair", move || {
                let mut refused = None;
                let result = run(
                    operation,
                    adapter,
                    device.clone(),
                    &queue,
                    &stopped,
                    &updates,
                    &mut refused,
                );
                if let Some(refused) = refused {
                    eprintln!("{}", refusal_log(&address, &device, &refused, result));
                }
                let _ = updates.send(Event {
                    operation,
                    change: Change::Prompt(None),
                });
                let _ = updates.send(Event {
                    operation,
                    change: Change::Finished(result),
                });
            })
            .map_err(|_| Failure::Connection)?;
        Ok(Self { replies, stop })
    }
    pub fn respond(&self, id: RequestId, answer: Answer) -> bool {
        self.replies.try_send(Reply { id, answer }).is_ok()
    }
    pub fn cancel(&self) {
        self.stop.raise();
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// The line the log gets when BlueZ refused part of a pairing. It names the
/// device by address and bus object, since two devices may share a name, and
/// carries BlueZ's own error name and text. It never holds a pairing code.
fn refusal_log(
    address: &str,
    device: &str,
    refused: &Refused,
    result: Result<(), Failure>,
) -> String {
    format!(
        "settings: pairing with {address} ({device}) was refused: {}: {} ({result:?})",
        refused.name, refused.text
    )
}

fn run(
    operation: u64,
    adapter: String,
    device: String,
    replies: &wait::Receiver<Reply>,
    stop: &wait::Flag,
    updates: &UiSender<Event>,
    refused: &mut Option<Refused>,
) -> Result<(), Failure> {
    let (connection, owner) = open(stop)?;
    if stop.is_raised() {
        return Err(Failure::Canceled);
    }
    let bus = Channel::new(connection).map_err(|_| Failure::Connection)?;
    let mut machine = Machine::new(operation, owner, adapter, device);
    let result = converse(operation, bus, &mut machine, replies, stop, updates);
    *refused = machine.refused.take();
    result
}

fn converse(
    operation: u64,
    mut bus: Channel,
    machine: &mut Machine,
    replies: &wait::Receiver<Reply>,
    stop: &wait::Flag,
    updates: &UiSender<Event>,
) -> Result<(), Failure> {
    let mut deadline = Instant::now() + PAIR_BUDGET;
    let mut cleaning = false;
    let mut replies_open = true;
    loop {
        // Check cancellation before draining replies so a queued approval cannot beat revocation.
        if stop.is_raised() && !cleaning {
            machine.cancel(Failure::Canceled);
        }
        for _ in 0..8 {
            match replies.try_recv() {
                Ok(reply) => machine.respond(reply),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    replies_open = false;
                    machine.cancel(Failure::Canceled);
                    break;
                }
            }
        }
        if stop.is_raised() && !cleaning {
            machine.cancel(Failure::Canceled);
        }
        if Instant::now() >= deadline {
            if cleaning {
                return machine
                    .result
                    .unwrap_or(Err(machine.canceling.unwrap_or(Failure::Timeout)));
            }
            machine.cancel(Failure::Timeout);
        }
        if (machine.canceling.is_some() || machine.result.is_some()) && !cleaning {
            let reason = machine.canceling.or(machine.result.and_then(Result::err));
            if let Some(reason) = reason {
                let Some(discarded) = bus.discard_pending() else {
                    return Err(reason);
                };
                for serial in discarded {
                    machine.discarded(serial);
                }
            }
            deadline = Instant::now() + CLEANUP_BUDGET;
            cleaning = true;
        }
        for (kind, message) in std::mem::take(&mut machine.outgoing) {
            let serial = bus.send(message).map_err(|_| Failure::Connection)?;
            if let Some(kind) = kind {
                machine.sent(serial, kind);
            }
        }
        bus.flush().map_err(|_| Failure::Connection)?;
        for change in std::mem::take(&mut machine.changes) {
            updates
                .send(Event { operation, change })
                .map_err(|_| Failure::Canceled)?;
        }
        if !bus.wants_write() {
            if let Some(result) = machine.result {
                return result;
            }
        }
        for message in bus.receive().map_err(|_| Failure::Connection)? {
            machine.receive(message);
        }
        if !machine.outgoing.is_empty() || !machine.changes.is_empty() || bus.has_buffered_message()
        {
            continue;
        }
        let mut watched = vec![(bus.as_fd(), Interest::Readable)];
        if replies_open {
            watched.push((replies.as_fd(), Interest::Readable));
        }
        if !cleaning {
            watched.push((stop.as_fd(), Interest::Readable));
        }
        if bus.wants_write() {
            watched.push((bus.as_fd(), Interest::Writable));
        }
        wait::first_ready(&watched, &|| {
            deadline.checked_duration_since(Instant::now())
        })
        .map_err(|_| Failure::Connection)?;
    }
}

fn open(stop: &wait::Flag) -> Result<(Connection, String), Failure> {
    let mut connection =
        Connection::connect_with_timeout(Path::new(dbus::SYSTEM_BUS_PATH), SETUP_BUDGET)
            .map_err(|_| Failure::Connection)?;
    // Subscribe to NameOwnerChanged before GetNameOwner so a racing replacement stays queued.
    for rule in [format!("type='signal',sender='{BUS}',interface='{BUS}',member='NameOwnerChanged',arg0='{SERVICE}'"), "type='signal',interface='org.freedesktop.DBus.ObjectManager'".into(), "type='signal',path_namespace='/org/bluez'".into()] {
        if stop.is_raised() { return Err(Failure::Canceled) }
        connection.call_with_timeout(Message::call(BUS, BUS_PATH, BUS, "AddMatch", vec![Value::Str(rule)]), &mut dbus::NoCalls, SETUP_BUDGET).map_err(|_| Failure::Connection)?;
    }
    if stop.is_raised() {
        return Err(Failure::Canceled);
    }
    let reply = connection
        .call_with_timeout(
            Message::call(
                BUS,
                BUS_PATH,
                BUS,
                "GetNameOwner",
                vec![Value::Str(SERVICE.into())],
            ),
            &mut dbus::NoCalls,
            SETUP_BUDGET,
        )
        .map_err(|_| Failure::Unavailable)?;
    let owner = match reply.body.as_slice() {
        [Value::Str(owner)] if owner.starts_with(':') => owner.clone(),
        _ => return Err(Failure::Unavailable),
    };
    Ok((connection, owner))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Call {
    Register,
    BeforePair,
    Pair,
    AfterPair,
    Trust,
    Cancel,
}
/// The complete transition model, driven in tests by messages and explicit
/// cancellation. It owns no socket, thread, clock, translated text or log.
struct Machine {
    conversation: Conversation,
    adapter: String,
    pending: Vec<(u32, Call)>,
    outgoing: Vec<(Option<Call>, Message)>,
    changes: Vec<Change>,
    canceling: Option<Failure>,
    result: Option<Result<(), Failure>>,
    pair_started: bool,
    refused: Option<Refused>,
}
impl Machine {
    fn new(operation: u64, owner: String, adapter: String, device: String) -> Self {
        let conversation = Conversation::new(operation, owner, device);
        let mut machine = Self {
            conversation,
            adapter,
            pending: vec![],
            outgoing: vec![],
            changes: vec![],
            canceling: None,
            result: None,
            pair_started: false,
            refused: None,
        };
        machine.ask(
            Call::Register,
            super::ROOT.into(),
            super::AGENT_MANAGER_INTERFACE,
            "RegisterAgent",
            vec![
                Value::ObjectPath(machine.conversation.path.clone()),
                Value::Str(CAPABILITY.into()),
            ],
        );
        machine
    }
    fn ask(&mut self, kind: Call, path: String, interface: &str, member: &str, body: Vec<Value>) {
        self.outgoing.push((
            Some(kind),
            Message::call(&self.conversation.owner, &path, interface, member, body),
        ));
    }
    fn sent(&mut self, serial: u32, kind: Call) {
        if kind == Call::Pair {
            self.pair_started = true;
        }
        self.pending.push((serial, kind));
    }
    fn discarded(&mut self, serial: u32) {
        if let Some(index) = self.pending.iter().position(|(id, _)| *id == serial) {
            let (_, call) = self.pending.remove(index);
            if call == Call::Pair {
                self.pair_started = false;
                self.outgoing
                    .retain(|(kind, _)| *kind != Some(Call::Cancel));
                if let Some(reason) = self.canceling {
                    self.result = Some(Err(reason));
                }
            }
        }
    }
    fn read(&mut self, kind: Call) {
        self.ask(kind, "/".into(), OBJECTS, "GetManagedObjects", vec![]);
    }
    fn answer(&mut self, request: &Message, answer: Message) {
        if request.expects_reply() {
            self.outgoing.push((None, answer));
        }
    }
    fn cancel(&mut self, reason: Failure) {
        if self.result.is_some() || self.canceling.is_some() {
            return;
        }
        self.canceling = Some(reason);
        if let Some(reply) = self.conversation.cancel() {
            self.outgoing.push((None, reply));
        }
        self.changes.push(Change::Prompt(None));
        // Remove unsent state changes before they can reach the bus.
        self.outgoing
            .retain(|(kind, message)| kind.is_none() && message.kind == MESSAGE_TYPE_ERROR);
        if self.pair_started {
            self.ask(
                Call::Cancel,
                self.conversation.device.clone(),
                DEVICE_INTERFACE,
                "CancelPairing",
                vec![],
            );
        } else {
            self.result = Some(Err(reason));
        }
    }
    fn respond(&mut self, reply: Reply) {
        if self.canceling.is_some() || self.result.is_some() {
            return;
        }
        let rejected = reply.answer == Answer::Reject;
        if let Some(answer) = self.conversation.respond(reply.id, reply.answer) {
            self.outgoing.push((None, answer));
            self.changes.push(Change::Prompt(None));
            if rejected {
                self.cancel(Failure::Rejected);
            }
        }
    }
    fn receive(&mut self, message: Message) {
        if self.result.is_some() {
            return;
        }
        if message.kind == MESSAGE_TYPE_SIGNAL {
            self.signal(&message);
            return;
        }
        if message.kind == MESSAGE_TYPE_METHOD_CALL {
            let member = message.member.as_deref().unwrap_or_default();
            if (!self.pair_started
                || self.canceling.is_some()
                || !self.pending.iter().any(|(_, call)| *call == Call::Pair))
                && !matches!(member, "Cancel" | "Release" | "Introspect")
            {
                self.answer(
                    &message,
                    Message::error_to(
                        &message,
                        "org.bluez.Error.Rejected",
                        "No pairing is awaiting this request",
                    ),
                );
                return;
            }
            let result = self.conversation.handle(message.clone());
            if result.changed {
                self.changes
                    .push(Change::Prompt(self.conversation.prompt.clone()));
            }
            if result.released {
                self.cancel(Failure::Registration);
            } else if result.canceled {
                self.cancel(Failure::Ended);
            }
            if let Some(reply) = result.reply {
                self.answer(&message, reply);
            }
            return;
        }
        let Some(index) = self
            .pending
            .iter()
            .position(|(serial, _)| Some(*serial) == message.reply_serial)
        else {
            return;
        };
        if message.sender.as_deref() != Some(self.conversation.owner.as_str())
            && !(message.kind == MESSAGE_TYPE_ERROR && message.sender.as_deref() == Some(BUS))
        {
            return;
        }
        let (_, call) = self.pending.remove(index);
        if call == Call::Pair {
            self.pair_started = false;
        }
        if let Some(reason) = self.canceling {
            if matches!(call, Call::Cancel | Call::Pair) {
                self.result = Some(Err(reason));
            }
            return;
        }
        if message.kind == MESSAGE_TYPE_ERROR {
            let name = message.error_name.clone().unwrap_or_default();
            let text = match message.body.first() {
                Some(Value::Str(text)) => text.clone(),
                _ => String::new(),
            };
            let failure = match (call, name.as_str()) {
                (Call::Register, _) => Failure::Registration,
                (Call::Trust, _) => Failure::Trust,
                (_, "org.bluez.Error.AuthenticationCanceled") => Failure::RemoteCanceled,
                (_, "org.bluez.Error.AuthenticationRejected") => Failure::Rejected,
                (_, "org.bluez.Error.AuthenticationFailed") => Failure::Authentication,
                (_, "org.bluez.Error.AuthenticationTimeout") => Failure::Timeout,
                (_, name) => Trouble::of(name, &text).map_or(Failure::Pairing, Failure::Link),
            };
            self.refused = Some(Refused { name, text });
            self.result = Some(Err(failure));
            return;
        }
        if message.kind != MESSAGE_TYPE_METHOD_RETURN {
            self.result = Some(Err(Failure::Connection));
            return;
        }
        match call {
            Call::Register => self.read(Call::BeforePair),
            Call::BeforePair | Call::AfterPair => {
                let snapshot = super::snapshot(&message.body);
                let valid = snapshot
                    .adapters
                    .iter()
                    .any(|a| a.path == self.adapter && a.powered)
                    && snapshot.device(&self.conversation.device).is_some_and(|d| {
                        d.adapter == self.adapter && (call != Call::AfterPair || d.paired)
                    });
                if !valid {
                    self.cancel(Failure::DeviceGone);
                    return;
                }
                if call == Call::BeforePair {
                    self.ask(
                        Call::Pair,
                        self.conversation.device.clone(),
                        DEVICE_INTERFACE,
                        "Pair",
                        vec![],
                    );
                } else {
                    self.ask(
                        Call::Trust,
                        self.conversation.device.clone(),
                        PROPERTIES,
                        "Set",
                        vec![
                            Value::Str(DEVICE_INTERFACE.into()),
                            Value::Str("Trusted".into()),
                            Value::Variant(Box::new(Value::Bool(true))),
                        ],
                    );
                }
            }
            Call::Pair => {
                self.conversation.cancel();
                self.changes.push(Change::Prompt(None));
                self.read(Call::AfterPair);
            }
            Call::Trust => self.result = Some(Ok(())),
            Call::Cancel => {}
        }
    }
    fn signal(&mut self, message: &Message) {
        if message.sender.as_deref() == Some(BUS)
            && message.path.as_deref() == Some(BUS_PATH)
            && message.addressed() == (BUS, "NameOwnerChanged")
        {
            if matches!(message.body.as_slice(), [Value::Str(name), Value::Str(_), Value::Str(owner)] if name == SERVICE && owner != &self.conversation.owner)
            {
                self.outgoing.clear();
                self.pending.clear();
                self.pair_started = false;
                self.conversation.cancel();
                self.changes.push(Change::Prompt(None));
                self.result = Some(Err(Failure::Unavailable));
            }
            return;
        }
        if message.sender.as_deref() != Some(self.conversation.owner.as_str()) {
            return;
        }
        if message.addressed() == (OBJECTS, "InterfacesRemoved") {
            if let [Value::ObjectPath(path), interfaces] = message.body.as_slice() {
                let removed = interfaces.as_items().is_some_and(|items| items.iter().any(|i| matches!(i, Value::Str(name) if (path == &self.adapter && name == ADAPTER_INTERFACE) || (path == &self.conversation.device && name == DEVICE_INTERFACE))));
                if removed {
                    self.cancel(Failure::DeviceGone);
                }
            }
        }
        if message.addressed() == (PROPERTIES, "PropertiesChanged") {
            if let [Value::Str(interface), properties, invalidated] = message.body.as_slice() {
                let adapter = message.path.as_deref() == Some(self.adapter.as_str())
                    && interface == ADAPTER_INTERFACE;
                let device = message.path.as_deref() == Some(self.conversation.device.as_str())
                    && interface == DEVICE_INTERFACE;
                let invalid = invalidated.as_items().is_some_and(|items| items.iter().any(|i| matches!(i, Value::Str(name) if (adapter && name == "Powered") || (device && (name == "Adapter" || name == "Connected")))));
                let moved_adapter = device
                    && properties
                        .entry("Adapter")
                        .and_then(Value::as_str)
                        .is_some_and(|adapter| adapter != self.adapter);
                if invalid
                    || moved_adapter
                    || (adapter
                        && properties.entry("Powered").and_then(Value::as_bool) == Some(false))
                    || (device
                        && properties.entry("Connected").and_then(Value::as_bool) == Some(false))
                {
                    self.cancel(Failure::DeviceGone);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "pair_worker_tests.rs"]
mod tests;
