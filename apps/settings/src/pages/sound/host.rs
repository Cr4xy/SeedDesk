//! Background thread that follows and reconnects to the sound server, passing World snapshots and
//! Commands. Each World records the command count written when its oldest query was asked so the
//! window knows when an optimistic local change is reflected.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use seeddesk_app_storage::watch::Watcher;
use seeddesk_app_window::shell::calloop::channel::Sender as Wake;
use seeddesk_sound::connection::HANDSHAKE_TIMEOUT;
use seeddesk_sound::protocol::{
    read_card, read_list, read_playback, read_recording, read_server, read_sink, read_source,
    CardInfo, DeviceInfo, ServerInfo, StreamInfo, COMMAND_ERROR, COMMAND_REPLY, COMMAND_SUBSCRIBE,
    COMMAND_SUBSCRIBE_EVENT, SUBSCRIBE_EVERYTHING, VERSION_LADDER,
};
use seeddesk_sound::wire::{Payload, Reader};
use seeddesk_sound::{
    self as sound, Client, Command, Connection, DeviceKind, NonblockingConnection, StreamKind,
    Subject,
};
use seeddesk_wait::Forever;

use crate::pages::sound::hardware;

/// How long one read of the connection that switches mono listening waits
/// before its own deadline is looked at again.
const TRANSACTION_WAIT: Duration = Duration::from_millis(100);

/// How long the thread waits before looking for a sound server again. A
/// session may well start before its sound server does, and a server may be
/// restarted under a running window, so this never gives up.
const RECONNECT_INTERVAL: Duration = Duration::from_secs(2);

