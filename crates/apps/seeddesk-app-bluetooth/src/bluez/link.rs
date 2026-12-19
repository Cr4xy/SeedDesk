//! Status/ordinary BlueZ worker: pairing (pair_worker) and slow connect/disconnect ops (carry) use
//! separate connections so they never block reads. Polls GetManagedObjects while visible for atomic
//! snapshots, with CALL_BUDGET overriding the bus library's 10-minute read timeout.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use seeddesk_app_services::dbus::{Connection, Error, Message, Value};
use seeddesk_app_services::obex_protocol::ProviderId;
use seeddesk_app_services::owned_work::RunWorkers;
use seeddesk_app_storage::wake_channel::Sender;

use super::{managed_objects, Ask, SERVICE};
use crate::model::{ServiceBinding, Snapshot};

const BUSY_POLL: Duration = Duration::from_millis(900);
/// How often it is read while nothing is. A device that walks into the room
/// while nobody is searching is still worth noticing, but not every second.
const IDLE_POLL: Duration = Duration::from_millis(2500);
const RETRY: Duration = Duration::from_secs(3);
/// The longest any one call of the status connection may take, reaching the
/// bus included. BlueZ answers every one of them at once when it is well.
pub const CALL_BUDGET: Duration = Duration::from_secs(10);
/// The longest a Connect may take. A device out of reach fails after about
/// half a minute; one that is there but slow still connects well within this.
pub const CONNECT_BUDGET: Duration = Duration::from_secs(60);
pub const DISCONNECT_BUDGET: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    /// A receipt for exactly one ordinary request, not an equal later ask.
    OrdinarySettled {
        id: u64,
        ask: Ask,
        refusal: Option<crate::service_locale::DeferredText>,
    },
    Superseded(u64),
    /// Discovery sessions held by this window's actual ordinary connection.
    Discovery {
        owner: String,
        bus_id: Option<String>,
        adapters: Vec<String>,
    },
    Seen(Box<Snapshot>),
    Lost(crate::service_locale::DeferredText),
    Settled {
        ask: Ask,
        refusal: Option<crate::service_locale::DeferredText>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Order {
    /// Carry this out, then read the radio.
    Ask(Ask),
    /// Whether the page is shown. Nothing is read on a timer while it is not;
    /// showing it again reads at once.
    Watch(bool),
}

/// Spawns the BlueZ worker thread and returns its order sender; dropping the sender exits the
/// thread and drops the D-Bus connection so BlueZ tears down active discovery.
pub fn start(updates: &Sender<Update>) -> mpsc::Sender<Order> {
    let (orders, queue) = mpsc::channel::<Order>();
    let carried = updates.clone();
    let started = std::thread::Builder::new()
        .name("bluetooth-radio".to_owned())
        .spawn(move || {
            let mut queue = queue;
            pump(&mut queue, &carried, Link::open, Instant::now);
        });
    if let Err(error) = started {
        // A window with no thread behind it can still open and say why. It is
        // a far better way to find out than an empty list nobody can explain.
        eprintln!("settings: cannot start the Bluetooth thread: {error}");
        let _ = updates.send(Update::Lost(no_thread()));
    }
    orders
}

pub(super) fn no_thread() -> crate::service_locale::DeferredText {
    crate::service_locale::deferred(
        "This machine could not start the part of this app that talks to Bluetooth.",
        &[],
    )
}

/// Runs an Ask::runs_alone operation on a dedicated thread and temporary BlueZ connection; returns
/// Err only if spawning failed before contacting BlueZ.
pub fn spawn_carrier(
    workers: &RunWorkers,
    ask: Ask,
    updates: Sender<Update>,
) -> Result<(), crate::service_locale::DeferredText> {
    workers
        .spawn("bluetooth-connect", move || {
            let refusal = carry(&ask);
            let _ = updates.send(Update::Settled { ask, refusal });
        })
        .map(|_| ())
        .map_err(|error| {
            eprintln!("settings: cannot start a Bluetooth connection thread: {error}");
            no_thread()
        })
}

fn carry(ask: &Ask) -> Option<crate::service_locale::DeferredText> {
    let budget = if matches!(ask, Ask::Connect { .. }) {
        CONNECT_BUDGET
    } else {
        DISCONNECT_BUDGET
    };
    match Bounded::system(budget).and_then(Link::open_bus) {
        Ok(mut link) => carry_on(&mut link, ask),
        Err(reason) => Some(reason),
    }
}

/// One ask over one radio, answered as the window reads an answer: a
/// connection that went is as much a refusal as a refused call.
fn carry_on<R: Radio>(radio: &mut R, ask: &Ask) -> Option<crate::service_locale::DeferredText> {
    radio.perform(ask).unwrap_or_else(Some)
}

/// Bus abstraction allowing tests to drive the pump state machine without a physical Bluetooth
/// adapter.
trait Radio {
    fn read(&mut self) -> Result<Snapshot, crate::service_locale::DeferredText>;

    /// Carry one ask out. `Ok(None)` worked, `Ok(Some(reason))` was refused
    /// while the connection stayed good, and `Err` is a connection that has
    /// gone.
    fn perform(
        &mut self,
        ask: &Ask,
    ) -> Result<Option<crate::service_locale::DeferredText>, crate::service_locale::DeferredText>;
}

trait Post {
    /// Answers false once whatever was listening has gone.
    fn post(&self, update: Update) -> bool;
}

impl Post for Sender<Update> {
    fn post(&self, update: Update) -> bool {
        self.send(update).is_ok()
    }
}

enum Next {
    Order(Order),
    Idle,
    Closed,
}

trait Orders {
    fn next(&mut self, wait: Option<Duration>) -> Next;
}

impl Orders for mpsc::Receiver<Order> {
    fn next(&mut self, wait: Option<Duration>) -> Next {
        match wait {
            Some(wait) => match self.recv_timeout(wait) {
                Ok(order) => Next::Order(order),
                Err(RecvTimeoutError::Timeout) => Next::Idle,
                Err(RecvTimeoutError::Disconnected) => Next::Closed,
            },
            None => self.recv().map_or(Next::Closed, Next::Order),
        }
    }
}

fn pump<R: Radio>(
    queue: &mut impl Orders,
    updates: &impl Post,
    mut open: impl FnMut() -> Result<R, crate::service_locale::DeferredText>,
    now: impl Fn() -> Instant,
) {
    let mut link: Option<R> = None;
    let mut waiting_until: Option<Instant> = None;
    let mut shown: Option<Snapshot> = None;
    let mut complaint: Option<crate::service_locale::DeferredText> = None;
    let mut busy = true;
    let mut watching = true;

    loop {
        let wait = watching.then_some(if busy { BUSY_POLL } else { IDLE_POLL });
        let (ask, forced) = match queue.next(wait) {
            Next::Order(Order::Ask(ask)) => (Some(ask), true),
            Next::Order(Order::Watch(on)) => {
                watching = on;
                if !on {
                    continue;
                }
                (None, true)
            }
            Next::Idle => (None, false),
            // The window has closed. Letting the connection go is what stops
            // any search BlueZ is running on this app's behalf.
            Next::Closed => return,
        };

        if link.is_none() {
            if !forced && waiting_until.is_some_and(|until| now() < until) {
                continue;
            }
            match open() {
                Ok(opened) => {
                    link = Some(opened);
                    waiting_until = None;
                    complaint = None;
                }
                Err(reason) => {
                    waiting_until = Some(now() + RETRY);
                    // Always post Settled on bus-open failure so the window does not leave the
                    // requesting control disabled indefinitely.
                    if let Some(ask) = ask {
                        if !updates.post(Update::Settled {
                            ask,
                            refusal: Some(reason.clone()),
                        }) {
                            return;
                        }
                    }
                    say(updates, &mut complaint, &mut shown, reason);
                    continue;
                }
            }
        }
        let Some(radio) = link.as_mut() else {
            continue;
        };

        if let Some(ask) = ask {
            match radio.perform(&ask) {
                Ok(refusal) => {
                    if !updates.post(Update::Settled { ask, refusal }) {
                        return;
                    }
                    // The window holds what it asked for up until a read made
                    // after the answer, so that read is always told, even when
                    // it says what the last one said.
                    shown = None;
                }
                Err(reason) => {
                    // The connection itself went. Answer the ask, say so once,
                    // drop it, and let the next turn round make a new one.
                    link = None;
                    waiting_until = Some(now() + RETRY);
                    if !updates.post(Update::Settled {
                        ask,
                        refusal: Some(reason.clone()),
                    }) {
                        return;
                    }
                    say(updates, &mut complaint, &mut shown, reason);
                    continue;
                }
            }
        }

        match radio.read() {
            Ok(snapshot) => {
                complaint = None;
                busy = snapshot.adapters.iter().any(|adapter| adapter.discovering);
                if shown.as_ref() != Some(&snapshot) {
                    shown = Some(snapshot.clone());
                    if !updates.post(Update::Seen(Box::new(snapshot))) {
                        return;
                    }
                }
            }
            Err(reason) => {
                link = None;
                waiting_until = Some(now() + RETRY);
                busy = false;
                say(updates, &mut complaint, &mut shown, reason);
            }
        }
    }
}

/// Deduplicates repeated bus-unreachable complaints across retry intervals.
fn say(
    updates: &impl Post,
    complaint: &mut Option<crate::service_locale::DeferredText>,
    shown: &mut Option<Snapshot>,
    reason: crate::service_locale::DeferredText,
) {
    if complaint.as_ref() == Some(&reason) {
        return;
    }
    *shown = None;
    *complaint = Some(reason.clone());
    updates.post(Update::Lost(reason));
}

trait Bus: Sized {
    fn call(&mut self, message: Message) -> Result<Message, Error>;
    fn reopen(&mut self) -> Result<Self, crate::service_locale::DeferredText>;
}

struct Bounded {
    connection: Connection,
    budget: Duration,
}

impl Bounded {
    fn system(budget: Duration) -> Result<Self, crate::service_locale::DeferredText> {
        Connection::connect_with_timeout(
            std::path::Path::new(seeddesk_app_services::dbus::SYSTEM_BUS_PATH),
            budget.min(CALL_BUDGET),
        )
        .map(|connection| Self { connection, budget })
        .map_err(|error| {
            eprintln!("settings: cannot reach the system bus: {error}");
            crate::service_locale::deferred(
                "This machine's message bus cannot be reached, so nothing about Bluetooth can be read.",
                &[],
            )
            .to_owned()
        })
    }
}

impl Bus for Bounded {
    fn call(&mut self, message: Message) -> Result<Message, Error> {
        self.connection.call_with_timeout(
            message,
            &mut seeddesk_app_services::dbus::NoCalls,
            self.budget,
        )
    }
    fn reopen(&mut self) -> Result<Self, crate::service_locale::DeferredText> {
        Self::system(self.budget)
    }
}

struct Link<B = Bounded> {
    connection: B,
    owner: String,
    bus_id: Option<String>,
    binding: Option<ServiceBinding>,
    provider: Option<ProviderId>,
}

impl Link<Bounded> {
    fn open() -> Result<Self, crate::service_locale::DeferredText> {
        Self::open_bus(Bounded::system(CALL_BUDGET)?)
    }
}

impl<B: Bus> Link<B> {
    fn owner(connection: &mut B) -> Result<String, crate::service_locale::DeferredText> {
        let reply = connection.call(name_owner(SERVICE)).map_err(|error| {
            eprintln!("settings: BlueZ is not on the bus: {error}");
            crate::service_locale::deferred("This machine is not running a Bluetooth service.", &[])
                .to_owned()
        })?;
        reply
            .body
            .first()
            .and_then(Value::as_str)
            .filter(|owner| owner.starts_with(':'))
            .map(str::to_owned)
            .ok_or_else(|| {
                crate::service_locale::deferred(
                    "This machine is not running a Bluetooth service.",
                    &[],
                )
                .to_owned()
            })
    }

    fn open_bus(mut connection: B) -> Result<Self, crate::service_locale::DeferredText> {
        // Read once per actual connection, including a reopen. A missing GUID
        // prevents cross-connection admission, without disabling radio listing.
        let bus_id = connection
            .call(bus_id())
            .ok()
            .filter(|reply| reply.sender.as_deref() == Some("org.freedesktop.DBus"))
            .and_then(|reply| match reply.body.as_slice() {
                [Value::Str(guid)]
                    if guid.len() == 32 && guid.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
                {
                    Some(guid.clone())
                }
                _ => None,
            });
        let owner = Self::owner(&mut connection)?;
        Ok(Self {
            connection,
            owner,
            bus_id,
            binding: None,
            provider: None,
        })
    }

    fn ensure_owner(&mut self) -> Result<(), crate::service_locale::DeferredText> {
        let owner = Self::owner(&mut self.connection)?;
        if owner != self.owner {
            // Actions keep targeting one authenticated unique owner. Reopen
            // before reading or acting for a replacement daemon.
            *self = Self::open_bus(self.connection.reopen()?)?;
        }
        Ok(())
    }

    fn call(&mut self, message: &Message) -> Result<Message, Error> {
        let mut message = message.clone();
        if message.destination.as_deref() == Some(SERVICE) {
            message.destination = Some(self.owner.clone());
        }
        self.connection.call(message)
    }

    fn stamp_binding(&mut self, snapshot: &mut Snapshot, binding: Option<ServiceBinding>) {
        if self.binding != binding {
            self.provider = binding.as_ref().and_then(|binding| {
                Some(ProviderId {
                    bus_epoch: crate::next_owner()?,
                    unique_owner: binding.owner.clone(),
                })
            });
            self.binding = binding.clone();
        }
        snapshot.binding = binding;
        snapshot.provider = self.provider.clone();
    }
}

impl<B: Bus> Radio for Link<B> {
    fn read(&mut self) -> Result<Snapshot, crate::service_locale::DeferredText> {
        self.ensure_owner()?;
        match self.call(&managed_objects()) {
            Ok(reply) => {
                let mut snapshot = super::snapshot(&reply.body);
                snapshot.owner.clone_from(&self.owner);
                // A successful call does not itself attest the sender. Stamp
                // only the exact unique owner whose objects this read returned.
                let binding = self
                    .bus_id
                    .as_ref()
                    .filter(|_| reply.sender.as_deref() == Some(self.owner.as_str()))
                    .and_then(|guid| ServiceBinding::new(guid.clone(), self.owner.clone()));
                self.stamp_binding(&mut snapshot, binding);
                Ok(snapshot)
            }
            Err(error) => {
                eprintln!("settings: cannot read the radio: {error}");
                Err(refusal_for(&Ask::Refresh, &error))
            }
        }
    }

    fn perform(
        &mut self,
        ask: &Ask,
    ) -> Result<Option<crate::service_locale::DeferredText>, crate::service_locale::DeferredText>
    {
        self.ensure_owner()?;
        if ask.is_pairing() {
            return Ok(Some(crate::service_locale::deferred(
                "This pairing request is no longer active. Start pairing again.",
                &[],
            )));
        }
        for message in ask.messages() {
            let Err(error) = self.call(&message) else {
                continue;
            };
            eprintln!("{}", refusal_log(ask, &error));
            if matches!(error, Error::Transport(_)) {
                return Err(refusal_for(ask, &error));
            }
            if let Error::Remote { name, text } = &error {
                if ask.already_so(name, text) {
                    continue;
                }
            }
            return Ok(Some(refusal_for(ask, &error)));
        }
        Ok(None)
    }
}

/// Formats a refused BlueZ call for logging, identifying the device by name, address, and object
/// path since names can collide.
pub(super) fn refusal_log(ask: &Ask, error: &Error) -> String {
    format!("settings: {} was refused: {error}", ask.described())
}

pub(super) fn refusal_for(ask: &Ask, error: &Error) -> crate::service_locale::DeferredText {
    match error {
        Error::Remote { name, text } => ask.refusal(name, text),
        // What a bounded call says when its budget ran out with no answer: the
        // service is there and has stopped answering, which is not the bus
        // going away.
        Error::Transport(text) if text == "the message bus stopped answering" => {
            crate::service_locale::deferred(
                "This machine's Bluetooth service stopped answering.",
                &[],
            )
        }
        Error::Transport(_) => crate::service_locale::deferred(
            "The connection to this machine's message bus ended. Trying again\u{2026}",
            &[],
        )
        .to_owned(),
        Error::Protocol(_) => crate::service_locale::deferred(
            "This machine's Bluetooth service said something this app could not read.",
            &[],
        )
        .to_owned(),
    }
}

pub(super) fn name_owner(name: &str) -> Message {
    Message::call(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetNameOwner",
        vec![Value::Str(name.to_owned())],
    )
}

fn bus_id() -> Message {
    Message::call(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetId",
        vec![],
    )
}

#[cfg(test)]
mod tests {
    #[derive(Clone, Default)]
    struct FakeBus(std::rc::Rc<std::cell::RefCell<BusState>>);
    #[derive(Default)]
    struct BusState {
        owner: String,
        bus_id: Option<String>,
        get_ids: usize,
        read_sender: Option<String>,
        calls: Vec<(String, String)>,
        reopened: usize,
        refuse: Vec<(String, Error)>,
    }
    impl super::Bus for FakeBus {
        fn reopen(&mut self) -> Result<Self, crate::service_locale::DeferredText> {
            self.0.borrow_mut().reopened += 1;
            Ok(self.clone())
        }
        fn call(
            &mut self,
            message: seeddesk_app_services::dbus::Message,
        ) -> Result<seeddesk_app_services::dbus::Message, Error> {
            use seeddesk_app_services::dbus::{Message, Value};
            let mut state = self.0.borrow_mut();
            if message.member.as_deref() == Some("GetId") {
                state.get_ids += 1;
                let mut reply = Message::reply_to(&message);
                reply.sender = Some("org.freedesktop.DBus".into());
                reply.body = state
                    .bus_id
                    .clone()
                    .map(|guid| vec![Value::Str(guid)])
                    .unwrap_or_default();
                return Ok(reply);
            }
            if message.member.as_deref() == Some("GetNameOwner") {
                let mut reply = Message::reply_to(&message);
                reply.body = vec![Value::Str(state.owner.clone())];
                return Ok(reply);
            }
            let destination = message.destination.clone().unwrap();
            let member = message.member.clone().unwrap();
            assert!(destination.starts_with(':'));
            state.calls.push((destination.clone(), member.clone()));
            if let Some((_, error)) = state.refuse.iter().find(|(name, _)| *name == member) {
                return Err(error.clone());
            }
            let mut reply = Message::reply_to(&message);
            reply.sender = Some(state.read_sender.clone().unwrap_or(destination));
            Ok(reply)
        }
    }

    #[test]
    fn snapshots_bind_the_exact_bus_and_owner_without_polling_get_id() {
        let bus = FakeBus::default();
        {
            let mut state = bus.0.borrow_mut();
            state.owner = ":1.1".into();
            state.bus_id = Some("0123456789abcdef0123456789abcdef".into());
        }
        let mut link = super::Link::open_bus(bus.clone()).unwrap();
        let first = link.read().unwrap();
        assert_eq!(
            first.binding.as_ref().unwrap().bus_id,
            "0123456789abcdef0123456789abcdef"
        );
        assert_eq!(first.binding.as_ref().unwrap().owner, ":1.1");
        assert!(first.provider.as_ref().unwrap().bus_epoch > 0);
        let unchanged = link.read().unwrap();
        assert_eq!(unchanged.binding, first.binding);
        assert_eq!(unchanged.provider, first.provider);
        assert!(unchanged.exchange_context().is_some());
        assert_eq!(bus.0.borrow().get_ids, 1);

        // A new actual connection after bus restart may reuse the owner name.
        // Its receipt must retain the new bus identity, never a local guess.
        bus.0.borrow_mut().bus_id = Some("fedcba9876543210fedcba9876543210".into());
        let mut reopened = super::Link::open_bus(bus.clone()).unwrap();
        let next = reopened.read().unwrap();
        assert_eq!(
            next.binding.as_ref().unwrap().owner,
            first.binding.as_ref().unwrap().owner
        );
        assert_ne!(next.binding, first.binding);
        assert_ne!(next.provider, first.provider);
        assert_eq!(bus.0.borrow().get_ids, 2);
    }

    #[test]
    fn unknown_guid_or_unmatched_read_sender_grants_no_cross_connection_binding() {
        for guid in [
            None,
            Some(""),
            Some("not-a-guid"),
            Some("0123456789abcdef0123456789abcdeg"),
        ] {
            let bus = FakeBus::default();
            {
                let mut state = bus.0.borrow_mut();
                state.owner = ":1.1".into();
                state.bus_id = guid.map(str::to_owned);
            }
            let mut link = super::Link::open_bus(bus.clone()).unwrap();
            let unknown = link.read().unwrap();
            assert!(unknown.binding.is_none());
            assert!(unknown.provider.is_none());
            assert!(unknown.exchange_context().is_none());
            assert!(
                link.perform(&connect()).unwrap().is_none(),
                "normal radio control stays usable"
            );
            assert_eq!(bus.0.borrow().get_ids, 1);
        }
        let bus = FakeBus::default();
        {
            let mut state = bus.0.borrow_mut();
            state.owner = ":1.1".into();
            state.bus_id = Some("0123456789abcdef0123456789abcdef".into());
            state.read_sender = Some(":1.99".into());
        }
        let mut link = super::Link::open_bus(bus.clone()).unwrap();
        assert!(link.read().unwrap().binding.is_none());
        bus.0.borrow_mut().read_sender = None;
        let first = link.read().unwrap();
        assert!(first.exchange_context().is_some());
        bus.0.borrow_mut().read_sender = Some(":1.99".into());
        let unknown = link.read().unwrap();
        assert!(unknown.binding.is_none());
        assert!(unknown.provider.is_none());
        bus.0.borrow_mut().read_sender = None;
        let restored = link.read().unwrap();
        assert_eq!(restored.binding, first.binding);
        assert_ne!(restored.provider, first.provider);
        assert_eq!(bus.0.borrow().get_ids, 1);
    }

    #[test]
    fn service_replacement_refreshes_binding_before_new_facts() {
        let bus = FakeBus::default();
        {
            let mut state = bus.0.borrow_mut();
            state.owner = ":1.1".into();
            state.bus_id = Some("0123456789abcdef0123456789abcdef".into());
        }
        let mut link = super::Link::open_bus(bus.clone()).unwrap();
        let first = link.read().unwrap();
        bus.0.borrow_mut().owner = ":1.2".into();
        let next = link.read().unwrap();
        assert_eq!(next.binding.as_ref().unwrap().owner, ":1.2");
        assert_ne!(next.provider, first.provider);
        assert_eq!(first.binding.as_ref().unwrap().owner, ":1.1");
        assert_eq!(
            next.binding.as_ref().unwrap().bus_id,
            first.binding.as_ref().unwrap().bus_id
        );
        assert_eq!(bus.0.borrow().get_ids, 2);
        assert_eq!(bus.0.borrow().reopened, 1);
    }

    #[test]
    fn replaced_daemons_are_resolved_before_status_reads_and_actions_without_an_agent() {
        let bus = FakeBus::default();
        bus.0.borrow_mut().owner = ":1.1".into();
        let mut link = super::Link::open_bus(bus.clone()).unwrap();
        bus.0.borrow_mut().owner = ":1.2".into();
        link.read().unwrap();
        bus.0.borrow_mut().owner = ":1.3".into();
        link.perform(&connect()).unwrap();
        let state = bus.0.borrow();
        assert_eq!(state.reopened, 2);
        assert_eq!(
            state.calls,
            [
                (":1.2".into(), "GetManagedObjects".into()),
                (":1.3".into(), "Connect".into())
            ]
        );
    }
    #[test]
    fn the_status_connection_cannot_start_a_synchronous_pair_or_register_a_default_agent() {
        let bus = FakeBus::default();
        bus.0.borrow_mut().owner = ":1.1".into();
        let mut link = super::Link::open_bus(bus.clone()).unwrap();
        let ask = Ask::Remember {
            device: "/device".into(),
            address: "11:22:33:44:55:66".into(),
            label: "Headset".into(),
        };
        assert!(link.perform(&ask).unwrap().is_some());
        assert!(bus.0.borrow().calls.is_empty());
    }

    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    use seeddesk_app_services::dbus::Error;

    use super::{
        carry_on, name_owner, pump, refusal_for, refusal_log, Ask, Next, Order, Orders, Post,
        Radio, Update, BUSY_POLL, CALL_BUDGET, SERVICE,
    };
    use crate::model::{Adapter, Snapshot};

    #[derive(Default)]
    struct Fake {
        /// What each read answers, in order. The last one is answered for
        /// every read after it.
        reads: Vec<Result<Snapshot, crate::service_locale::DeferredText>>,
        /// What each ask answers, in order. Anything past the end worked.
        deeds: Vec<
            Result<
                Option<crate::service_locale::DeferredText>,
                crate::service_locale::DeferredText,
            >,
        >,
    }

    impl Radio for Fake {
        fn read(&mut self) -> Result<Snapshot, crate::service_locale::DeferredText> {
            if self.reads.len() > 1 {
                self.reads.remove(0)
            } else {
                self.reads
                    .first()
                    .cloned()
                    .unwrap_or_else(|| Ok(Snapshot::default()))
            }
        }

        fn perform(
            &mut self,
            _: &Ask,
        ) -> Result<Option<crate::service_locale::DeferredText>, crate::service_locale::DeferredText>
        {
            if self.deeds.is_empty() {
                Ok(None)
            } else {
                self.deeds.remove(0)
            }
        }
    }

    #[derive(Default)]
    struct Told(RefCell<Vec<Update>>);

    impl Post for Told {
        fn post(&self, update: Update) -> bool {
            self.0.borrow_mut().push(update);
            true
        }
    }

    fn radio(discovering: bool) -> Snapshot {
        Snapshot {
            owner: String::new(),
            binding: None,
            provider: None,
            adapters: vec![Adapter {
                path: "/org/bluez/hci0".to_owned(),
                name: "seed-desktop".to_owned(),
                powered: true,
                discovering,
                ..Adapter::default()
            }],
            devices: Vec::new(),
        }
    }

    fn connect() -> Ask {
        Ask::Connect {
            device: "/org/bluez/hci0/dev_A".to_owned(),
            address: "11:22:33:44:55:66".to_owned(),
            label: "Studio Headset".to_owned(),
        }
    }

    /// The orders the loop is given, in turn, and how long it asked to wait
    /// before each. Running out is the window closing, so nothing here waits.
    #[derive(Default)]
    struct Script {
        orders: VecDeque<Next>,
        waits: Vec<Option<Duration>>,
    }

    impl Orders for Script {
        fn next(&mut self, wait: Option<Duration>) -> Next {
            self.waits.push(wait);
            self.orders.pop_front().unwrap_or(Next::Closed)
        }
    }

    fn drive(
        asks: Vec<Ask>,
        radios: Vec<Result<Fake, crate::service_locale::DeferredText>>,
    ) -> Vec<Update> {
        let mut script = Script {
            orders: asks
                .into_iter()
                .map(|ask| Next::Order(Order::Ask(ask)))
                .collect(),
            waits: Vec::new(),
        };
        follow(&mut script, radios)
    }

    fn follow(
        script: &mut Script,
        mut radios: Vec<Result<Fake, crate::service_locale::DeferredText>>,
    ) -> Vec<Update> {
        let told = Told::default();
        let still = Instant::now();
        pump(
            script,
            &told,
            move || {
                if radios.len() > 1 {
                    radios.remove(0)
                } else if radios.is_empty() {
                    Ok(Fake::default())
                } else {
                    match &radios[0] {
                        Ok(_) => Ok(radios.remove(0).expect("a radio")),
                        Err(reason) => Err(reason.clone()),
                    }
                }
            },
            move || still,
        );
        told.0.into_inner()
    }

    #[test]
    fn the_owner_of_bluez_is_asked_of_the_bus_itself() {
        let message = name_owner(SERVICE);
        assert_eq!(
            message.addressed(),
            ("org.freedesktop.DBus", "GetNameOwner")
        );
        assert_eq!(
            message.body,
            vec![seeddesk_app_services::dbus::Value::Str(SERVICE.to_owned())]
        );
    }

    #[test]
    fn every_failure_becomes_a_sentence() {
        let ask = connect();
        for error in [
            Error::Remote {
                name: "org.bluez.Error.Failed".to_owned(),
                text: "br-connection-canceled".to_owned(),
            },
            Error::Transport("broken pipe".to_owned()),
            Error::Protocol("a D-Bus message had no byte order".to_owned()),
        ] {
            let said = refusal_for(&ask, &error);
            assert!(!said.is_empty());
            assert!(!said.contains("org."), "{said}");
            assert!(!said.contains("br-"), "{said}");
        }
    }

    #[test]
    fn one_ask_is_carried_out_and_answered_and_the_radio_is_read_after_it() {
        let told = drive(
            vec![connect()],
            vec![Ok(Fake {
                reads: vec![Ok(radio(true))],
                deeds: Vec::new(),
            })],
        );
        assert_eq!(
            told[0],
            Update::Settled {
                ask: connect(),
                refusal: None
            }
        );
        assert_eq!(told[1], Update::Seen(Box::new(radio(true))));
        assert_eq!(told.len(), 2);
    }

    #[test]
    fn a_refusal_is_answered_without_losing_the_radio() {
        let told = drive(
            vec![connect()],
            vec![Ok(Fake {
                reads: vec![Ok(radio(false))],
                deeds: vec![Ok(Some("Studio Headset did not answer.".into()))],
            })],
        );
        assert_eq!(
            told[0],
            Update::Settled {
                ask: connect(),
                refusal: Some("Studio Headset did not answer.".into())
            }
        );
        assert!(matches!(told[1], Update::Seen(_)), "still reading");
        assert!(
            !told.iter().any(|update| matches!(update, Update::Lost(_))),
            "a refusal is not a lost radio"
        );
    }

    /// The window switches its buttons off while it waits for an answer, so
    /// every ask has to come back — including one made when the bus cannot be
    /// reached at all.
    #[test]
    fn an_ask_made_with_no_bus_is_still_answered() {
        let told = drive(vec![connect()], vec![Err("No bus here.".into())]);
        assert_eq!(
            told[0],
            Update::Settled {
                ask: connect(),
                refusal: Some("No bus here.".into())
            }
        );
        assert_eq!(told[1], Update::Lost("No bus here.".into()));
    }

    #[test]
    fn a_connection_that_goes_mid_ask_answers_it_and_then_says_so() {
        let told = drive(
            vec![connect()],
            vec![Ok(Fake {
                reads: Vec::new(),
                deeds: vec![Err("The connection ended.".into())],
            })],
        );
        assert_eq!(
            told[0],
            Update::Settled {
                ask: connect(),
                refusal: Some("The connection ended.".into())
            }
        );
        assert_eq!(told[1], Update::Lost("The connection ended.".into()));
    }

    #[test]
    fn the_same_radio_twice_is_said_once() {
        let mut script = Script {
            orders: VecDeque::from([Next::Order(Order::Ask(connect())), Next::Idle, Next::Idle]),
            waits: Vec::new(),
        };
        let told = follow(
            &mut script,
            vec![Ok(Fake {
                reads: vec![Ok(radio(false))],
                deeds: Vec::new(),
            })],
        );
        let seen = told
            .iter()
            .filter(|update| matches!(update, Update::Seen(_)))
            .count();
        assert_eq!(seen, 1);
    }

    /// A control shows what was asked for until a read made after the answer
    /// says what is true, so that read is told even when nothing changed.
    #[test]
    fn every_answer_is_followed_by_a_read_the_window_is_told() {
        let told = drive(
            vec![connect(), connect()],
            vec![Ok(Fake {
                reads: vec![Ok(radio(false)), Ok(radio(false))],
                deeds: Vec::new(),
            })],
        );
        let kinds = told
            .iter()
            .map(|update| match update {
                Update::Seen(_) => "seen",
                Update::Lost(_) => "lost",
                Update::Settled { .. } => "settled",
                _ => panic!("ordinary updates belong to their separate dispatcher"),
            })
            .collect::<Vec<_>>();
        assert_eq!(kinds, ["settled", "seen", "settled", "seen"]);
    }

    /// Settings open on another page reads nothing on a timer; the page shown
    /// again is read at once. Asks are still carried meanwhile.
    #[test]
    fn a_hidden_page_pauses_the_timer_and_showing_it_reads_at_once() {
        let mut script = Script {
            orders: VecDeque::from([
                Next::Idle,
                Next::Order(Order::Watch(false)),
                Next::Order(Order::Ask(connect())),
                Next::Order(Order::Watch(true)),
            ]),
            waits: Vec::new(),
        };
        let told = follow(
            &mut script,
            vec![Ok(Fake {
                reads: vec![Ok(radio(false)), Ok(radio(false)), Ok(radio(true))],
                deeds: Vec::new(),
            })],
        );
        assert_eq!(
            script.waits,
            [
                Some(BUSY_POLL),
                Some(Duration::from_millis(2500)),
                None,
                None,
                Some(Duration::from_millis(900))
            ],
            "no timer while hidden, the timer again once shown"
        );
        assert_eq!(
            told.last(),
            Some(&Update::Seen(Box::new(radio(true)))),
            "showing the page read the radio before any timer ran out"
        );
        assert!(told.contains(&Update::Settled {
            ask: connect(),
            refusal: None
        }));
    }

    #[test]
    fn status_calls_are_bounded_far_below_the_bus_read_timeout() {
        assert!(CALL_BUDGET <= Duration::from_secs(10));
        assert!(
            super::CONNECT_BUDGET > Duration::from_secs(34),
            "a slow device still has time"
        );
    }

    /// Connecting runs on a connection of its own, aimed at BlueZ's exact
    /// owner, and its refusal reads as what happened and what to try.
    #[test]
    fn a_connection_carried_alone_names_what_went_wrong() {
        let bus = FakeBus::default();
        {
            let mut state = bus.0.borrow_mut();
            state.owner = ":1.4".into();
            state.refuse.push((
                "Connect".into(),
                Error::Remote {
                    name: "org.bluez.Error.Failed".into(),
                    text: "br-connection-unknown".into(),
                },
            ));
        }
        let mut link = super::Link::open_bus(bus.clone()).unwrap();
        let said = carry_on(&mut link, &connect()).expect("a refusal");
        assert_eq!(
            said,
            "Studio Headset answered, but the connection could not be set up. Switch Bluetooth off and on, then try again."
        );
        assert_eq!(
            bus.0.borrow().calls,
            [(":1.4".to_owned(), "Connect".to_owned())]
        );
        bus.0.borrow_mut().refuse.clear();
        assert_eq!(carry_on(&mut link, &connect()), None);
        let gone = Fake {
            reads: Vec::new(),
            deeds: vec![Err("The connection ended.".into())],
        };
        assert_eq!(
            carry_on(&mut { gone }, &connect()),
            Some("The connection ended.".into()),
            "a connection that went is a refusal too"
        );
    }

    #[test]
    fn a_call_that_ran_out_of_time_says_bluetooth_stopped_answering() {
        let said = refusal_for(
            &Ask::Refresh,
            &Error::Transport("the message bus stopped answering".into()),
        );
        assert_eq!(said, "This machine's Bluetooth service stopped answering.");
    }

    #[test]
    fn the_refusal_log_names_the_address_and_the_object() {
        let line = refusal_log(
            &connect(),
            &Error::Remote {
                name: "org.bluez.Error.Failed".into(),
                text: "br-connection-unknown".into(),
            },
        );
        assert_eq!(
            line,
            "settings: Studio Headset (11:22:33:44:55:66, /org/bluez/hci0/dev_A) was refused: br-connection-unknown (org.bluez.Error.Failed)"
        );
    }

    /// Guards against leaving the UI stuck showing the radio-lost banner with an empty list when
    /// the radio returns with the same snapshot as before disconnect.
    #[test]
    fn a_radio_that_comes_back_is_described_again() {
        let told = drive(
            vec![connect(), connect(), connect()],
            vec![
                Ok(Fake {
                    reads: vec![Ok(radio(false))],
                    deeds: vec![Ok(None), Err("The connection ended.".into())],
                }),
                Ok(Fake {
                    reads: vec![Ok(radio(false))],
                    deeds: Vec::new(),
                }),
            ],
        );
        let kinds = told
            .iter()
            .map(|update| match update {
                Update::Seen(_) => "seen",
                Update::Lost(_) => "lost",
                Update::Settled { .. } => "settled",
                _ => panic!("ordinary updates belong to their separate dispatcher"),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            kinds,
            ["settled", "seen", "settled", "lost", "settled", "seen"]
        );
    }
}
