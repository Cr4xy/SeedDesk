//! Reads host NetworkManager and BlueZ via one shared system-bus thread using GetManagedObjects
//! snapshots rate-limited by REFRESH_INTERVAL (750 ms); only ask_for_radio toggles radios, never
//! connects/pairs. Unanswered services stay unchecked/unknown, and NetworkStatus::internet stays
//! None unless NM's connectivity check is available and enabled.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[cfg(not(test))]
use std::sync::Mutex;

#[cfg(not(test))]
use std::{
    os::fd::AsFd,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
};

#[cfg(not(test))]
use anyhow::Result;

#[cfg(not(test))]
use crate::dbus::Connection;
use crate::dbus::{
    Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE, PROPERTIES_INTERFACE,
};

/// Where the machine's own services answer. Reading them needs no privilege:
/// both publish their state to every client on this bus.
#[cfg(not(test))]
const SYSTEM_BUS: &str = "/run/dbus/system_bus_socket";

const NETWORK_SERVICE: &str = "org.freedesktop.NetworkManager";
#[cfg(not(test))]
const NETWORK_OBJECT_MANAGER_PATH: &str = "/org/freedesktop";
const NETWORK_MANAGER_PATH: &str = "/org/freedesktop/NetworkManager";
const NETWORK_MANAGER_INTERFACE: &str = "org.freedesktop.NetworkManager";
const NETWORK_DEVICE_INTERFACE: &str = "org.freedesktop.NetworkManager.Device";
const NETWORK_WIRELESS_INTERFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const NETWORK_ACCESS_POINT_INTERFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";
const NETWORK_ACTIVE_INTERFACE: &str = "org.freedesktop.NetworkManager.Connection.Active";

const BLUETOOTH_SERVICE: &str = "org.bluez";
const BLUETOOTH_OBJECT_MANAGER_PATH: &str = "/";
const BLUETOOTH_ADAPTER_INTERFACE: &str = "org.bluez.Adapter1";
const BLUETOOTH_DEVICE_INTERFACE: &str = "org.bluez.Device1";
const BLUETOOTH_BATTERY_INTERFACE: &str = "org.bluez.Battery1";

#[path = "peripheral_battery.rs"]
pub mod peripheral_battery;
use peripheral_battery::{
    DeviceBattery, PeripheralBatteryNotice, Policy as PeripheralBatteryPolicy,
};

const OBJECT_MANAGER_INTERFACE: &str = "org.freedesktop.DBus.ObjectManager";

/// The empty object path, which is what NetworkManager says instead of naming
/// nothing at all.
const NO_OBJECT: &str = "/";

/// How long a name a person reads may be. Both services carry names their
/// owner chose — a wireless network's own name, a headset's — so they are
/// bounded before they ever reach a tooltip.
pub const MAX_STATUS_NAME_BYTES: usize = 96;

/// The most objects one answer may describe before this reader stops. Far
/// above a machine with every radio it can hold, and the bound that keeps a
/// service that has lost its mind from filling this thread.
const MAX_OBJECTS: usize = 4096;

/// Minimum interval between GetManagedObjects refreshes; prevents Wi-Fi scanning's rapid
/// signal-strength property changes from flooding D-Bus round trips.
const REFRESH_INTERVAL: Duration = Duration::from_millis(750);

/// Backoff before reconnecting when the system bus or services are missing; 5s is enough because
/// opening the control window queries independently.
#[cfg(not(test))]
const RECONNECT_INTERVAL: Duration = Duration::from_secs(5);