pub const CLIENT: Client = Client {
    name: "Settings",
    id: "org.seeddesk.AudioManager",
    icon: None,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct World {
    /// Authority namespace of this joined connection. Numeric objects from
    /// another connection never name recipients here, even at the same index.
    pub instance: u64,
    pub cookie: u32,
    pub server: Option<ServerInfo>,
    /// The protocol version this connection settled on, which decides what the
    /// window may offer.
    pub version: u32,
    pub outputs: Vec<DeviceInfo>,
    pub inputs: Vec<DeviceInfo>,
    pub playback: Vec<StreamInfo>,
    pub recording: Vec<StreamInfo>,
    pub cards: Vec<CardInfo>,
    /// The USB device behind each sound card that is one, by the card's
    /// number in the kernel. Looked up as the cards are described, on the
    /// thread that follows the server and never on the window's.
    pub usb_devices: BTreeMap<u32, PathBuf>,
    /// The lists the server described in a way this app could not read. The
    /// window says so where the list would have been rather than showing an
    /// invented one.
    pub unreadable: Vec<Subject>,
    /// Commands written before this snapshot's oldest query was asked; window changes numbered <=
    /// applied are already included.
    pub applied: u64,
}

impl World {
    #[must_use]
    pub fn devices(&self, kind: DeviceKind) -> &[DeviceInfo] {
        match kind {
            DeviceKind::Output => &self.outputs,
            DeviceKind::Input => &self.inputs,
        }
    }

    pub fn devices_mut(&mut self, kind: DeviceKind) -> &mut Vec<DeviceInfo> {
        match kind {
            DeviceKind::Output => &mut self.outputs,
            DeviceKind::Input => &mut self.inputs,
        }
    }

    #[must_use]
    pub fn streams(&self, kind: StreamKind) -> &[StreamInfo] {
        match kind {
            StreamKind::Playback => &self.playback,
            StreamKind::Recording => &self.recording,
        }
    }

    pub fn streams_mut(&mut self, kind: StreamKind) -> &mut Vec<StreamInfo> {
        match kind {
            StreamKind::Playback => &mut self.playback,
            StreamKind::Recording => &mut self.recording,
        }
    }

    #[must_use]
    pub fn device(&self, kind: DeviceKind, index: u32) -> Option<&DeviceInfo> {
        self.devices(kind)
            .iter()
            .find(|device| device.index == index)
    }

    pub fn device_mut(&mut self, kind: DeviceKind, index: u32) -> Option<&mut DeviceInfo> {
        self.devices_mut(kind)
            .iter_mut()
            .find(|device| device.index == index)
    }

    #[must_use]
    pub fn stream(&self, kind: StreamKind, index: u32) -> Option<&StreamInfo> {
        self.streams(kind)
            .iter()
            .find(|stream| stream.index == index)
    }

    pub fn stream_mut(&mut self, kind: StreamKind, index: u32) -> Option<&mut StreamInfo> {
        self.streams_mut(kind)
            .iter_mut()
            .find(|stream| stream.index == index)
    }

    #[must_use]
    pub fn card(&self, index: u32) -> Option<&CardInfo> {
        self.cards.iter().find(|card| card.index == index)
    }

    pub fn card_mut(&mut self, index: u32) -> Option<&mut CardInfo> {
        self.cards.iter_mut().find(|card| card.index == index)
    }

    #[must_use]
    pub fn default_name(&self, kind: DeviceKind) -> Option<&str> {
        let server = self.server.as_ref()?;
        match kind {
            DeviceKind::Output => server.default_sink.as_deref(),
            DeviceKind::Input => server.default_source.as_deref(),
        }
    }

    #[must_use]
    pub fn is_default(&self, kind: DeviceKind, device: &DeviceInfo) -> bool {
        self.default_name(kind) == Some(device.name.as_str())
    }

    /// What one number names in this description, with what tells it apart
    /// from anything else the server may later give the same number.
    #[must_use]
    pub fn resource(&self, address: Address) -> Option<Resource> {
        match address {
            Address::Device(kind, index) => self.device(kind, index).map(|device| Resource {
                address,
                identity: Identity::Named(device.name.clone()),
            }),
            Address::Stream(kind, index) => self.stream(kind, index).map(|stream| Resource {
                address,
                identity: Identity::Owned {
                    client: stream.client,
                    module: stream.owner_module,
                },
            }),
            Address::Card(index) => self.card(index).map(|card| Resource {
                address,
                identity: Identity::Named(card.name.clone()),
            }),
        }
    }

    #[must_use]
    pub fn holds(&self, resource: &Resource) -> bool {
        self.resource(resource.address).as_ref() == Some(resource)
    }

    #[must_use]
    pub fn still_names(&self, latest: &Self, address: Address) -> bool {
        self.instance == latest.instance
            && self
                .resource(address)
                .is_some_and(|resource| latest.holds(&resource))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Address {
    Device(DeviceKind, u32),
    Stream(StreamKind, u32),
    Card(u32),
}

impl Address {
    /// Everything `command` names by number. A default is named by its
    /// device's name, which is already its identity.
    #[must_use]
    pub fn named_by(command: &Command) -> Vec<Self> {
        match command {
            Command::DeviceVolume { kind, index, .. }
            | Command::DeviceMute { kind, index, .. }
            | Command::Suspend { kind, index, .. }
            | Command::ChoosePort { kind, index, .. } => vec![Self::Device(*kind, *index)],
            Command::StreamVolume { kind, index, .. }
            | Command::StreamMute { kind, index, .. }
            | Command::EndStream { kind, index } => vec![Self::Stream(*kind, *index)],
            Command::MoveStream {
                kind,
                index,
                device,
            } => vec![
                Self::Stream(*kind, *index),
                Self::Device(kind.device_kind(), *device),
            ],
            Command::ChooseProfile { card, .. } => vec![Self::Card(*card)],
            Command::Mono { output, .. } => vec![Self::Device(DeviceKind::Output, *output)],
            Command::MakeDefault { .. } | Command::Reread => Vec::new(),
        }
    }
}

/// What tells one numbered resource apart from another the server gives the
/// same number later: a device's or card's name, or the client and module
/// that own a stream, whose title changes as it plays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Identity {
    Named(String),
    Owned { client: u32, module: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resource {
    pub address: Address,
    pub identity: Identity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    Described(Box<World>),
    Refused(crate::service_locale::DeferredText),
    Gone(crate::service_locale::DeferredText),
}

/// Command paired with a window sequence number so optimistic UI changes can be cleared once caught
/// up. Refresh commands that change nothing use sequence 0 and advance nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Order {
    pub instance: u64,
    pub sequence: u64,
    pub command: Command,
    /// Every resource the command names by number, as the description it
    /// was chosen from named them, in [`Address::named_by`]'s order.
    pub resources: Vec<Resource>,
}

impl Order {
    #[must_use]
    pub fn named_in(world: &World, sequence: u64, command: Command) -> Option<Self> {
        let resources = Address::named_by(&command)
            .into_iter()
            .map(|address| world.resource(address))
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            instance: world.instance,
            sequence,
            command,
            resources,
        })
    }

    fn belongs_to(&self, instance: u64) -> bool {
        self.command == Command::Reread || self.instance == instance
    }

    #[must_use]
    pub fn still_named_in(&self, world: &World) -> bool {
        let addresses = Address::named_by(&self.command);
        addresses.len() == self.resources.len()
            && addresses
                .iter()
                .zip(&self.resources)
                .all(|(address, resource)| resource.address == *address && world.holds(resource))
    }
}

/// Dropped, it ends its thread: `orders` goes first, so the thread its
/// closing `wake` wakes finds nobody left to order anything.
pub struct Host {
    orders: std::sync::mpsc::Sender<Order>,
    /// Written to after each order, which is what wakes the thread.
    wake: UnixStream,
}

impl Host {
    /// Asks the sound server for something. A window whose thread has ended
    /// quietly does nothing, exactly as one with no sound server does.
    pub fn ask(&self, order: Order) {
        if self.orders.send(order).is_ok() {
            // A full pipe already wakes the thread; nothing is lost.
            let _ignored = (&self.wake).write(&[1]);
        }
    }
}

/// Starts the sound-server follower thread, waking updates on change. It sleeps until the server
/// says something or an order is asked, and ends with the returned [`Host`].
pub fn start(updates: &Wake<Update>) -> io::Result<Host> {
    start_at(updates, sound::socket_path()).map(|(host, _worker)| host)
}

pub(crate) fn start_at(
    updates: &Wake<Update>,
    socket: PathBuf,
) -> io::Result<(Host, std::thread::JoinHandle<()>)> {
    let (sender, orders) = std::sync::mpsc::channel();
    let (wake, woken) = wake_pipe()?;
    let updates = updates.clone();
    let worker = std::thread::Builder::new()
        .name("settings-sound".to_owned())
        .spawn(move || follow_forever(&socket, &orders, &woken, &updates))?;
    Ok((
        Host {
            orders: sender,
            wake,
        },
        worker,
    ))
}

fn wake_pipe() -> io::Result<(UnixStream, UnixStream)> {
    let (wake, woken) = UnixStream::pair()?;
    wake.set_nonblocking(true)?;
    woken.set_nonblocking(true)?;
    Ok((wake, woken))
}

fn open(socket: &Path, version: u32) -> io::Result<NonblockingConnection> {
    let until = Instant::now() + HANDSHAKE_TIMEOUT;
    let bound = || until.checked_duration_since(Instant::now());
    NonblockingConnection::open(socket, &CLIENT, version, &bound)
}

fn follow_forever(
    socket: &Path,
    orders: &Receiver<Order>,
    woken: &UnixStream,
    updates: &Wake<Update>,
) {
    // Monotonic across reconnects: an unreadable server payload will repeat on retry.
    let mut rung = 0usize;
    let mut applied = 0u64;
    let mut said_it_was_gone = false;
    let mut instance = 0u64;
    loop {
        let version = VERSION_LADDER[rung];
        match open(socket, version) {
            Ok(connection) => {
                // Every join revokes old authority, including reconnects to
                // the same daemon and protocol-version retries.
                let Some(next) = instance.checked_add(1) else {
                    return;
                };
                instance = next;
                said_it_was_gone = false;
                let follower = Follower::new(connection, socket, instance, &mut applied);
                match follower.run(orders, woken, updates) {
                    // The next rung states less of every description, so
                    // whatever could not be read is not stated at all.
                    Ended::Unreadable => rung = (rung + 1).min(VERSION_LADDER.len() - 1),
                    Ended::Closed(reason) => {
                        if updates.send(Update::Gone(reason)).is_err() {
                            return;
                        }
                        said_it_was_gone = true;
                    }
                    Ended::WindowClosed => return,
                }
            }
            Err(error) => {
                // Said once per outage rather than once per attempt: a machine
                // with no sound server is an ordinary machine.
                if !said_it_was_gone {
                    said_it_was_gone = true;
                    let reason = crate::service_locale::with_detail(
                        "There is no sound server answering.",
                        error.to_string(),
                    );
                    if updates.send(Update::Gone(reason)).is_err() {
                        return;
                    }
                }
            }
        }
        // Drop queued orders on disconnect while advancing applied so optimistic UI state clears.
        loop {
            match orders.try_recv() {
                Ok(order) => applied = applied.max(order.sequence),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        await_server(socket);
    }
}

/// Cap watcher wait by RECONNECT_INTERVAL: connect() can refuse between socket creation and
/// listen() with no further fs event.
fn await_server(socket: &Path) {
    let retry = Instant::now() + RECONNECT_INTERVAL;
    let bound = || retry.checked_duration_since(Instant::now());
    // The socket's directory need not exist yet either: the watcher follows
    // it from the nearest one above that does.
    let followed = Watcher::new().and_then(|watcher| {
        watcher.file(socket)?;
        Ok(watcher)
    });
    match followed {
        Ok(watcher) => {
            let _ = watcher.wait(&bound);
        }
        Err(_) => {
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt nothing can follow the socket, so nothing
            // announces the server
            let _ = seeddesk_wait::pause(&bound);
        }
    }
}

enum Ended {
    Unreadable,
    Closed(crate::service_locale::DeferredText),
    WindowClosed,
}

// Presentation derives from the typed request and numeric protocol error;
// operation words and diagnostic strings in the shared sound client stay fixed.
fn command_refusal(command: &Command) -> crate::service_locale::DeferredText {
    let key = match command {
        Command::DeviceVolume { .. } | Command::StreamVolume { .. } => {
            "The volume could not be changed."
        }
        Command::DeviceMute { .. } | Command::StreamMute { .. } => {
            "The mute setting could not be changed."
        }
        Command::Suspend { .. } => "The sound device could not be switched.",
        Command::MakeDefault { .. } => "The default sound device could not be changed.",
        Command::ChoosePort { .. } => "The connector could not be changed.",
        Command::MoveStream { .. } => "The program's sound stream could not be moved.",
        Command::EndStream { .. } => "The program's sound stream could not be ended.",
        Command::ChooseProfile { .. } => "The sound card's arrangement could not be changed.",
        Command::Mono { .. } => "Mono listening could not be changed.",
        Command::Reread => "The machine's sound could not be read.",
    };
    crate::service_locale::deferred(key, &[])
}
fn refusal_reason(code: u32) -> crate::service_locale::DeferredText {
    let key = match code {
        1 => "The sound server did not allow this.",
        3 => "The sound server did not understand the request.",
        5 => "That device or program is no longer available.",
        15 => "That cannot be done in its current state.",
        19 => "This sound server cannot do that.",
        23 => "This sound server has not implemented that.",
        26 => "The sound server was busy.",
        _ => "The sound server refused the request.",
    };
    crate::service_locale::deferred(key, &[])
}

fn refused(
    operation: crate::service_locale::DeferredText,
    reason: crate::service_locale::DeferredText,
) -> crate::service_locale::DeferredText {
    crate::service_locale::composed(
        "{operation} {reason}",
        &[("operation", operation), ("reason", reason)],
    )
}

fn send_refused(
    updates: &Wake<Update>,
    said: crate::service_locale::DeferredText,
) -> Result<(), Ended> {
    updates
        .send(Update::Refused(said))
        .map_err(|_| Ended::WindowClosed)
}

fn closed(message: &'static str, error: impl std::fmt::Display) -> Ended {
    Ended::Closed(crate::service_locale::with_detail(
        message,
        error.to_string(),
    ))
}

enum Question {
    About(Subject),
    Doing(Command),
    Following,
}

struct Follower<'a> {
    connection: NonblockingConnection,
    /// Where this server listens, for the connection of its own that a
    /// change made of several commands gets.
    socket: &'a Path,
    world: World,
    pending: HashMap<u32, Question>,
    stale: Vec<Subject>,
    /// How many commands have been written on this connection and every one
    /// before it, which is what the window matches its own changes against.
    applied: &'a mut u64,
    /// The smallest [`Self::applied`] any outstanding question was asked at.
    /// Every description answering this round is at least that current.
    floor: Option<u64>,
    changed: bool,
    /// Wait for pending async replies to drain before sending a multi-command transaction.
    deferred: Option<Order>,
}

impl<'a> Follower<'a> {
    fn new(
        connection: NonblockingConnection,
        socket: &'a Path,
        instance: u64,
        applied: &'a mut u64,
    ) -> Self {
        let version = connection.version();
        Self {
            connection,
            socket,
            world: World {
                instance,
                version,
                ..World::default()
            },
            pending: HashMap::new(),
            stale: Subject::ALL
                .into_iter()
                .filter(|subject| subject.described_at(version))
                .collect(),
            applied,
            floor: None,
            changed: true,
            deferred: None,
        }
    }

    fn run(
        mut self,
        orders: &Receiver<Order>,
        woken: &UnixStream,
        updates: &Wake<Update>,
    ) -> Ended {
        let mut subscribe = Payload::new();
        subscribe.u32(SUBSCRIBE_EVERYTHING);
        match self.connection.queue(COMMAND_SUBSCRIBE, &subscribe) {
            Ok(tag) => {
                self.pending.insert(tag, Question::Following);
            }
            Err(error) => return closed("The sound server would not be followed.", error),
        }
        loop {
            if let Err(ended) = self.take_orders(orders, updates) {
                return ended;
            }
            if let Err(ended) = self.ask_about_what_changed() {
                return ended;
            }
            if let Err(error) = self.connection.flush() {
                return closed("The sound server stopped taking commands.", error);
            }
            let packets = match self.connection.receive() {
                Ok(packets) => packets,
                Err(error) => return closed("The sound server stopped answering.", error),
            };
            if packets.is_empty() {
                // Nothing left to read, so nothing to do before the server
                // writes, takes what is still to be written, or an order is
                // asked for: no clock wakes this thread.
                if let Err(error) = self.connection.wait_ready_or(woken.as_fd(), &Forever) {
                    return closed("The sound server stopped answering.", error);
                }
                let mut bytes = [0; 64];
                while matches!((&*woken).read(&mut bytes), Ok(read) if read > 0) {}
                continue;
            }
            for packet in packets {
                match packet.command {
                    COMMAND_SUBSCRIBE_EVENT => {
                        if let Some(facility) = packet.facility() {
                            for subject in Subject::ALL {
                                if subject.touched_by(facility) && !self.stale.contains(&subject) {
                                    self.stale.push(subject);
                                }
                            }
                        }
                    }
                    COMMAND_REPLY => {
                        if let Some(Question::About(subject)) = self.pending.remove(&packet.tag) {
                            if self.absorb(subject, &packet.payload).is_err() {
                                return Ended::Unreadable;
                            }
                        }
                    }
                    COMMAND_ERROR => {
                        let reason = refusal_reason(packet.error_code());
                        let operation = match self.pending.remove(&packet.tag) {
                            Some(Question::Doing(command)) => {
                                self.stale_everything();
                                Some(command_refusal(&command))
                            }
                            // A list the server will not describe is not a
                            // list this window invents: it is left as it was,
                            // and the next notification asks again.
                            Some(Question::About(_)) => Some(crate::service_locale::deferred(
                                "The sound server would not describe its current state.",
                                &[],
                            )),
                            Some(Question::Following) => Some(crate::service_locale::deferred(
                                "The sound server would not be followed.",
                                &[],
                            )),
                            None => None,
                        };
                        if let Some(operation) = operation {
                            if let Err(ended) = send_refused(updates, refused(operation, reason)) {
                                return ended;
                            }
                        }
                    }
                    _ => {}
                }
            }
            if self.pending.is_empty() && self.changed {
                self.world.applied = self.floor.unwrap_or(*self.applied);
                self.floor = None;
                self.changed = false;
                if updates
                    .send(Update::Described(Box::new(self.world.clone())))
                    .is_err()
                {
                    return Ended::WindowClosed;
                }
            }
        }
    }

    fn take_orders(
        &mut self,
        orders: &Receiver<Order>,
        updates: &Wake<Update>,
    ) -> Result<(), Ended> {
        loop {
            let order = match self
                .deferred
                .take()
                .map(Ok)
                .unwrap_or_else(|| orders.try_recv())
            {
                Ok(order) => order,
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => return Err(Ended::WindowClosed),
            };
            if matches!(order.command, Command::Mono { .. }) && !self.pending.is_empty() {
                self.deferred = Some(order);
                return Ok(());
            }
            if order.command == Command::Reread {
                self.stale_everything();
                continue;
            }
            // Advance applied before rejecting stale orders so optimistic UI state still clears.
            *self.applied = (*self.applied).max(order.sequence);
            if !order.belongs_to(self.world.instance) {
                // Drop orders from a prior connection silently instead of sending a spurious
                // refusal.
                self.stale_everything();
                continue;
            }
            if !order.still_named_in(&self.world) {
                // The number now names nothing, or something else this server
                // created since: the person chose a resource that has gone.
                send_refused(
                    updates,
                    refused(command_refusal(&order.command), refusal_reason(5)),
                )?;
                self.stale_everything();
                continue;
            }
            if let Command::Mono { output, enabled } = order.command {
                let result = match self.world.device(DeviceKind::Output, output) {
                    Some(device) => Connection::open(
                        self.socket,
                        &CLIENT,
                        self.connection.version(),
                        TRANSACTION_WAIT,
                    )
                    .and_then(|mut connection| {
                        seeddesk_sound::listening::set_mono(
                            &mut connection,
                            &seeddesk_sound::diagnostics::Device {
                                cookie: self.world.cookie,
                                index: device.index,
                                name: device.name.clone(),
                            },
                            enabled,
                        )
                    }),
                    None => Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "That sound output is no longer available.",
                    )),
                };
                if let Err(error) = result {
                    send_refused(
                        updates,
                        crate::service_locale::with_detail(
                            "Mono listening could not be changed.",
                            error.to_string(),
                        ),
                    )?;
                }
                self.stale_everything();
                continue;
            }
            let Some((number, arguments)) = order.command.encode(self.connection.version()) else {
                send_refused(
                    updates,
                    crate::service_locale::deferred(
                        "This sound server does not support the requested change.",
                        &[],
                    ),
                )?;
                self.stale_everything();
                continue;
            };
            match self.connection.queue(number, &arguments) {
                Ok(tag) => {
                    self.pending
                        .insert(tag, Question::Doing(order.command.clone()));
                }
                Err(error) => {
                    return Err(closed("The sound server stopped taking commands.", error))
                }
            }
        }
    }

    fn stale_everything(&mut self) {
        for subject in Subject::ALL {
            if !self.stale.contains(&subject) {
                self.stale.push(subject);
            }
        }
    }

    fn ask_about_what_changed(&mut self) -> Result<(), Ended> {
        let asking = std::mem::take(&mut self.stale);
        for subject in asking {
            let outstanding = self
                .pending
                .values()
                .any(|question| matches!(question, Question::About(about) if *about == subject));
            if outstanding {
                self.stale.push(subject);
                continue;
            }
            let asked_at = *self.applied;
            match self.connection.queue(subject.command(), &Payload::new()) {
                Ok(tag) => {
                    self.pending.insert(tag, Question::About(subject));
                    self.floor = Some(self.floor.map_or(asked_at, |floor| floor.min(asked_at)));
                }
                Err(error) => {
                    return Err(closed("The sound server stopped taking questions.", error))
                }
            }
        }
        Ok(())
    }

    fn absorb(&mut self, subject: Subject, payload: &[u8]) -> Result<(), ()> {
        let version = self.connection.version();
        self.changed = true;
        let read =
            match subject {
                Subject::Server => {
                    let mut reader = Reader::over(payload);
                    read_server(&mut reader).and_then(|server| {
                        self.world.cookie = reader.u32()?;
                        self.world.server = Some(server);
                        Ok(())
                    })
                }
                Subject::Outputs => {
                    read_list(payload, version, read_sink).map(|list| self.world.outputs = list)
                }
                Subject::Inputs => {
                    read_list(payload, version, read_source).map(|list| self.world.inputs = list)
                }
                Subject::Playback => read_list(payload, version, read_playback)
                    .map(|list| self.world.playback = list),
                Subject::Recording => read_list(payload, version, read_recording)
                    .map(|list| self.world.recording = list),
                Subject::Cards => read_list(payload, version, read_card).map(|list| {
                    self.world.usb_devices =
                        hardware::usb_devices(&list, &hardware::usb_device_of_sound_card);
                    self.world.cards = list;
                }),
            };
        match read {
            Ok(()) => {
                self.world.unreadable.retain(|already| *already != subject);
                Ok(())
            }
            Err(error) => {
                eprintln!(
                    "audio_manager_description_unreadable subject={} version={version} \
                     error={error}",
                    subject.label()
                );
                if !self.world.unreadable.contains(&subject) {
                    self.world.unreadable.push(subject);
                }
                Err(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Address, Identity, Order, Resource, Update, World};
    use seeddesk_sound::protocol::{DeviceInfo, ServerInfo, StreamInfo};
    use seeddesk_sound::Command;
    use seeddesk_sound::{DeviceKind, NonblockingConnection, StreamKind};
    use std::os::unix::net::UnixStream;
    use std::path::Path;

    fn output(index: u32, name: &str) -> DeviceInfo {
        DeviceInfo {
            index,
            name: name.to_owned(),
            ..DeviceInfo::default()
        }
    }

    fn mute(instance: u64, sequence: u64, muted: bool, name: &str) -> Order {
        Order {
            instance,
            sequence,
            command: Command::DeviceMute {
                kind: DeviceKind::Output,
                index: 0,
                muted,
            },
            resources: vec![Resource {
                address: Address::Device(DeviceKind::Output, 0),
                identity: Identity::Named(name.to_owned()),
            }],
        }
    }

    /// A connection past its handshake and the server's end of it. Both
    /// handshake replies exist before the client starts; no worker, timer or
    /// real daemon determines the order of events.
    fn joined() -> (NonblockingConnection, UnixStream) {
        use std::io::Write;
        let (client, mut server) = UnixStream::pair().unwrap();
        for (tag, version) in [(0, Some(32)), (1, None)] {
            server
                .write_all(&reply(tag, |reply| {
                    if let Some(version) = version {
                        reply.u32(version);
                    }
                }))
                .unwrap();
        }
        let connection =
            NonblockingConnection::from_stream(client, &super::CLIENT, 32, &seeddesk_wait::Forever)
                .unwrap();
        (connection, server)
    }

    fn reply(tag: u32, fill: impl FnOnce(&mut seeddesk_sound::wire::Payload)) -> Vec<u8> {
        let mut reply = seeddesk_sound::wire::Payload::new();
        reply.u32(seeddesk_sound::protocol::COMMAND_REPLY);
        reply.u32(tag);
        fill(&mut reply);
        reply.framed()
    }

    /// The next command written to the server's end, with its tag. Waits
    /// for as long as it takes to come.
    fn command(server: &mut UnixStream) -> (u32, u32) {
        use std::io::Read;
        let mut header = [0; 20];
        server.read_exact(&mut header).unwrap();
        let size = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let mut body = vec![0; size];
        server.read_exact(&mut body).unwrap();
        let mut fields = seeddesk_sound::wire::Reader::over(&body);
        (fields.u32().unwrap(), fields.u32().unwrap())
    }

    /// With nothing to read the follower sleeps with no timeout at all, so
    /// only its wake pipe can tell it of an order, and of its window's end.
    #[test]
    fn a_sleeping_follower_takes_an_order_and_its_end_from_the_wake_pipe() {
        use std::io::Write;
        let (connection, mut server) = joined();
        // Nothing but the pair of ends this test holds.
        for _ in 0..2 {
            command(&mut server);
        }
        let (orders, asked) = std::sync::mpsc::channel();
        let (wake, woken) = super::wake_pipe().unwrap();
        let host = super::Host { orders, wake };
        let (updates, _events) = seeddesk_app_window::shell::calloop::channel::channel();
        let follower = std::thread::spawn(move || {
            let mut applied = 0;
            super::Follower::new(connection, Path::new("no-socket"), 1, &mut applied)
                .run(&asked, &woken, &updates)
        });
        let (first, tag) = command(&mut server);
        assert_eq!(first, seeddesk_sound::protocol::COMMAND_SUBSCRIBE);
        server.write_all(&reply(tag, |_| {})).unwrap();
        for _ in seeddesk_sound::Subject::ALL {
            command(&mut server);
        }
        // Every question is asked and unanswered: the server says nothing
        // more, and the next thing to come is this order.
        host.ask(Order {
            instance: 1,
            sequence: 1,
            command: Command::MakeDefault {
                kind: DeviceKind::Output,
                name: "speakers".to_owned(),
            },
            resources: Vec::new(),
        });
        assert_eq!(
            command(&mut server).0,
            seeddesk_sound::protocol::COMMAND_SET_DEFAULT_SINK
        );
        drop(host);
        assert!(matches!(
            follower.join().unwrap(),
            super::Ended::WindowClosed
        ));
    }

    #[test]
    fn the_follower_writes_only_the_current_namespace_order_to_the_socket() {
        use seeddesk_sound::wire::Reader;
        use std::io::Read;
        let (connection, mut server) = joined();
        let mut applied = 0;
        let mut follower =
            super::Follower::new(connection, Path::new("no-socket"), 2, &mut applied);
        // The restarted server gave index 0 to another output than the one
        // an older description of this same connection called index 0.
        follower.world.outputs = vec![output(0, "speakers")];
        let (sender, orders) = std::sync::mpsc::channel();
        let (updates, events) = seeddesk_app_window::shell::calloop::channel::channel();
        for order in [
            mute(1, 9, true, "speakers"),
            mute(2, 10, true, "headphones"),
            mute(2, 11, false, "speakers"),
        ] {
            sender.send(order).unwrap();
        }
        assert!(follower.take_orders(&orders, &updates).is_ok());
        assert_eq!(*follower.applied, 11, "refused orders are still counted");
        follower.connection.flush().unwrap();
        match events.try_recv() {
            Ok(Update::Refused(said)) => assert_eq!(
                said.as_str(),
                "The mute setting could not be changed. \
                 That device or program is no longer available."
            ),
            other => panic!("the replaced output's order is refused aloud: {other:?}"),
        }
        assert!(
            events.try_recv().is_err(),
            "the old connection's order is silent"
        );
        server.set_nonblocking(true).unwrap();
        let mut bytes = Vec::new();
        let _ = server.read_to_end(&mut bytes);
        let mut mutations = Vec::new();
        while !bytes.is_empty() {
            let size = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
            let mut fields = Reader::over(&bytes[20..20 + size]);
            let command = fields.u32().unwrap();
            fields.u32().unwrap();
            if command == seeddesk_sound::protocol::COMMAND_SET_SINK_MUTE {
                assert_eq!(fields.u32().unwrap(), 0);
                fields.string().unwrap();
                mutations.push(fields.boolean().unwrap());
            }
            bytes.drain(..20 + size);
        }
        assert_eq!(mutations, [false], "old mute never crossed the socket");
    }

    #[test]
    fn an_old_connection_never_grants_numeric_authority_on_a_new_one() {
        let old = mute(7, 14, true, "speakers");
        assert!(old.belongs_to(7));
        assert!(!old.belongs_to(8));
        assert!(Order {
            command: Command::Reread,
            resources: Vec::new(),
            ..old
        }
        .belongs_to(8));
    }

    #[test]
    fn an_order_names_the_exact_resources_it_was_chosen_from() {
        let mut chosen = World {
            instance: 3,
            outputs: vec![output(0, "speakers"), output(1, "hdmi")],
            playback: vec![StreamInfo {
                index: 7,
                name: "A song".to_owned(),
                client: 4,
                owner_module: 9,
                ..StreamInfo::default()
            }],
            ..World::default()
        };
        let moved = Order::named_in(
            &chosen,
            5,
            Command::MoveStream {
                kind: StreamKind::Playback,
                index: 7,
                device: 1,
            },
        )
        .expect("both resources are described");
        assert_eq!(moved.instance, 3);
        assert_eq!(moved.resources.len(), 2);
        assert!(moved.still_named_in(&chosen));
        // A stream's title follows what it plays; it is still the same stream.
        chosen.playback[0].name = "The next song".to_owned();
        assert!(moved.still_named_in(&chosen));
        let mut reused = chosen.clone();
        reused.outputs[1].name = "usb-headset".to_owned();
        assert!(
            !moved.still_named_in(&reused),
            "index 1 is another output now"
        );
        let mut reowned = chosen.clone();
        reowned.playback[0].client = 8;
        assert!(
            !moved.still_named_in(&reowned),
            "index 7 is another program now"
        );
        reowned.playback.clear();
        assert!(!moved.still_named_in(&reowned));
        assert!(
            Order::named_in(&reowned, 6, moved.command.clone()).is_none(),
            "nothing is ordered for a resource the description lacks"
        );
        let forged = Order {
            resources: Vec::new(),
            ..moved
        };
        assert!(!forged.still_named_in(&chosen), "every number is bound");
        assert!(chosen.still_names(&chosen, Address::Device(DeviceKind::Output, 0)));
        let restarted = World {
            instance: 4,
            ..chosen.clone()
        };
        assert!(!chosen.still_names(&restarted, Address::Device(DeviceKind::Output, 0)));
    }

    #[test]
    fn the_default_device_is_the_one_the_server_names() {
        let world = World {
            server: Some(ServerInfo {
                default_sink: Some("speakers".to_owned()),
                ..ServerInfo::default()
            }),
            outputs: vec![
                DeviceInfo {
                    index: 0,
                    name: "speakers".to_owned(),
                    ..DeviceInfo::default()
                },
                DeviceInfo {
                    index: 1,
                    name: "hdmi".to_owned(),
                    ..DeviceInfo::default()
                },
            ],
            ..World::default()
        };
        assert!(world.is_default(DeviceKind::Output, &world.outputs[0]));
        assert!(!world.is_default(DeviceKind::Output, &world.outputs[1]));
        assert!(!world.is_default(DeviceKind::Input, &world.outputs[0]));
        assert_eq!(
            world
                .device(DeviceKind::Output, 1)
                .map(|device| device.name.as_str()),
            Some("hdmi")
        );
        assert_eq!(world.device(DeviceKind::Output, 9), None);
    }
}
