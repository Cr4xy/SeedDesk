//! Watches driver sockets in `device_controls` for hardware controls Settings does not speak.
//! `Order` sequences match the sound server's to clear optimistic UI; `Outcome` reports refusal
//! separately from driver health.

use std::collections::BTreeMap;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};

use seeddesk_app_services::device_controls::{
    self, Connection, Device, Endpoint, FromDriver, Heard as Said, ToDriver, Value,
};
use seeddesk_app_services::wait::{self, Forever, Interest};
use seeddesk_app_services::watch::Watcher;
use seeddesk_app_window::shell::calloop::channel::Sender as Wake;
use seeddesk_sound::protocol::CardInfo;
use seeddesk_sound::DeviceKind;

use crate::pages::sound::host::World;

const SOUND_CLASS_DIRECTORY: &str = "/sys/class/sound";

/// Identifies a device on a specific driver connection; connection IDs never repeat
/// across reconnects so stale orders cannot reach a restarted driver reusing device names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceKey {
    /// The driver's socket name: its application identifier.
    pub driver: String,
    pub connection: u64,
    pub device: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offered {
    /// The window's name for it, kept for as long as the same device of the
    /// same connection is offered.
    pub number: u32,
    pub key: DeviceKey,
    pub device: Device,
}

impl Offered {
    #[must_use]
    pub fn value(&self, id: &str) -> Option<&Value> {
        self.device.control(id).map(|control| &control.value)
    }