/// The longest this thread sleeps while everything is answered. Waking alone
/// asks neither service again; their signals schedule the next reading.
#[cfg(not(test))]
const IDLE_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NetworkKind {
    #[default]
    Other,
    Ethernet,
    Wireless,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NetworkState {
    #[default]
    Unknown,
    Off,
    Disconnected,
    Connecting,
    Connected,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkStatus {
    /// Whether this desktop has finished looking for the service at all.
    /// Before then, absence means "checking", not "there is none".
    pub checked: bool,
    pub service: bool,
    pub state: NetworkState,
    pub kind: NetworkKind,
    /// The active connection's own name — a wireless network's name, or the
    /// name of the profile a cable is up under. User content: it reaches the
    /// screen and nothing else.
    pub name: Option<String>,
    /// Wireless signal strength as a percentage, for a wireless connection
    /// whose access point states one.
    pub signal: Option<u8>,
    /// Whether the wider internet really answers, and `None` whenever nothing
    /// supported has established that. A shell must never read `None` as yes.
    pub internet: Option<bool>,
    /// Whether NM reports a default IPv4 or IPv6 route. A service that has
    /// not answered (or has vanished) leaves this unknown, not disconnected.
    pub available: Option<bool>,
    /// NM's explicit or estimated default-connection cost. Unknown is not
    /// an unmetered connection.
    pub metered: Option<bool>,
    /// NM connectivity numbering: local=1, limited=2, captive=3, full=4.
    pub connectivity: Option<u32>,
    pub wireless_off: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BluetoothStatus {
    pub checked: bool,
    pub service: bool,
    /// Whether the machine has an adapter at all. A machine with none has no
    /// Bluetooth to show, and the button is not offered.
    pub adapter: bool,
    /// Whether an adapter is switched on. An adapter that is off keeps its
    /// button: turning it back on is exactly what somebody pressing it wants.
    pub powered: bool,
    pub connected: usize,
    /// What the first connected device calls itself. User content.
    pub connected_name: Option<String>,
    /// Exact connected devices. A missing, removed or invalid Battery1 reading
    /// stays unknown; radio power is never interpreted as remaining charge.
    pub connected_devices: Vec<DeviceBattery>,
}

/// Both readings together, which is what the shell takes in one go so a bar
/// never draws one service from this moment against the other from the last.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemStatus {
    pub network: NetworkStatus,
    pub bluetooth: BluetoothStatus,
}

#[derive(Default)]
struct Shared {
    status: SystemStatus,
    peripheral_battery: PeripheralBatteryPolicy,
    /// Whether the person last asked for the Wi-Fi radio on or off, until the
    /// host thread has sent that to NetworkManager.
    wireless_wanted: Option<bool>,
    bluetooth_wanted: Option<bool>,
}

impl Shared {
    fn observe_bluetooth(&mut self, reading: BluetoothStatus) {
        self.peripheral_battery.observe(&reading);
        self.status.bluetooth = reading;
    }

    fn invalidate_bluetooth_batteries(&mut self) {
        self.peripheral_battery.invalidate();
        for device in &mut self.status.bluetooth.connected_devices {
            device.percentage = None;
        }
    }
}

#[cfg(not(test))]
struct Host {
    shared: Arc<Mutex<Shared>>,
    started: AtomicBool,
    /// The eventfd a switched radio nudges the thread over, so
    /// the request goes out at once rather than at the next idle look.
    wake: Option<Arc<seeddesk_wait::Wake>>,
}

#[cfg(not(test))]
static HOST: OnceLock<Host> = OnceLock::new();

/// Starts following host network and Bluetooth services once; takes no arguments because
/// NetworkManager and BlueZ sit at fixed system-bus addresses readable without privilege.
#[cfg(not(test))]
pub fn adopt() {
    join(Path::new(SYSTEM_BUS));
}

/// A test never joins the machine's own services. They are the running
/// machine's, and a suite that read them would report the developer's own
/// wireless network out of a unit test; [`stand_in`] answers instead.
#[cfg(test)]
pub fn adopt() {}

#[cfg(not(test))]
fn join(socket: &Path) {
    let host = HOST.get_or_init(|| {
        // Without the eventfd a switched radio waits for the next look instead.
        let wake = seeddesk_wait::Wake::new().ok().map(Arc::new);
        Host {
            shared: Arc::new(Mutex::new(Shared::default())),
            started: AtomicBool::new(false),
            wake,
        }
    });
    if host.started.swap(true, Ordering::SeqCst) {
        return;
    }
    let shared = Arc::clone(&host.shared);
    let socket = socket.to_path_buf();
    let wake = host.wake.clone();
    match std::thread::Builder::new()
        .name("seeddesk-system-status".to_owned())
        .spawn(move || run(&socket, &shared, wake.as_deref()))
    {
        Ok(_) => eprintln!("system_status_started"),
        Err(error) => eprintln!("system_status_unstartable error={error:#}"),
    }
}

pub fn status() -> SystemStatus {
    held(|shared| shared.status.clone()).unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Radio {
    Wireless,
    Bluetooth,
}

/// Queues a radio toggle if the service is present (returning whether it was queued) without
/// mutating readings locally; status updates only when the service signals.
pub fn ask_for_radio(radio: Radio, on: bool) -> bool {
    let queued = held(|shared| match radio {
        Radio::Wireless if shared.status.network.service => {
            shared.wireless_wanted = Some(on);
            true
        }
        Radio::Bluetooth if shared.status.bluetooth.adapter => {
            shared.bluetooth_wanted = Some(on);
            true
        }
        _ => false,
    })
    .unwrap_or(false);
    #[cfg(not(test))]
    if queued {
        if let Some(host) = HOST.get() {
            if let Some(wake) = &host.wake {
                let _ = wake.wake();
            }
        }
    }
    queued
}

/// What a test's quick actions asked of the radios: Wi-Fi, then Bluetooth.
#[cfg(any(test, feature = "test-support"))]
pub fn asked_radios() -> (Option<bool>, Option<bool>) {
    held(|shared| (shared.wireless_wanted, shared.bluetooth_wanted)).unwrap_or_default()
}

/// Drain once into the desktop's existing notification store. Suppression is
/// owned by the service, independently of output count or Settings being open.
pub fn take_peripheral_battery_notices() -> Vec<PeripheralBatteryNotice> {
    held(|shared| shared.peripheral_battery.take_notices()).unwrap_or_default()
}

#[cfg(not(test))]
fn held<T>(act: impl FnOnce(&mut Shared) -> T) -> Option<T> {
    #[cfg(feature = "test-support")]
    if STAND_IN.with(|held| held.borrow().is_some()) {
        return STAND_IN.with(|held| held.borrow_mut().as_mut().map(act));
    }
    let host = HOST.get()?;
    Some(with(&host.shared, act))
}

/// The same, for a test: whatever [`stand_in`] put on this thread. The
/// stand-in belongs to the thread rather than to the process because the suite
/// runs its tests at once and on several threads.
#[cfg(test)]
fn held<T>(act: impl FnOnce(&mut Shared) -> T) -> Option<T> {
    STAND_IN.with(|held| held.borrow_mut().as_mut().map(act))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static STAND_IN: std::cell::RefCell<Option<Shared>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub fn stand_in(status: SystemStatus) {
    STAND_IN.with(|held| {
        let mut shared = Shared::default();
        shared.observe_bluetooth(status.bluetooth.clone());
        shared.status = status;
        *held.borrow_mut() = Some(shared);
    });
}

#[cfg(not(test))]
fn with<T>(shared: &Mutex<Shared>, act: impl FnOnce(&mut Shared) -> T) -> T {
    // A thread that panicked while holding this lock left the desktop's idea
    // of the radios behind, not the desktop's state. Reading it is better than
    // taking the whole shell down with it.
    let mut guard = shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    act(&mut guard)
}

#[cfg(not(test))]
fn run(socket: &Path, shared: &Mutex<Shared>, wake: Option<&seeddesk_wait::Wake>) {
    // SAFETY: getuid always succeeds and reads nothing outside the caller.
    let uid = unsafe { libc::getuid() };
    let mut announced = false;
    loop {
        match Connection::open(socket, uid) {
            Ok(connection) => {
                announced = false;
                if let Err(error) = serve(connection, shared, wake) {
                    eprintln!("system_status_bus_lost error={error:#}");
                }
            }
            Err(_) => {
                // Said once per outage rather than once per attempt: a machine
                // with no system bus is unusual but not this desktop's to
                // shout about every five seconds for a whole session.
                if !announced {
                    announced = true;
                    eprintln!("system_status_unavailable class=connect");
                }
            }
        }
        // Nothing is known about services this desktop can no longer reach.
        // The readings stay checked — this desktop did look — and say the
        // services are not answering.
        with(shared, |shared| {
            shared.status = SystemStatus {
                network: NetworkStatus {
                    checked: true,
                    ..NetworkStatus::default()
                },
                bluetooth: BluetoothStatus {
                    checked: true,
                    ..BluetoothStatus::default()
                },
            };
            shared.peripheral_battery.invalidate();
        });
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt NetworkManager, BlueZ or the system bus coming back announces it to no
        // one outside; it is asked again after the reconnect interval
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(RECONNECT_INTERVAL));
    }
}

#[cfg(not(test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Subject {
    Network,
    Bluetooth,
    /// The answer to switching a radio, which only says whether it was
    /// allowed: the reading follows from the service's own signals.
    Switch(Radio),
}

/// One service being followed: whether its description is stale, whether a
/// question about it is out, and the earliest the next one may go.
#[derive(Clone, Copy, Debug)]
struct Following {
    wanted: bool,
    asked: bool,
    ready_at: Instant,
}

impl Following {
    fn new(now: Instant) -> Self {
        Self {
            wanted: true,
            asked: false,
            ready_at: now,
        }
    }

    fn due(&self, now: Instant) -> bool {
        self.wanted && !self.asked && self.ready_at <= now
    }

    fn next(&self, now: Instant) -> Option<Instant> {
        (self.wanted && !self.asked).then(|| self.ready_at.max(now))
    }

    fn asked(&mut self, now: Instant) {
        self.wanted = false;
        self.asked = true;
        self.ready_at = now + REFRESH_INTERVAL;
    }

    fn changed(&mut self) {
        self.wanted = true;
    }

    fn answered(&mut self) {
        self.asked = false;
    }
}

/// D-Bus stamps BlueZ signals with its unique owner (e.g. :1.23), never org.bluez, so match by
/// signal shape.
fn bluetooth_changed(message: &Message) -> bool {
    if message.kind != MessageKind::Signal {
        return false;
    }
    if message.is(BUS_INTERFACE, "NameOwnerChanged") {
        return bluetooth_owner_changed(message);
    }
    if !message
        .sender
        .as_deref()
        .is_some_and(|sender| sender.starts_with(':'))
    {
        return false;
    }
    if message.is(PROPERTIES_INTERFACE, "PropertiesChanged") {
        let [Value::Str(interface), changed, invalidated] = message.body.as_slice() else {
            return false;
        };
        let Some(changed) = signal_array(changed, "{sv}") else {
            return false;
        };
        let Some(invalidated) = signal_array(invalidated, "s") else {
            return false;
        };
        return message.path.as_deref().is_some_and(bluetooth_object)
            && bluetooth_interface(interface)
            && signal_properties(interface, changed)
            && invalidated
                .iter()
                .all(|value| matches!(value, Value::Str(_)))
            && (changed.iter().any(|entry| {
                matches!(entry, Value::DictEntry(name, _)
                    if matches!(name.as_ref(), Value::Str(name)
                        if bluetooth_property(interface, name)))
            }) || invalidated.iter().any(
                |name| matches!(name, Value::Str(name) if bluetooth_property(interface, name)),
            ));
    }
    if message.path.as_deref() != Some(BLUETOOTH_OBJECT_MANAGER_PATH) {
        return false;
    }
    let [Value::ObjectPath(path), interfaces] = message.body.as_slice() else {
        return false;
    };
    if !bluetooth_object(path) {
        return false;
    }
    if message.is(OBJECT_MANAGER_INTERFACE, "InterfacesAdded") {
        let Some(interfaces) = signal_array(interfaces, "{sa{sv}}") else {
            return false;
        };
        return interfaces.iter().all(|entry| {
            matches!(entry, Value::DictEntry(name, properties)
                if matches!(name.as_ref(), Value::Str(name)
                    if signal_array(properties, "{sv}")
                        .is_some_and(|properties| signal_properties(name, properties))))
        }) && interfaces.iter().any(|entry| {
            matches!(entry, Value::DictEntry(name, _)
                if matches!(name.as_ref(), Value::Str(name) if bluetooth_interface(name)))
        });
    }
    if message.is(OBJECT_MANAGER_INTERFACE, "InterfacesRemoved") {
        let Some(interfaces) = signal_array(interfaces, "s") else {
            return false;
        };
        return interfaces.iter().all(|name| matches!(name, Value::Str(_)))
            && interfaces
                .iter()
                .any(|name| matches!(name, Value::Str(name) if bluetooth_interface(name)));
    }
    false
}

fn bluetooth_owner_changed(message: &Message) -> bool {
    message.kind == MessageKind::Signal
        && message.is(BUS_INTERFACE, "NameOwnerChanged")
        && message.sender.as_deref() == Some(BUS_SERVICE)
        && message.path.as_deref() == Some(BUS_PATH)
        && matches!(message.body.as_slice(),
            [Value::Str(name), Value::Str(old), Value::Str(new)]
            if name == BLUETOOTH_SERVICE && old != new
                && (old.is_empty() || old.starts_with(':'))
                && (new.is_empty() || new.starts_with(':')))
}

fn bluetooth_object(path: &str) -> bool {
    path.starts_with("/org/bluez/")
}

fn bluetooth_interface(interface: &str) -> bool {
    matches!(
        interface,
        BLUETOOTH_ADAPTER_INTERFACE | BLUETOOTH_DEVICE_INTERFACE | BLUETOOTH_BATTERY_INTERFACE
    )
}

fn bluetooth_property(interface: &str, name: &str) -> bool {
    match interface {
        BLUETOOTH_ADAPTER_INTERFACE => name == "Powered",
        BLUETOOTH_DEVICE_INTERFACE => matches!(name, "Connected" | "Alias" | "Name"),
        BLUETOOTH_BATTERY_INTERFACE => name == "Percentage",
        _ => false,
    }
}

fn signal_array<'a>(value: &'a Value, signature: &str) -> Option<&'a [Value]> {
    match value {
        Value::Array { element, items } if element == signature => Some(items),
        _ => None,
    }
}

