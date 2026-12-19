//! One bounded, readiness-driven connection for ordinary controls. The status
//! reader and existing Connect carriers keep their own connections. Discovery
//! sessions belong to this connection, never to an aggregate Discovering fact.
use super::{
    link::{Update, CALL_BUDGET},
    Ask, SERVICE,
};
use crate::model::Snapshot;
use crate::service_locale::DeferredText;
use seeddesk_app_services::{
    dbus::{self, asynchronous::Channel, Connection, Message, Value},
    owned_work::RunWorkers,
    wait::{self, Interest},
};
use seeddesk_app_storage::wake_channel::Sender;
use std::{
    collections::{BTreeMap, BTreeSet},
    os::fd::AsFd,
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

const WAITING: usize = 32;
const ACTIVE: usize = 4;
type Key = (u8, String);

#[derive(Clone, Debug)]
pub struct Ticket {
    pub id: u64,
    pub ask: Ask,
    pub owner: String,
    pub binding: Option<crate::model::ServiceBinding>,
}

pub enum Order {
    Ask(Ticket),
    Observe(Box<Snapshot>),
    Watch(bool),
}

#[derive(Default)]
struct Inbox {
    waiting: BTreeMap<Key, Ticket>,
    snapshot: Option<Box<Snapshot>>,
    watch: Option<bool>,
    stopped: bool,
}
struct Shared {
    inbox: Mutex<Inbox>,
    wake: wait::Wake,
}
impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inbox> {
        self.inbox.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Handle {
    shared: Arc<Shared>,
    updates: Sender<Update>,
}
impl Handle {
    pub fn start(workers: &RunWorkers, updates: Sender<Update>) -> Result<Self, DeferredText> {
        let shared = Arc::new(Shared {
            inbox: Mutex::default(),
            wake: wait::Wake::new().map_err(|_| super::link::no_thread())?,
        });
        let retained = shared.clone();
        let answers = updates.clone();
        workers
            .spawn("bluetooth-controls", move || run(retained, answers))
            .map_err(|error| {
                eprintln!("settings: cannot start the Bluetooth controls thread: {error}");
                super::link::no_thread()
            })?;
        Ok(Self { shared, updates })
    }

    pub fn send(&self, order: Order) -> Result<(), DeferredText> {
        let mut inbox = self.shared.lock();
        if inbox.stopped {
            return Err(unavailable());
        }
        match order {
            Order::Ask(ticket) => {
                let key = key(&ticket.ask);
                if !inbox.waiting.contains_key(&key) && inbox.waiting.len() >= WAITING {
                    return Err(busy());
                }
                if let Some(old) = inbox.waiting.insert(key, ticket) {
                    let _ = self.updates.send(Update::Superseded(old.id));
                }
            }
            Order::Observe(snapshot) => inbox.snapshot = Some(snapshot),
            Order::Watch(shown) => inbox.watch = Some(shown),
        }
        drop(inbox);
        self.shared.wake.wake().map_err(|_| unavailable())
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        self.shared.lock().stopped = true;
        let _ = self.shared.wake.wake();
    }
}

fn key(ask: &Ask) -> Key {
    match ask {
        Ask::Power { adapter, .. } => (0, adapter.clone()),
        Ask::Search { adapter, .. } => (1, adapter.clone()),
        Ask::Trust { device, .. } => (2, device.clone()),
        _ => (3, ask.device().unwrap_or_default().to_owned()),
    }
}
fn domain(ask: &Ask) -> Key {
    match ask {
        Ask::Power { adapter, .. } | Ask::Search { adapter, .. } => (0, adapter.clone()),
        _ => (1, ask.device().unwrap_or_default().to_owned()),
    }
}
fn unavailable() -> DeferredText {
    super::link::refusal_for(&Ask::Refresh, &dbus::Error::Transport(String::new()))
}
fn busy() -> DeferredText {
    crate::service_locale::deferred("Bluetooth is busy. Try again shortly.", &[])
}

struct Flight {
    ticket: Ticket,
    deadline: Instant,
}
struct Machine {
    owner: String,
    bus_id: Option<String>,
    snapshot: Snapshot,
    owned: BTreeSet<String>,
    lease_deadlines: BTreeMap<String, Instant>,
    waiting: BTreeMap<Key, Ticket>,
    active: BTreeMap<u32, Flight>,
    shown: bool,
    updates: Vec<Update>,
}
impl Machine {
    fn new(owner: String, snapshot: Snapshot, shown: bool) -> Self {
        Self {
            owner,
            bus_id: None,
            snapshot,
            owned: BTreeSet::new(),
            lease_deadlines: BTreeMap::new(),
            waiting: BTreeMap::new(),
            active: BTreeMap::new(),
            shown,
            updates: Vec::new(),
        }
    }
    fn ownership(&mut self) {
        self.updates.push(Update::Discovery {
            owner: self.owner.clone(),
            bus_id: self.bus_id.clone(),
            adapters: self.owned.iter().cloned().collect(),
        });
    }
    fn answer(&mut self, ticket: Ticket, refusal: Option<DeferredText>) {
        if ticket.id != 0 {
            self.updates.push(Update::OrdinarySettled {
                id: ticket.id,
                ask: ticket.ask,
                refusal,
            });
        }
    }
    fn enqueue(&mut self, ticket: Ticket) {
        let key = key(&ticket.ask);
        if ticket.id != 0 && !self.waiting.contains_key(&key) && self.waiting.len() >= WAITING {
            self.answer(ticket, Some(busy()));
        } else if let Some(old) = self.waiting.insert(key, ticket) {
            if old.id != 0 {
                self.updates.push(Update::Superseded(old.id));
            }
        }
    }
    fn observe(&mut self, snapshot: Snapshot) -> Result<(), DeferredText> {
        if snapshot.owner != self.owner {
            return Err(unavailable());
        }
        if snapshot
            .binding
            .as_ref()
            .is_some_and(|binding| self.bus_id.as_ref() != Some(&binding.bus_id))
        {
            return Err(unavailable());
        }
        self.snapshot = snapshot;
        // Receipts and signals on this connection own its leases. A status
        // read on another connection can predate a newly accepted Start.
        Ok(())
    }
    fn watch(&mut self, shown: bool) {
        self.shown = shown;
        if shown {
            return;
        }
        let cancelled = self
            .waiting
            .keys()
            .filter(|(kind, _)| *kind == 1)
            .cloned()
            .collect::<Vec<_>>();
        for key in cancelled {
            if let Some(ticket) = self.waiting.remove(&key) {
                if ticket.id != 0 {
                    self.updates.push(Update::Superseded(ticket.id));
                }
            }
        }
        self.stop_owned();
    }
    fn stop_owned(&mut self) {
        for adapter in self.owned.clone() {
            let active = self
                .active
                .values()
                .any(|f| key(&f.ticket.ask) == (1, adapter.clone()));
            if !active {
                self.lease_deadlines.remove(&adapter);
                self.enqueue(Ticket {
                    id: 0,
                    owner: self.owner.clone(),
                    binding: None,
                    ask: Ask::Search {
                        adapter,
                        label: String::new(),
                        on: false,
                    },
                });
            }
        }
    }
    fn valid(&self, ticket: &Ticket) -> bool {
        if ticket.owner != self.owner {
            return false;
        }
        if ticket.binding.as_ref().is_some_and(|binding| {
            binding.owner != self.owner || self.bus_id.as_ref() != Some(&binding.bus_id)
        }) {
            return false;
        }
        match &ticket.ask {
            Ask::Power { adapter, .. } | Ask::Search { adapter, .. } => {
                self.snapshot.adapters.iter().any(|a| &a.path == adapter)
            }
            Ask::Trust {
                device, address, ..
            } => self.snapshot.device(device).is_some_and(|d| {
                &d.address == address
                    && d.paired
                    && self.snapshot.adapters.iter().any(|a| a.path == d.adapter)
            }),
            Ask::Forget {
                device,
                address,
                adapter,
                ..
            } => self.snapshot.device(device).is_some_and(|d| {
                &d.address == address
                    && &d.adapter == adapter
                    && d.paired
                    && self.snapshot.adapters.iter().any(|a| a.path == d.adapter)
            }),
            _ => false,
        }
    }
    fn next(&mut self) -> Option<Ticket> {
        if self.active.len() >= ACTIVE {
            return None;
        }
        loop {
            let key = self
                .waiting
                .iter()
                .filter(|(_, ticket)| {
                    !self
                        .active
                        .values()
                        .any(|f| domain(&f.ticket.ask) == domain(&ticket.ask))
                })
                .min_by_key(|(_, ticket)| ticket.id)
                .map(|(domain, _)| domain.clone())?;
            let ticket = self.waiting.remove(&key)?;
            if !self.valid(&ticket) {
                self.answer(ticket, Some(unavailable()));
                continue;
            }
            if let Ask::Search { adapter, on, .. } = &ticket.ask {
                if *on && !self.owned.contains(adapter) && self.owned.len() >= WAITING {
                    self.answer(ticket, Some(busy()));
                    continue;
                }
                if (*on && !self.shown) || self.owned.contains(adapter) == *on {
                    self.ownership();
                    self.answer(ticket, None);
                    continue;
                }
            }
            return Some(ticket);
        }
    }
    fn sent(&mut self, serial: u32, ticket: Ticket, now: Instant) {
        self.active.insert(
            serial,
            Flight {
                ticket,
                deadline: now + CALL_BUDGET,
            },
        );
    }
    fn receive(&mut self, message: Message, now: Instant) -> Result<(), DeferredText> {
        if message.kind == dbus::MESSAGE_TYPE_SIGNAL {
            if message.sender.as_deref() == Some("org.freedesktop.DBus")
                && message.member.as_deref() == Some("NameOwnerChanged")
                && message.body.first().and_then(Value::as_str) == Some(SERVICE)
            {
                return Err(unavailable());
            }
            if message.sender.as_deref() == Some(self.owner.as_str()) {
                let withdrawn = if message.addressed()
                    == ("org.freedesktop.DBus.Properties", "PropertiesChanged")
                    && message.body.first().and_then(Value::as_str)
                        == Some(super::ADAPTER_INTERFACE)
                    && message.body.get(1).is_some_and(|properties| {
                        ["Powered", "Discovering"].iter().any(|name| {
                            properties.entry(name).and_then(Value::as_bool) == Some(false)
                        })
                    }) {
                    message.path.as_deref()
                } else if message.addressed()
                    == ("org.freedesktop.DBus.ObjectManager", "InterfacesRemoved")
                    && message
                        .body
                        .get(1)
                        .and_then(Value::as_items)
                        .is_some_and(|interfaces| {
                            interfaces.iter().any(|interface| {
                                interface.as_str() == Some(super::ADAPTER_INTERFACE)
                            })
                        })
                {
                    message.body.first().and_then(Value::as_str)
                } else {
                    None
                };
                if let Some(path) = withdrawn {
                    // Close connection if an adapter disappears mid-StartDiscovery so a replacement
                    // at that path cannot inherit the lease.
                    if self.active.values().any(|flight| matches!(&flight.ticket.ask, Ask::Search { adapter, on: true, .. } if adapter == path)) {
                        return Err(unavailable());
                    }
                    if self.owned.remove(path) {
                        self.lease_deadlines.remove(path);
                        self.ownership();
                    }
                }
            }
            return Ok(());
        }
        if message.sender.as_deref() == Some("org.freedesktop.DBus")
            && message.kind == dbus::MESSAGE_TYPE_ERROR
            && message
                .reply_serial
                .is_some_and(|serial| self.active.contains_key(&serial))
        {
            return Err(unavailable());
        }
        if message.sender.as_deref() != Some(self.owner.as_str()) {
            return Ok(());
        }
        let Some(serial) = message.reply_serial else {
            return Ok(());
        };
        let Some(flight) = self.active.remove(&serial) else {
            return Ok(());
        };
        let refusal = match message.kind {
            dbus::MESSAGE_TYPE_METHOD_RETURN => None,
            dbus::MESSAGE_TYPE_ERROR => {
                let name = message.error_name.as_deref().unwrap_or_default();
                let text = message
                    .body
                    .first()
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                eprintln!(
                    "{}",
                    super::link::refusal_log(
                        &flight.ticket.ask,
                        &dbus::Error::Remote {
                            name: name.into(),
                            text: text.into()
                        }
                    )
                );
                Some(flight.ticket.ask.refusal(name, text))
            }
            _ => {
                self.active.insert(serial, flight);
                return Ok(());
            }
        };
        if let Ask::Search { adapter, on, .. } = &flight.ticket.ask {
            if refusal.is_none() {
                if *on {
                    self.owned.insert(adapter.clone());
                    self.lease_deadlines
                        .insert(adapter.clone(), now + crate::SEARCH_LIMIT);
                } else {
                    self.owned.remove(adapter);
                    self.lease_deadlines.remove(adapter);
                }
                self.ownership();
            } else if !self.shown || flight.ticket.id == 0 {
                self.answer(flight.ticket, refusal);
                return Err(unavailable());
            }
        }
        self.answer(flight.ticket, refusal);
        if !self.shown {
            self.stop_owned();
        }
        Ok(())
    }
    fn expire(&mut self, now: Instant) -> Result<(), DeferredText> {
        if self.active.values().any(|f| now >= f.deadline) {
            Err(super::link::refusal_for(
                &Ask::Refresh,
                &dbus::Error::Transport("the message bus stopped answering".into()),
            ))
        } else {
            let due = self
                .lease_deadlines
                .iter()
                .filter(|(_, deadline)| now >= **deadline)
                .map(|(path, _)| path.clone())
                .collect::<Vec<_>>();
            for adapter in due {
                self.lease_deadlines.remove(&adapter);
                self.enqueue(Ticket {
                    id: 0,
                    owner: self.owner.clone(),
                    binding: None,
                    ask: Ask::Search {
                        adapter,
                        label: String::new(),
                        on: false,
                    },
                });
            }
            Ok(())
        }
    }
    fn finish(&mut self, reason: DeferredText) {
        let mut tickets = std::mem::take(&mut self.waiting)
            .into_values()
            .collect::<Vec<_>>();
        tickets.extend(
            std::mem::take(&mut self.active)
                .into_values()
                .map(|f| f.ticket),
        );
        self.owned.clear();
        self.lease_deadlines.clear();
        self.ownership();
        for ticket in tickets {
            self.answer(ticket, Some(reason.clone()));
        }
    }
}

fn open(shared: &Shared) -> Result<(Channel, String, Option<String>), DeferredText> {
    let deadline = Instant::now() + CALL_BUDGET;
    let mut connection =
        Connection::connect_with_timeout(std::path::Path::new(dbus::SYSTEM_BUS_PATH), CALL_BUDGET)
            .map_err(|_| unavailable())?;
    // Subscribe before resolving: replacement racing the reply remains queued.
    for rule in [format!("type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{SERVICE}'"), "type='signal',interface='org.freedesktop.DBus.ObjectManager'".into(), "type='signal',path_namespace='/org/bluez'".into()] {
        setup_call(&mut connection, Message::call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "AddMatch", vec![Value::Str(rule)]), deadline, shared)?;
    }
    let bus_id = setup_call(
        &mut connection,
        Message::call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetId",
            vec![],
        ),
        deadline,
        shared,
    )
    .ok()
    .filter(|reply| reply.sender.as_deref() == Some("org.freedesktop.DBus"))
    .and_then(|reply| {
        reply
            .body
            .first()
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    let owner = setup_call(
        &mut connection,
        super::link::name_owner(SERVICE),
        deadline,
        shared,
    )?
    .body
    .first()
    .and_then(Value::as_str)
    .filter(|name| name.starts_with(':'))
    .ok_or_else(unavailable)?
    .to_owned();
    Ok((
        Channel::new(connection).map_err(|_| unavailable())?,
        owner,
        bus_id,
    ))
}

fn setup_call(
    connection: &mut Connection,
    message: Message,
    deadline: Instant,
    shared: &Shared,
) -> Result<Message, DeferredText> {
    if shared.lock().stopped {
        return Err(unavailable());
    }
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(unavailable)?;
    connection
        .call_with_timeout(message, &mut dbus::NoCalls, remaining)
        .map_err(|_| unavailable())
}

fn run(shared: Arc<Shared>, updates: Sender<Update>) {
    let mut connection: Option<(Channel, Machine)> = None;
    let mut snapshot = Snapshot::default();
    let mut shown = true;
    loop {
        let _ = shared.wake.clear();
        let (waiting, observed, watch) = {
            let mut inbox = shared.lock();
            if inbox.stopped {
                break;
            }
            (
                std::mem::take(&mut inbox.waiting),
                inbox.snapshot.take(),
                inbox.watch.take(),
            )
        };
        let changed = observed.is_some();
        if let Some(observed) = observed {
            snapshot = *observed;
        }
        if let Some(watch) = watch {
            shown = watch;
        }
        if connection.is_none() && !waiting.is_empty() {
            match open(&shared) {
                Ok((bus, owner, bus_id)) => {
                    let mut machine = Machine::new(owner, snapshot.clone(), shown);
                    machine.bus_id = bus_id;
                    connection = Some((bus, machine));
                }
                Err(reason) => {
                    fail_inbox(&shared, &updates, &reason);
                    for ticket in waiting.into_values() {
                        let _ = updates.send(Update::OrdinarySettled {
                            id: ticket.id,
                            ask: ticket.ask,
                            refusal: Some(reason.clone()),
                        });
                    }
                    continue;
                }
            }
        }
        let mut failure = None;
        if let Some((bus, machine)) = &mut connection {
            if changed {
                failure = machine.observe(snapshot.clone()).err();
            }
            machine.watch(shown);
            for ticket in waiting.into_values() {
                machine.enqueue(ticket);
            }
            if failure.is_none() {
                failure = turn(bus, machine, Instant::now()).err();
            }
            if failure.is_none() {
                for update in std::mem::take(&mut machine.updates) {
                    let _ = updates.send(update);
                }
            }
        }
        if let Some(reason) = failure {
            if let Some((bus, mut machine)) = connection.take() {
                // Drop bus before notifying UI so BlueZ releases discovery leases first.
                drop(bus);
                machine.finish(reason.clone());
                // Fail queued inbox before sending terminal updates so UI reactions to receipts
                // belong to the next turn.
                fail_inbox(&shared, &updates, &reason);
                for update in machine.updates {
                    let _ = updates.send(update);
                }
            }
            continue;
        }
        let mut watched = vec![(shared.wake.as_fd(), Interest::Readable)];
        let mut deadline = None;
        if let Some((bus, machine)) = &connection {
            if bus.has_buffered_message() {
                continue;
            }
            watched.push((bus.as_fd(), Interest::Readable));
            if bus.wants_write() {
                watched.push((bus.as_fd(), Interest::Writable));
            }
            deadline = machine
                .active
                .values()
                .map(|f| f.deadline)
                .chain(machine.lease_deadlines.values().copied())
                .min();
        }
        if wait::first_ready(&watched, &|| {
            deadline.map_or(Some(std::time::Duration::MAX), |d| {
                d.checked_duration_since(Instant::now())
            })
        })
        .is_err()
        {
            break;
        }
    }
    // Dropping the single connection releases every discovery lease, including
    // a Start whose answer did not arrive. No join or bus call runs on the UI.
    let waiting = {
        let mut inbox = shared.lock();
        inbox.stopped = true;
        std::mem::take(&mut inbox.waiting)
    };
    if let Some((bus, mut machine)) = connection.take() {
        drop(bus);
        machine.finish(unavailable());
        for update in std::mem::take(&mut machine.updates) {
            let _ = updates.send(update);
        }
    }
    for ticket in waiting.into_values() {
        let _ = updates.send(Update::OrdinarySettled {
            id: ticket.id,
            ask: ticket.ask,
            refusal: Some(unavailable()),
        });
    }
}

fn fail_inbox(shared: &Shared, updates: &Sender<Update>, reason: &DeferredText) {
    let waiting = std::mem::take(&mut shared.lock().waiting);
    for ticket in waiting.into_values() {
        let _ = updates.send(Update::OrdinarySettled {
            id: ticket.id,
            ask: ticket.ask,
            refusal: Some(reason.clone()),
        });
    }
}

fn turn(bus: &mut Channel, machine: &mut Machine, now: Instant) -> Result<(), DeferredText> {
    dispatch(bus, machine, now)
}

trait Wire {
    fn receive(&mut self) -> dbus::Result<Vec<Message>>;
    fn send(&mut self, message: Message) -> dbus::Result<u32>;
    fn flush(&mut self) -> dbus::Result<()>;
}
impl Wire for Channel {
    fn receive(&mut self) -> dbus::Result<Vec<Message>> {
        Channel::receive(self)
    }
    fn send(&mut self, message: Message) -> dbus::Result<u32> {
        Channel::send(self, message)
    }
    fn flush(&mut self) -> dbus::Result<()> {
        Channel::flush(self)
    }
}

fn dispatch(bus: &mut impl Wire, machine: &mut Machine, now: Instant) -> Result<(), DeferredText> {
    machine.expire(now)?;
    for message in bus.receive().map_err(|_| unavailable())? {
        if message.kind == dbus::MESSAGE_TYPE_METHOD_CALL {
            if message.expects_reply() {
                bus.send(Message::error_to(
                    &message,
                    "org.freedesktop.DBus.Error.UnknownMethod",
                    "This method is not supported.",
                ))
                .map_err(|_| unavailable())?;
            }
            continue;
        }
        machine.receive(message, now)?;
    }
    while let Some(ticket) = machine.next() {
        let mut messages = ticket.ask.messages();
        let Some(mut message) = messages.pop() else {
            machine.answer(ticket, Some(unavailable()));
            continue;
        };
        message.destination = Some(machine.owner.clone());
        let serial = match bus.send(message) {
            Ok(serial) => serial,
            Err(_) => {
                let reason = unavailable();
                // next() transferred this admission out of waiting; retain
                // its receipt until run closes the failed connection.
                machine.answer(ticket, Some(reason.clone()));
                return Err(reason);
            }
        };
        machine.sent(serial, ticket, now);
    }
    bus.flush().map_err(|_| unavailable())
}

#[cfg(test)]
#[path = "ordinary_tests.rs"]
mod tests;