    /// Gives control `id` the value `value` in this copy, which is what the
    /// window shows until the driver states the device again.
    pub fn apply(&mut self, request: &Request) {
        if let Some(control) = self
            .device
            .groups
            .iter_mut()
            .flat_map(|group| &mut group.controls)
            .find(|control| control.id == request.control)
        {
            if control.kind.holds(&request.value) {
                control.value = request.value.clone();
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub control: String,
    pub value: Value,
}

impl Request {
    /// Whether both set the same control, so the later replaces the earlier.
    #[must_use]
    pub fn same_setting(&self, other: &Self) -> bool {
        self.control == other.control
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Order {
    pub sequence: u64,
    pub key: DeviceKey,
    pub request: Request,
}

/// What the thread tells the window: every device every driver offers, and
/// for each connection the highest order it has said its statement includes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub devices: Vec<Offered>,
    pub applied: BTreeMap<u64, u64>,
}

impl Report {
    /// Whether the statement of `key`'s device already includes order
    /// `sequence`, or the connection that would have made it is gone.
    #[must_use]
    pub fn includes(&self, key: &DeviceKey, sequence: u64) -> bool {
        self.applied
            .get(&key.connection)
            .is_none_or(|applied| *applied >= sequence)
    }

    /// Whether the connection asked for order `sequence` is still offering
    /// `key`'s device without a problem and states that this report includes
    /// the order.
    #[must_use]
    pub fn confirms(&self, key: &DeviceKey, sequence: u64) -> bool {
        self.applied
            .get(&key.connection)
            .is_some_and(|applied| *applied >= sequence)
            && self
                .devices
                .iter()
                .any(|offered| offered.device.problem.is_none() && offered.key == *key)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub sequence: u64,
    pub key: DeviceKey,
    pub request: Request,
    pub failure: Option<crate::service_locale::DeferredText>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    Report(Report),
    Outcome(Box<Outcome>),
}

pub struct Host {
    asks: std::sync::mpsc::Sender<Ask>,
    /// Written to after each ask, which is what wakes the thread.
    wake: UnixStream,
}

#[derive(Debug)]
enum Ask {
    Order(Order),
    /// The interface language changed: every driver is asked for its labels
    /// in this one.
    Language(String),
}

impl Host {
    /// Asks a device for something. A window whose thread has ended quietly
    /// does nothing, exactly as one with no device does.
    pub fn ask(&self, order: Order) {
        self.send(Ask::Order(order));
    }

    pub fn language(&self, language: &str) {
        self.send(Ask::Language(language.to_owned()));
    }

    fn send(&self, ask: Ask) {
        if self.asks.send(ask).is_ok() {
            // A full wake pipe already wakes the thread; nothing is lost.
            let _ignored = (&self.wake).write(&[1]);
        }
    }
}

/// Starts the driver-watcher thread on the session channel; sending on `reports` wakes
/// the caller's loop, and dropping the returned `Host` stops the thread.
pub fn start(reports: &Wake<Heard>, language: &str) -> io::Result<Host> {
    let home = seeddesk_app_services::homes::session_home()
        .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "the session names no home"))?;
    let reports = reports.clone();
    start_in(
        device_controls::channel_directory(&home),
        move |heard| reports.send(heard).is_ok(),
        language,
    )
}

/// [`start`] for the drivers in `directory`, telling `tell` what they say
/// for as long as it answers that somebody is listening.
fn start_in(
    directory: PathBuf,
    tell: impl Fn(Heard) -> bool + Send + 'static,
    language: &str,
) -> io::Result<Host> {
    let (asks, asked) = std::sync::mpsc::channel();
    let (wake, woken) = UnixStream::pair()?;
    wake.set_nonblocking(true)?;
    woken.set_nonblocking(true)?;
    let watcher = Watcher::new()?;
    watcher.directory(&directory)?;
    let language = language.to_owned();
    std::thread::Builder::new()
        .name("settings-device-controls".to_owned())
        .spawn(move || {
            Follower {
                directory,
                language,
                drivers: Vec::new(),
                next_connection: 0,
                numbers: BTreeMap::new(),
                next_number: 0,
                orders: BTreeMap::new(),
            }
            .follow(&asked, &woken, &watcher, &tell);
        })?;
    Ok(Host { asks, wake })
}

struct Driver {
    name: String,
    connection: u64,
    link: Connection,
    devices: Vec<Device>,
    applied: u64,
}

struct Follower {
    directory: PathBuf,
    language: String,
    drivers: Vec<Driver>,
    next_connection: u64,
    numbers: BTreeMap<DeviceKey, u32>,
    next_number: u32,
    /// Every order passed on and not yet answered, by its number.
    orders: BTreeMap<u64, Order>,
}

fn gone() -> crate::service_locale::DeferredText {
    crate::service_locale::deferred("This device is no longer available.", &[])
}

fn outcome(order: Order, failure: Option<crate::service_locale::DeferredText>) -> Outcome {
    Outcome {
        sequence: order.sequence,
        key: order.key,
        request: order.request,
        failure,
    }
}

impl Follower {
    fn follow(
        mut self,
        asked: &Receiver<Ask>,
        woken: &UnixStream,
        watcher: &Watcher,
        tell: &dyn Fn(Heard) -> bool,
    ) {
        let mut look = true;
        loop {
            if look {
                for outcome in self.connect() {
                    if !tell(Heard::Outcome(Box::new(outcome))) {
                        return;
                    }
                }
                if !tell(Heard::Report(self.report())) {
                    return;
                }
            }
            look = false;
            let readiness = {
                let mut descriptors = vec![
                    (woken.as_fd(), Interest::Readable),
                    (watcher.as_fd(), Interest::Readable),
                ];
                descriptors.extend(
                    self.drivers
                        .iter()
                        .map(|driver| (driver.link.as_fd(), driver.link.interest())),
                );
                wait::first_ready(&descriptors, &Forever)
            };
            if readiness.is_err() {
                return;
            }
            let mut bytes = [0; 64];
            while matches!((&*woken).read(&mut bytes), Ok(read) if read > 0) {}
            if watcher.changes().is_ok_and(|changes| !changes.is_empty()) {
                look = true;
            }
            loop {
                match asked.try_recv() {
                    Ok(Ask::Order(order)) => {
                        if let Some(outcome) = self.pass_on(order) {
                            if !tell(Heard::Outcome(Box::new(outcome))) {
                                return;
                            }
                        }
                    }
                    Ok(Ask::Language(language)) => {
                        self.language = language;
                        for driver in &mut self.drivers {
                            let _ignored = driver.link.send(&ToDriver::Hello {
                                schema: device_controls::SCHEMA,
                                language: self.language.clone(),
                            });
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            let (changed, outcomes) = self.hear();
            for outcome in outcomes {
                if !tell(Heard::Outcome(Box::new(outcome))) {
                    return;
                }
            }
            if changed && !look && !tell(Heard::Report(self.report())) {
                return;
            }
        }
    }

    /// Connects to every driver whose socket is there and is not followed
    /// yet, and lets go of every one whose socket is gone, answering what
    /// became of the orders those had not answered.
    fn connect(&mut self) -> Vec<Outcome> {
        let found = device_controls::endpoints(&self.directory).unwrap_or_default();
        let gone_drivers: Vec<u64> = self
            .drivers
            .iter()
            .filter(|driver| !found.iter().any(|endpoint| endpoint.name == driver.name))
            .map(|driver| driver.connection)
            .collect();
        let mut outcomes = Vec::new();
        for connection in gone_drivers {
            outcomes.extend(self.drop_connection(connection));
        }
        for endpoint in found {
            if self
                .drivers
                .iter()
                .any(|driver| driver.name == endpoint.name)
            {
                continue;
            }
            self.open(&endpoint);
        }
        outcomes
    }

    fn open(&mut self, endpoint: &Endpoint) {
        // Ignore dead sockets; directory polling picks up the driver again if it restarts.
        let Ok(link) = Connection::open(endpoint, &self.language) else {
            return;
        };
        self.next_connection += 1;
        self.drivers.push(Driver {
            name: endpoint.name.clone(),
            connection: self.next_connection,
            link,
            devices: Vec::new(),
            applied: 0,
        });
    }

    fn drop_connection(&mut self, connection: u64) -> Vec<Outcome> {
        self.drivers
            .retain(|driver| driver.connection != connection);
        let unanswered: Vec<u64> = self
            .orders
            .iter()
            .filter(|(_, order)| order.key.connection == connection)
            .map(|(sequence, _)| *sequence)
            .collect();
        unanswered
            .into_iter()
            .filter_map(|sequence| self.orders.remove(&sequence))
            .map(|order| outcome(order, Some(gone())))
            .collect()
    }

    fn pass_on(&mut self, order: Order) -> Option<Outcome> {
        let Some(driver) = self
            .drivers
            .iter_mut()
            .find(|driver| driver.connection == order.key.connection)
        else {
            return Some(outcome(order, Some(gone())));
        };
        let sent = driver.link.send(&ToDriver::Set {
            request: order.sequence,
            device: order.key.device.clone(),
            control: order.request.control.clone(),
            value: order.request.value.clone(),
        });
        if sent.is_err() {
            let connection = driver.connection;
            self.orders.insert(order.sequence, order);
            return self.drop_connection(connection).into_iter().next();
        }
        self.orders.insert(order.sequence, order);
        None
    }

    fn hear(&mut self) -> (bool, Vec<Outcome>) {
        let mut changed = false;
        let mut outcomes = Vec::new();
        let mut ended = Vec::new();
        for driver in &mut self.drivers {
            if driver.link.flush().is_err() {
                ended.push(driver.connection);
                continue;
            }
            match driver.link.hear() {
                Said::Said(statements) => {
                    for statement in statements {
                        match statement {
                            FromDriver::Devices { applied, devices } => {
                                driver.applied = driver.applied.max(applied);
                                driver.devices = devices;
                                changed = true;
                            }
                            FromDriver::Outcome { request, failure } => {
                                let Some(order) = self
                                    .orders
                                    .get(&request)
                                    .filter(|order| order.key.connection == driver.connection)
                                    .cloned()
                                else {
                                    continue;
                                };
                                self.orders.remove(&request);
                                outcomes.push(outcome(
                                    order,
                                    failure.map(|said| {
                                        crate::service_locale::with_detail(
                                            "The device did not take the change.",
                                            said,
                                        )
                                    }),
                                ));
                            }
                        }
                    }
                }
                Said::Gone(_) => ended.push(driver.connection),
            }
        }
        for connection in ended {
            outcomes.extend(self.drop_connection(connection));
            changed = true;
        }
        (changed, outcomes)
    }

    fn report(&mut self) -> Report {
        let mut devices = Vec::new();
        let mut applied = BTreeMap::new();
        let mut numbers = BTreeMap::new();
        for driver in &self.drivers {
            applied.insert(driver.connection, driver.applied);
            for device in &driver.devices {
                let key = DeviceKey {
                    driver: driver.name.clone(),
                    connection: driver.connection,
                    device: device.id.clone(),
                };
                let number = match self.numbers.get(&key) {
                    Some(number) => *number,
                    None => {
                        self.next_number += 1;
                        self.next_number
                    }
                };
                numbers.insert(key.clone(), number);
                devices.push(Offered {
                    number,
                    key,
                    device: device.clone(),
                });
            }
        }
        self.numbers = numbers;
        Report { devices, applied }
    }
}

/// The USB device behind each of `cards` that is one, by the card's number in
/// the kernel.
#[must_use]
pub fn usb_devices(
    cards: &[CardInfo],
    usb_device_of_card: &dyn Fn(u32) -> Option<PathBuf>,
) -> BTreeMap<u32, PathBuf> {
    cards
        .iter()
        .filter_map(card_number)
        .filter_map(|card| Some((card, usb_device_of_card(card)?)))
        .collect()
}

/// Asks the kernel's own tree, which may wait on it: never on a window's thread.
#[must_use]
pub fn usb_device_of_sound_card(card: u32) -> Option<PathBuf> {
    // The card sits inside its USB interface, which sits inside the device.
    std::fs::canonicalize(
        Path::new(SOUND_CLASS_DIRECTORY)
            .join(format!("card{card}"))
            .join("device"),
    )
    .ok()?
    .parent()
    .map(Path::to_path_buf)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    pub offered: Offered,
    /// The input (or, for a card with none, the output) it stands beside, or
    /// nothing for a device the sound server has made nothing of, or whose
    /// card is ambiguous.
    pub beside: Option<(DeviceKind, u32)>,
}

/// Puts every device beside what the sound server made of its card, pairing
/// only where the card is unique to it. Others stand on their own.
#[must_use]
pub fn place(
    offered: &[Offered],
    world: &World,
    usb_device_of_card: &dyn Fn(u32) -> Option<PathBuf>,
) -> Vec<Placement> {
    let cards: Vec<_> = offered
        .iter()
        .map(|offered| card_of(offered, &world.cards, usb_device_of_card))
        .collect();
    offered
        .iter()
        .zip(&cards)
        .map(|(offered, card)| {
            let beside = card
                .filter(|card| {
                    cards
                        .iter()
                        .flatten()
                        .filter(|other| other.index == card.index)
                        .count()
                        == 1
                })
                .and_then(|card| {
                    world
                        .inputs
                        .iter()
                        .find(|input| input.card == card.index && !input.is_monitor())
                        .map(|input| (DeviceKind::Input, input.index))
                        .or_else(|| {
                            world
                                .outputs
                                .iter()
                                .find(|output| output.card == card.index)
                                .map(|output| (DeviceKind::Output, output.index))
                        })
                });
            Placement {
                offered: offered.clone(),
                beside,
            }
        })
        .collect()
}

fn unique<'a>(mut cards: impl Iterator<Item = &'a CardInfo>) -> Option<&'a CardInfo> {
    let card = cards.next()?;
    cards.next().is_none().then_some(card)
}

/// The one card that is this device: the card whose USB device the device
/// says it is, else the one card whose serial carries its serial.
fn card_of<'a>(
    offered: &Offered,
    cards: &'a [CardInfo],
    usb_device_of_card: &dyn Fn(u32) -> Option<PathBuf>,
) -> Option<&'a CardInfo> {
    let usb = offered.device.usb.as_ref()?;
    let by_device = unique(cards.iter().filter(|card| {
        card_number(card)
            .and_then(usb_device_of_card)
            .is_some_and(|device| device == Path::new(&usb.sysfs))
    }));
    by_device.or_else(|| {
        unique(cards.iter().filter(|card| {
            !usb.serial.is_empty()
                && card
                    .property("device.serial")
                    .is_some_and(|serial| serial.contains(&usb.serial))
        }))
    })
}

fn card_number(card: &CardInfo) -> Option<u32> {
    card.property("alsa.card")
        .or_else(|| card.property("api.alsa.card"))
        .and_then(|number| number.trim().parse().ok())
}

#[cfg(test)]
#[path = "hardware_tests.rs"]
mod tests;