fn signal_properties(interface: &str, properties: &[Value]) -> bool {
    properties.iter().all(|entry| {
        let Value::DictEntry(name, value) = entry else {
            return false;
        };
        let (Value::Str(name), Value::Variant(value)) = (name.as_ref(), value.as_ref()) else {
            return false;
        };
        match (interface, name.as_str(), value.as_ref()) {
            (BLUETOOTH_ADAPTER_INTERFACE, "Powered", Value::Bool(_))
            | (BLUETOOTH_DEVICE_INTERFACE, "Connected", Value::Bool(_))
            | (BLUETOOTH_DEVICE_INTERFACE, "Alias" | "Name", Value::Str(_))
            | (BLUETOOTH_BATTERY_INTERFACE, "Percentage", Value::Byte(_)) => true,
            _ => !bluetooth_property(interface, name),
        }
    })
}

#[cfg(not(test))]
fn serve(
    mut connection: Connection,
    shared: &Mutex<Shared>,
    wake: Option<&seeddesk_wait::Wake>,
) -> Result<()> {
    for rule in [
        format!("type='signal',sender='{NETWORK_SERVICE}'"),
        format!("type='signal',sender='{BLUETOOTH_SERVICE}'"),
        format!(
            "type='signal',interface='{BUS_INTERFACE}',member='NameOwnerChanged',arg0='{NETWORK_SERVICE}'"
        ),
        format!(
            "type='signal',interface='{BUS_INTERFACE}',member='NameOwnerChanged',arg0='{BLUETOOTH_SERVICE}'"
        ),
    ] {
        connection.send(
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch")
                .with_body(vec![Value::Str(rule)])
                .without_reply(),
        )?;
    }
    let now = seeddesk_core::clock::behaviour();
    let mut network = Following::new(now);
    let mut bluetooth = Following::new(now);
    let mut pending: BTreeMap<u32, Subject> = BTreeMap::new();
    // The adapters the last Bluetooth answer named, which are what powering
    // Bluetooth on or off is asked of.
    let mut adapters: Vec<String> = Vec::new();
    loop {
        if let Some(wake) = wake {
            let _ = wake.clear();
        }
        let (wireless, bluetooth_power) = with(shared, |shared| {
            (
                shared.wireless_wanted.take(),
                shared.bluetooth_wanted.take(),
            )
        });
        if let Some(on) = wireless {
            let serial = connection.send(property_set(
                NETWORK_SERVICE,
                NETWORK_MANAGER_PATH,
                NETWORK_MANAGER_INTERFACE,
                "WirelessEnabled",
                on,
            ))?;
            pending.insert(serial, Subject::Switch(Radio::Wireless));
        }
        if let Some(on) = bluetooth_power {
            for adapter in &adapters {
                let serial = connection.send(property_set(
                    BLUETOOTH_SERVICE,
                    adapter,
                    BLUETOOTH_ADAPTER_INTERFACE,
                    "Powered",
                    on,
                ))?;
                pending.insert(serial, Subject::Switch(Radio::Bluetooth));
            }
        }
        let now = seeddesk_core::clock::behaviour();
        if network.due(now) {
            let serial = connection.send(managed_objects_call(
                NETWORK_SERVICE,
                NETWORK_OBJECT_MANAGER_PATH,
            ))?;
            pending.insert(serial, Subject::Network);
            network.asked(now);
        }
        if bluetooth.due(now) {
            let serial = connection.send(managed_objects_call(
                BLUETOOTH_SERVICE,
                BLUETOOTH_OBJECT_MANAGER_PATH,
            ))?;
            pending.insert(serial, Subject::Bluetooth);
            bluetooth.asked(now);
        }
        connection.flush()?;
        for message in connection.receive()? {
            match message.kind {
                MessageKind::MethodReturn | MessageKind::Error => {
                    let Some(subject) = message
                        .reply_serial
                        .and_then(|serial| pending.remove(&serial))
                    else {
                        continue;
                    };
                    if let Subject::Switch(radio) = subject {
                        if message.kind == MessageKind::Error {
                            eprintln!("system_status_switch_refused radio={radio:?}");
                        }
                        continue;
                    }
                    // Error replies mean the service was reached but unreadable; apply empty
                    // Objects so checked becomes true instead of staying unchecked.
                    let objects = if message.kind == MessageKind::MethodReturn {
                        Objects::from_reply(&message)
                    } else {
                        Objects::default()
                    };
                    match subject {
                        Subject::Network => {
                            network.answered();
                            let reading = network_status(&objects);
                            with(shared, |shared| shared.status.network = reading);
                        }
                        Subject::Bluetooth => {
                            bluetooth.answered();
                            adapters = objects
                                .0
                                .iter()
                                .filter(|(_, interfaces)| {
                                    interfaces.contains_key(BLUETOOTH_ADAPTER_INTERFACE)
                                })
                                .map(|(path, _)| path.clone())
                                .collect();
                            // Skip publishing if a newer signal arrived in flight, so a stale reply
                            // cannot resurrect removed devices.
                            if !bluetooth.wanted {
                                let reading = bluetooth_status(&objects);
                                with(shared, |shared| shared.observe_bluetooth(reading));
                            }
                        }
                        Subject::Switch(_) => {}
                    }
                }
                MessageKind::Signal => {
                    if with(shared, |shared| {
                        invalidate_network_owner(&message, &mut shared.status.network)
                    }) {
                        // Neither an old reading nor an outstanding reply may
                        // outlive the owner that supplied it.
                        pending.retain(|_, subject| *subject != Subject::Network);
                        network.answered();
                    }
                    if network_changed(&message) {
                        network.changed();
                    }
                    if bluetooth_changed(&message) {
                        with(shared, |shared| shared.invalidate_bluetooth_batteries());
                        if bluetooth_owner_changed(&message) {
                            with(shared, |shared| {
                                shared.observe_bluetooth(BluetoothStatus {
                                    checked: true,
                                    ..BluetoothStatus::default()
                                })
                            });
                            // The former owner's reply can no longer establish
                            // current facts, even if it was already queued.
                            pending.retain(|_, subject| *subject != Subject::Bluetooth);
                            bluetooth.answered();
                        }
                        bluetooth.changed();
                    }
                }
                MessageKind::MethodCall => {}
            }
        }
        let now = seeddesk_core::clock::behaviour();
        let mut timeout = IDLE_INTERVAL;
        for due in [network.next(now), bluetooth.next(now)]
            .into_iter()
            .flatten()
        {
            timeout = timeout.min(due.saturating_duration_since(now));
        }
        if let Some(wake) = wake {
            connection.wait_with_wake(Some(timeout), wake.as_fd());
        } else {
            connection.wait(Some(timeout));
        }
        if connection.is_closed() {
            return Err(anyhow::anyhow!("the system bus closed this connection"));
        }
    }
}

#[cfg(not(test))]
fn property_set(service: &str, path: &str, interface: &str, name: &str, value: bool) -> Message {
    Message::call(service, path, PROPERTIES_INTERFACE, "Set").with_body(vec![
        Value::Str(interface.to_owned()),
        Value::Str(name.to_owned()),
        Value::Variant(Box::new(Value::Bool(value))),
    ])
}

#[cfg(not(test))]
fn managed_objects_call(service: &str, path: &str) -> Message {
    Message::call(service, path, OBJECT_MANAGER_INTERFACE, "GetManagedObjects")
}

type Interfaces = BTreeMap<String, Value>;

/// BTreeMap (not HashMap) keeps iteration order deterministic so unchanged snapshots compare equal.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Objects(BTreeMap<String, Interfaces>);

impl Objects {
    #[must_use]
    pub fn from_reply(reply: &Message) -> Self {
        let mut objects: BTreeMap<String, Interfaces> = BTreeMap::new();
        let Some(items) = reply.body.first().and_then(Value::as_array) else {
            return Self(objects);
        };
        for item in items {
            if objects.len() >= MAX_OBJECTS {
                break;
            }
            let Value::DictEntry(path, interfaces) = item else {
                continue;
            };
            let Some(path) = path.as_str() else {
                continue;
            };
            let mut named = Interfaces::new();
            for entry in interfaces.as_array().unwrap_or_default() {
                if let Value::DictEntry(name, properties) = entry {
                    if let Some(name) = name.as_str() {
                        named.insert(name.to_owned(), properties.as_ref().clone());
                    }
                }
            }
            objects.insert(path.to_owned(), named);
        }
        Self(objects)
    }

    #[must_use]
    pub fn properties(&self, path: &str, interface: &str) -> Option<&Value> {
        self.0.get(path)?.get(interface)
    }

    fn all_with<'a>(&'a self, interface: &'a str) -> impl Iterator<Item = &'a Value> + 'a {
        self.0
            .values()
            .filter_map(move |interfaces| interfaces.get(interface))
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn of(objects: &[(&str, &[(&str, Value)])]) -> Self {
        Self(
            objects
                .iter()
                .map(|(path, interfaces)| {
                    (
                        (*path).to_owned(),
                        interfaces
                            .iter()
                            .map(|(name, properties)| ((*name).to_owned(), properties.clone()))
                            .collect(),
                    )
                })
                .collect(),
        )
    }
}

fn number(properties: &Value, key: &str) -> Option<i64> {
    properties.entry(key)?.as_i64()
}

fn flag(properties: &Value, key: &str) -> Option<bool> {
    match properties.entry(key)? {
        Value::Bool(value) => Some(*value),
        Value::Variant(inner) => match inner.as_ref() {
            Value::Bool(value) => Some(*value),
            _ => None,
        },
        _ => None,
    }
}

fn name(properties: &Value, key: &str) -> Option<String> {
    let text = properties.entry(key)?.as_str()?;
    bounded_name(text)
}

/// The name shown on one line with its hidden characters named, then bounded:
/// bounding first would let a name of invisible characters grow many times
/// over once they are named.
fn bounded_name(text: &str) -> Option<String> {
    let cleaned: String = text
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let shown = seeddesk_ui::hidden_characters::on_one_line(&cleaned);
    let bounded = seeddesk_ui::hidden_characters::shorten(&shown, MAX_STATUS_NAME_BYTES);
    (!bounded.trim().is_empty()).then(|| bounded.to_owned())
}

fn path_of(properties: &Value, key: &str) -> Option<String> {
    let path = properties.entry(key)?.as_str()?;
    (path != NO_OBJECT && !path.is_empty()).then(|| path.to_owned())
}

/// NetworkManager's own numbering of what a device is.
fn kind_of(device_type: i64) -> NetworkKind {
    match device_type {
        1 => NetworkKind::Ethernet,
        2 => NetworkKind::Wireless,
        _ => NetworkKind::Other,
    }
}

/// NetworkManager's own numbering of how far along a device is.
fn device_is_connecting(state: i64) -> bool {
    matches!(state, 40 | 50 | 60 | 70 | 80 | 90)
}

#[must_use]
pub fn network_status(objects: &Objects) -> NetworkStatus {
    let Some(manager) = objects.properties(NETWORK_MANAGER_PATH, NETWORK_MANAGER_INTERFACE) else {
        // The bus answered and NetworkManager is not on it. That is a machine
        // whose networking this desktop cannot describe, said plainly.
        return NetworkStatus {
            checked: true,
            ..NetworkStatus::default()
        };
    };
    let networking = flag(manager, "NetworkingEnabled").unwrap_or(true);
    // Require both ConnectivityCheckAvailable and ConnectivityCheckEnabled; if either is false,
    // leave internet as None instead of assuming online.
    let internet = (flag(manager, "ConnectivityCheckAvailable").unwrap_or(false)
        && flag(manager, "ConnectivityCheckEnabled").unwrap_or(false))
    .then(|| number(manager, "Connectivity").unwrap_or(0))
    .filter(|connectivity| (1..=4).contains(connectivity))
    .map(|connectivity| connectivity == 4);
    let primary = path_of(manager, "PrimaryConnection")
        .and_then(|path| objects.properties(&path, NETWORK_ACTIVE_INTERFACE).cloned());
    let connecting = objects
        .all_with(NETWORK_DEVICE_INTERFACE)
        .any(|device| device_is_connecting(number(device, "State").unwrap_or(0)));
    let mut status = NetworkStatus {
        checked: true,
        service: true,
        state: NetworkState::Disconnected,
        internet,
        wireless_off: !flag(manager, "WirelessEnabled").unwrap_or(true),
        ..NetworkStatus::default()
    };
    derive_network(manager, &mut status);
    if !networking {
        return NetworkStatus {
            state: NetworkState::Off,
            internet: None,
            ..status
        };
    }
    let Some(active) = primary else {
        status.state = if connecting {
            NetworkState::Connecting
        } else {
            NetworkState::Disconnected
        };
        // Nothing is carrying the machine, so nothing supported can be saying
        // the internet answers either.
        status.internet = None;
        return status;
    };
    // 2 is activated; everything below it is a connection on its way up.
    let activated = number(&active, "State").unwrap_or(0) >= 2;
    status.state = if activated {
        NetworkState::Connected
    } else {
        NetworkState::Connecting
    };
    if !activated {
        status.internet = None;
    }
    status.name = name(&active, "Id");
    let device = active
        .entry("Devices")
        .and_then(Value::as_array)
        .and_then(|devices| devices.first())
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(device) = device {
        if let Some(properties) = objects.properties(&device, NETWORK_DEVICE_INTERFACE) {
            status.kind = kind_of(number(properties, "DeviceType").unwrap_or(0));
        }
        if status.kind == NetworkKind::Wireless {
            status.signal = objects
                .properties(&device, NETWORK_WIRELESS_INTERFACE)
                .and_then(|wireless| path_of(wireless, "ActiveAccessPoint"))
                .and_then(|point| objects.properties(&point, NETWORK_ACCESS_POINT_INTERFACE))
                .and_then(|point| number(point, "Strength"))
                .and_then(|strength| u8::try_from(strength.clamp(0, 100)).ok());
        }
    }
    status
}

/// Derive application-facing availability from the manager snapshot without probing: NM
/// connected-local has no default route, while connected-site and connected-global do.
fn derive_network(manager: &Value, status: &mut NetworkStatus) {
    status.available = if flag(manager, "NetworkingEnabled") == Some(false) {
        Some(false)
    } else {
        match number(manager, "State") {
            Some(60 | 70) => Some(true),
            Some(10 | 20 | 30 | 40 | 50) => Some(false),
            _ => None,
        }
    };
    status.metered = match number(manager, "Metered") {
        Some(1 | 3) => Some(true),
        Some(2 | 4) => Some(false),
        _ => None,
    };
    status.connectivity = match number(manager, "Connectivity") {
        // No default route is known even when connectivity tests are off.
        Some(1) => Some(1),
        Some(value)
            if flag(manager, "ConnectivityCheckAvailable") == Some(true)
                && flag(manager, "ConnectivityCheckEnabled") == Some(true) =>
        {
            match value {
                2 => Some(3),
                3 => Some(2),
                4 => Some(4),
                _ => None,
            }
        }
        _ => None,
    };
}

pub fn invalidate_network(status: &mut NetworkStatus) {
    *status = NetworkStatus {
        checked: true,
        ..NetworkStatus::default()
    };
}

pub fn invalidate_network_owner(message: &Message, status: &mut NetworkStatus) -> bool {
    if !network_owner_changed(message) {
        return false;
    }
    invalidate_network(status);
    true
}

fn network_owner_changed(message: &Message) -> bool {
    message.kind == MessageKind::Signal
        && message.is(BUS_INTERFACE, "NameOwnerChanged")
        && message.path.as_deref() == Some(BUS_PATH)
        && message.sender.as_deref() == Some(BUS_SERVICE)
        && matches!(message.body.as_slice(),
            [Value::Str(name), Value::Str(old), Value::Str(new)]
            if name == NETWORK_SERVICE && old != new
                && (old.is_empty() || old.starts_with(':'))
                && (new.is_empty() || new.starts_with(':')))
}

/// The bus's sender matches select NM broadcasts. Classify only the NM
/// properties and objects our shared snapshot consumes; BlueZ or unrelated
/// bus owner changes must not trigger another network read.
pub fn network_changed(message: &Message) -> bool {
    if network_owner_changed(message) {
        return true;
    }
    if message.kind != MessageKind::Signal
        || !message
            .sender
            .as_deref()
            .is_some_and(|sender| sender.starts_with(':'))
    {
        return false;
    }
    let network_object = |path: &str| {
        path == NETWORK_MANAGER_PATH || path.starts_with("/org/freedesktop/NetworkManager/")
    };
    if message.is(NETWORK_MANAGER_INTERFACE, "StateChanged") {
        return message.path.as_deref() == Some(NETWORK_MANAGER_PATH)
            && matches!(message.body.as_slice(), [Value::Uint32(_)]);
    }
    if message.is(PROPERTIES_INTERFACE, "PropertiesChanged") {
        let [Value::Str(interface), changed, invalidated] = message.body.as_slice() else {
            return false;
        };
        let (Some(changed), Some(invalidated)) = (
            signal_array(changed, "{sv}"),
            signal_array(invalidated, "s"),
        ) else {
            return false;
        };
        return message.path.as_deref().is_some_and(network_object)
            && network_properties(interface, changed)
            && invalidated.iter().all(|value| matches!(value, Value::Str(_)))
            && (changed.iter().any(|entry| matches!(entry,
                Value::DictEntry(key, _) if key.as_str().is_some_and(|key| network_property(interface, key))))
                || invalidated.iter().any(|key| key.as_str().is_some_and(|key| network_property(interface, key))));
    }
    if message.path.as_deref() != Some("/org/freedesktop") {
        return false;
    }
    let [Value::ObjectPath(path), interfaces] = message.body.as_slice() else {
        return false;
    };
    if !network_object(path) {
        return false;
    }
    if message.is(OBJECT_MANAGER_INTERFACE, "InterfacesAdded") {
        return signal_array(interfaces, "{sa{sv}}").is_some_and(|interfaces| {
            interfaces.iter().all(|entry| {
                matches!(entry, Value::DictEntry(name, properties)
                    if matches!(name.as_ref(), Value::Str(_))
                        && signal_array(properties, "{sv}")
                            .is_some_and(|properties| network_properties(name.as_str().unwrap_or_default(), properties)))
            }) && interfaces.iter().any(|entry| {
                matches!(entry, Value::DictEntry(name, _)
                if name.as_str().is_some_and(network_interface))
            })
        });
    }
    message.is(OBJECT_MANAGER_INTERFACE, "InterfacesRemoved")
        && signal_array(interfaces, "s").is_some_and(|interfaces| {
            interfaces.iter().all(|name| matches!(name, Value::Str(_)))
                && interfaces
                    .iter()
                    .any(|name| name.as_str().is_some_and(network_interface))
        })
}

fn network_properties(interface: &str, properties: &[Value]) -> bool {
    properties.iter().all(|entry| {
        let Value::DictEntry(name, value) = entry else {
            return false;
        };
        let (Value::Str(name), Value::Variant(value)) = (name.as_ref(), value.as_ref()) else {
            return false;
        };
        match (interface, name.as_str(), value.as_ref()) {
            (
                NETWORK_MANAGER_INTERFACE,
                "NetworkingEnabled"
                | "WirelessEnabled"
                | "ConnectivityCheckAvailable"
                | "ConnectivityCheckEnabled",
                Value::Bool(_),
            )
            | (NETWORK_MANAGER_INTERFACE, "State" | "Connectivity" | "Metered", Value::Uint32(_))
            | (NETWORK_MANAGER_INTERFACE, "PrimaryConnection", Value::ObjectPath(_))
            | (NETWORK_DEVICE_INTERFACE, "State" | "DeviceType", Value::Uint32(_))
            | (NETWORK_WIRELESS_INTERFACE, "ActiveAccessPoint", Value::ObjectPath(_))
            | (NETWORK_ACCESS_POINT_INTERFACE, "Strength", Value::Byte(_))
            | (NETWORK_ACTIVE_INTERFACE, "State", Value::Uint32(_))
            | (NETWORK_ACTIVE_INTERFACE, "Id", Value::Str(_)) => true,
            (NETWORK_ACTIVE_INTERFACE, "Devices", Value::Array { element, items }) => {
                element == "o"
                    && items
                        .iter()
                        .all(|item| matches!(item, Value::ObjectPath(_)))
            }
            _ => !network_property(interface, name),
        }
    })
}

fn network_interface(interface: &str) -> bool {
    matches!(
        interface,
        NETWORK_MANAGER_INTERFACE
            | NETWORK_DEVICE_INTERFACE
            | NETWORK_WIRELESS_INTERFACE
            | NETWORK_ACCESS_POINT_INTERFACE
            | NETWORK_ACTIVE_INTERFACE
    )
}

fn network_property(interface: &str, name: &str) -> bool {
    match interface {
        NETWORK_MANAGER_INTERFACE => matches!(
            name,
            "State"
                | "NetworkingEnabled"
                | "WirelessEnabled"
                | "Connectivity"
                | "ConnectivityCheckAvailable"
                | "ConnectivityCheckEnabled"
                | "Metered"
                | "PrimaryConnection"
        ),
        NETWORK_DEVICE_INTERFACE => matches!(name, "State" | "DeviceType"),
        NETWORK_WIRELESS_INTERFACE => name == "ActiveAccessPoint",
        NETWORK_ACCESS_POINT_INTERFACE => name == "Strength",
        NETWORK_ACTIVE_INTERFACE => matches!(name, "State" | "Id" | "Devices"),
        _ => false,
    }
}

#[must_use]
pub fn bluetooth_status(objects: &Objects) -> BluetoothStatus {
    let adapters: Vec<&Value> = objects.all_with(BLUETOOTH_ADAPTER_INTERFACE).collect();
    if adapters.is_empty() {
        // Either BlueZ is not on the bus, or it is and this machine has no
        // radio. Both are "there is no Bluetooth here" as far as a bar is
        // concerned, and neither is a reading to draw.
        return BluetoothStatus {
            checked: true,
            service: !objects.0.is_empty(),
            ..BluetoothStatus::default()
        };
    }
    let mut connected = Vec::new();
    for (path, interfaces) in &objects.0 {
        let Some(device) = interfaces.get(BLUETOOTH_DEVICE_INTERFACE) else {
            continue;
        };
        if !bluetooth_object(path) {
            continue;
        }
        if flag(device, "Connected").unwrap_or(false) {
            let percentage = interfaces
                .get(BLUETOOTH_BATTERY_INTERFACE)
                .and_then(|battery| battery.entry("Percentage"))
                .and_then(|value| match value {
                    Value::Byte(percentage) if *percentage <= 100 => Some(*percentage),
                    _ => None,
                });
            connected.push(DeviceBattery {
                device_id: path.clone(),
                name: name(device, "Alias").or_else(|| name(device, "Name")),
                percentage,
            });
        }
    }
    BluetoothStatus {
        checked: true,
        service: true,
        adapter: true,
        powered: adapters
            .iter()
            .any(|adapter| flag(adapter, "Powered").unwrap_or(false)),
        connected: connected.len(),
        connected_name: connected.iter().find_map(|device| device.name.clone()),
        connected_devices: connected,
    }
}

#[cfg(test)]
#[path = "system_status_signal_tests.rs"]
mod signal_tests;

impl From<&NetworkStatus> for seeddesk_portal_contract::network::Snapshot {
    fn from(status: &NetworkStatus) -> Self {
        Self::from_facts(
            status.service,
            status.available,
            status.metered,
            status.connectivity,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(entries: &[(&str, Value)]) -> Value {
        Value::Array {
            element: "{sv}".to_owned(),
            items: entries
                .iter()
                .map(|(key, value)| {
                    Value::DictEntry(
                        Box::new(Value::Str((*key).to_owned())),
                        Box::new(Value::Variant(Box::new(value.clone()))),
                    )
                })
                .collect(),
        }
    }

    fn wireless_machine(connectivity: Option<(bool, bool, i64)>) -> Objects {
        let (available, enabled, reach) = connectivity.unwrap_or((false, false, 0));
        Objects::of(&[
            (
                NETWORK_MANAGER_PATH,
                &[(
                    NETWORK_MANAGER_INTERFACE,
                    options(&[
                        ("NetworkingEnabled", Value::Bool(true)),
                        ("WirelessEnabled", Value::Bool(true)),
                        ("ConnectivityCheckAvailable", Value::Bool(available)),
                        ("ConnectivityCheckEnabled", Value::Bool(enabled)),
                        ("Connectivity", Value::Uint32(reach as u32)),
                        (
                            "PrimaryConnection",
                            Value::ObjectPath(
                                "/org/freedesktop/NetworkManager/ActiveConnection/1".to_owned(),
                            ),
                        ),
                    ]),
                )],
            ),
            (
                "/org/freedesktop/NetworkManager/ActiveConnection/1",
                &[(
                    NETWORK_ACTIVE_INTERFACE,
                    options(&[
                        ("Id", Value::Str("Coffee house".to_owned())),
                        ("State", Value::Uint32(2)),
                        (
                            "Devices",
                            Value::Array {
                                element: "o".to_owned(),
                                items: vec![Value::ObjectPath(
                                    "/org/freedesktop/NetworkManager/Devices/2".to_owned(),
                                )],
                            },
                        ),
                    ]),
                )],
            ),
            (
                "/org/freedesktop/NetworkManager/Devices/2",
                &[
                    (
                        NETWORK_DEVICE_INTERFACE,
                        options(&[
                            ("DeviceType", Value::Uint32(2)),
                            ("State", Value::Uint32(100)),
                        ]),
                    ),
                    (
                        NETWORK_WIRELESS_INTERFACE,
                        options(&[(
                            "ActiveAccessPoint",
                            Value::ObjectPath(
                                "/org/freedesktop/NetworkManager/AccessPoint/9".to_owned(),
                            ),
                        )]),
                    ),
                ],
            ),
            (
                "/org/freedesktop/NetworkManager/AccessPoint/9",
                &[(
                    NETWORK_ACCESS_POINT_INTERFACE,
                    options(&[("Strength", Value::Byte(72))]),
                )],
            ),
        ])
    }

    #[test]
    fn a_wireless_connection_reads_as_its_network_and_its_strength() {
        let status = network_status(&wireless_machine(None));
        assert_eq!(status.state, NetworkState::Connected);
        assert_eq!(status.kind, NetworkKind::Wireless);
        assert_eq!(status.name.as_deref(), Some("Coffee house"));
        assert_eq!(status.signal, Some(72));
        assert!(status.service);
    }

    #[test]
    fn a_local_connection_is_never_called_internet_access_without_a_check() {
        // Checking unavailable, checking switched off, and a connectivity
        // answer of "unknown" are three different ways of not knowing, and
        // every one of them must leave the question unanswered.
        for connectivity in [(false, false, 4), (true, false, 4), (true, true, 0)] {
            let status = network_status(&wireless_machine(Some(connectivity)));
            assert_eq!(
                status.internet, None,
                "connectivity {connectivity:?} was read as an answer about the internet"
            );
            assert_eq!(status.state, NetworkState::Connected);
        }
        assert_eq!(
            network_status(&wireless_machine(Some((true, true, 4)))).internet,
            Some(true)
        );
        assert_eq!(
            network_status(&wireless_machine(Some((true, true, 2)))).internet,
            Some(false)
        );
    }

    #[test]
    fn a_machine_with_networking_switched_off_says_so_and_claims_nothing() {
        let objects = Objects::of(&[(
            NETWORK_MANAGER_PATH,
            &[(
                NETWORK_MANAGER_INTERFACE,
                options(&[
                    ("NetworkingEnabled", Value::Bool(false)),
                    ("ConnectivityCheckAvailable", Value::Bool(true)),
                    ("ConnectivityCheckEnabled", Value::Bool(true)),
                    ("Connectivity", Value::Uint32(4)),
                ]),
            )],
        )]);
        let status = network_status(&objects);
        assert_eq!(status.state, NetworkState::Off);
        assert_eq!(status.internet, None);
    }

    #[test]
    fn a_machine_bringing_a_connection_up_reads_as_connecting() {
        let objects = Objects::of(&[
            (
                NETWORK_MANAGER_PATH,
                &[(
                    NETWORK_MANAGER_INTERFACE,
                    options(&[("NetworkingEnabled", Value::Bool(true))]),
                )],
            ),
            (
                "/org/freedesktop/NetworkManager/Devices/1",
                &[(
                    NETWORK_DEVICE_INTERFACE,
                    options(&[
                        ("DeviceType", Value::Uint32(1)),
                        ("State", Value::Uint32(70)),
                    ]),
                )],
            ),
        ]);
        assert_eq!(network_status(&objects).state, NetworkState::Connecting);
    }

    #[test]
    fn a_desktop_that_reached_no_network_service_says_it_looked() {
        let status = network_status(&Objects::default());
        assert!(status.checked);
        assert!(!status.service);
        assert_eq!(status.state, NetworkState::Unknown);
        assert_eq!(status.internet, None);
    }

    #[test]
    fn an_adapter_that_is_off_is_still_an_adapter() {
        let objects = Objects::of(&[(
            "/org/bluez/hci0",
            &[(
                BLUETOOTH_ADAPTER_INTERFACE,
                options(&[("Powered", Value::Bool(false))]),
            )],
        )]);
        let status = bluetooth_status(&objects);
        assert!(status.adapter, "an adapter that is off keeps its button");
        assert!(!status.powered);
        assert_eq!(status.connected, 0);
    }

    #[test]
    fn a_connected_device_is_counted_and_named() {
        let objects = Objects::of(&[
            (
                "/org/bluez/hci0",
                &[(
                    BLUETOOTH_ADAPTER_INTERFACE,
                    options(&[("Powered", Value::Bool(true))]),
                )],
            ),
            (
                "/org/bluez/hci0/dev_AA",
                &[(
                    BLUETOOTH_DEVICE_INTERFACE,
                    options(&[
                        ("Connected", Value::Bool(true)),
                        ("Alias", Value::Str("Headphones".to_owned())),
                    ]),
                )],
            ),
            (
                "/org/bluez/hci0/dev_BB",
                &[(
                    BLUETOOTH_DEVICE_INTERFACE,
                    options(&[
                        ("Connected", Value::Bool(false)),
                        ("Alias", Value::Str("Keyboard".to_owned())),
                    ]),
                )],
            ),
        ]);
        let status = bluetooth_status(&objects);
        assert!(status.powered);
        assert_eq!(status.connected, 1);
        assert_eq!(status.connected_name.as_deref(), Some("Headphones"));
    }

    #[test]
    fn a_machine_with_no_adapter_offers_no_bluetooth() {
        let status = bluetooth_status(&Objects::default());
        assert!(status.checked);
        assert!(!status.adapter);
        assert!(!status.service);
    }

    #[test]
    fn one_object_manager_reply_reads_as_the_objects_it_describes() {
        let reply = Message::reply_to(
            &Message::call(
                BLUETOOTH_SERVICE,
                BLUETOOTH_OBJECT_MANAGER_PATH,
                OBJECT_MANAGER_INTERFACE,
                "GetManagedObjects",
            ),
            vec![Value::Array {
                element: "{oa{sa{sv}}}".to_owned(),
                items: vec![Value::DictEntry(
                    Box::new(Value::ObjectPath("/org/bluez/hci0".to_owned())),
                    Box::new(Value::Array {
                        element: "{sa{sv}}".to_owned(),
                        items: vec![Value::DictEntry(
                            Box::new(Value::Str(BLUETOOTH_ADAPTER_INTERFACE.to_owned())),
                            Box::new(options(&[("Powered", Value::Bool(true))])),
                        )],
                    }),
                )],
            }],
        );
        let objects = Objects::from_reply(&reply);
        assert!(objects
            .properties("/org/bluez/hci0", BLUETOOTH_ADAPTER_INTERFACE)
            .is_some());
        assert!(bluetooth_status(&objects).powered);
        // A reply that carries no such array at all is an empty description
        // rather than a panic.
        assert_eq!(
            Objects::from_reply(&Message::reply_to(&reply, Vec::new())),
            Objects::default()
        );
    }

    #[test]
    fn a_name_a_device_chose_is_bounded_and_stripped_of_control_characters() {
        assert_eq!(bounded_name("a\u{7}b").as_deref(), Some("ab"));
        assert_eq!(bounded_name("   ").as_deref(), None);
        assert_eq!(
            bounded_name(&"x".repeat(MAX_STATUS_NAME_BYTES * 2)).map(|name| name.chars().count()),
            Some(MAX_STATUS_NAME_BYTES)
        );
    }

    #[test]
    fn a_name_a_device_chose_is_shown_with_its_hidden_characters_named() {
        assert_eq!(
            bounded_name("Head\u{202E}phones").as_deref(),
            Some("Head\\u{202e}phones")
        );
    }

    #[test]
    fn a_name_of_hidden_characters_is_bounded_after_they_are_named() {
        let name = bounded_name(&"\u{200B}".repeat(40)).unwrap();
        assert!(name.chars().count() <= MAX_STATUS_NAME_BYTES, "{name}");
        assert!(name.ends_with("\\u{200b}"), "{name}");
        assert_eq!(name.len() % "\\u{200b}".len(), 0, "{name}");
        let (summary, _) = peripheral_battery::PeripheralBatteryNotice {
            device_id: "/org/bluez/hci0/dev_00_11_22_33_44_55".into(),
            name: Some(name),
            level: peripheral_battery::BatteryLevel::Low,
            percentage: 10,
        }
        .text();
        assert!(summary.starts_with("Battery low: “"), "{summary}");
        assert!(summary.chars().count() <= 256, "{summary}");
    }
}
