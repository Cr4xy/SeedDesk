//! Advertised UPower charge limiting, on the existing power-service bus.
//! This client never receives from or waits on the shared connection. The
//! service feeds it authenticated messages and advances its watchdog; no
//! preference, numeric threshold write, periodic poll or privileged helper.
use crate::{
    dbus::{
        Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
        PROPERTIES_INTERFACE,
    },
    desktop_protocol::{ChargeThresholdControl, PowerOutcome, PowerResult},
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

const SERVICE: &str = "org.freedesktop.UPower";
const PATH: &str = "/org/freedesktop/UPower";
const INTERFACE: &str = "org.freedesktop.UPower.Device";
const DISPLAY: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
const MAX_DEVICES: usize = 64;
const TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const CALL: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.charge_threshold_call");
static NEXT_DEVICE: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
#[path = "charge_threshold_tests.rs"]
mod tests;

/// Only the sending primitive varies in deterministic provider fixtures.
pub(super) trait Bus {
    fn send(&mut self, message: Message) -> Result<u32>;
}
impl Bus for Connection {
    fn send(&mut self, message: Message) -> Result<u32> {
        Connection::send(self, message)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Admission {
    pub active: bool,
    pub epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Facts {
    native: String,
    vendor: String,
    model: String,
    serial: String,
    present: bool,
    rechargeable: bool,
    supply: bool,
}
struct Device {
    id: String,
    revision: u64,
    facts: Option<Facts>,
    control: Option<ChargeThresholdControl>,
    dirty: bool,
}
impl Device {
    fn new() -> Self {
        Self {
            id: format!("charge:{}", NEXT_DEVICE.fetch_add(1, Ordering::Relaxed)),
            revision: 0,
            facts: None,
            control: None,
            dirty: true,
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Read {
    Observe,
    Before,
    After,
}
enum Query {
    Match,
    Owner {
        revision: u64,
    },
    Enumerate {
        revision: u64,
    },
    Device {
        path: String,
        id: String,
        revision: u64,
        purpose: Read,
    },
    Set,
}
struct Pending {
    query: Query,
    sender: String,
    deadline: Instant,
}
struct Selection {
    request: u64,
    path: String,
    id: String,
    facts: Facts,
    enabled: bool,
    epoch: u64,
    written: bool,
    resampled: bool,
}

/// One deliberate selection at a time; observation reads are coalesced per
/// device. IDs survive ordinary observations, but never removal, changed
/// identifying facts, provider replacement or a new service connection.
pub(super) struct Client {
    owner: Option<String>,
    owner_revision: u64,
    inventory_revision: u64,
    inventory_dirty: bool,
    devices: BTreeMap<String, Device>,
    pending: BTreeMap<u32, Pending>,
    selection: Option<Selection>,
    results: Vec<PowerResult>,
}

impl Client {
    pub(super) fn start(bus: &mut impl Bus, now: Instant) -> Result<Self> {
        let mut client = Self {
            owner: None,
            owner_revision: 0,
            inventory_revision: 0,
            inventory_dirty: false,
            devices: BTreeMap::new(),
            pending: BTreeMap::new(),
            selection: None,
            results: Vec::new(),
        };
        for rule in [
            format!("type='signal',sender='{BUS_SERVICE}',path='{BUS_PATH}',interface='{BUS_INTERFACE}',member='NameOwnerChanged',arg0='{SERVICE}'"),
            format!("type='signal',sender='{SERVICE}',path='{PATH}',interface='{SERVICE}'"),
            format!("type='signal',sender='{SERVICE}',path_namespace='{PATH}/devices',interface='{PROPERTIES_INTERFACE}',member='PropertiesChanged'"),
        ] {
            client.send(bus, Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch")
                .with_body(vec![Value::Str(rule)]), Query::Match, BUS_SERVICE, now)?;
        }
        Ok(client)
    }

    pub(super) fn snapshot(&self) -> Vec<ChargeThresholdControl> {
        self.devices
            .values()
            .filter_map(|d| d.control.clone())
            .collect()
    }
    /// The service already wakes for other power work. Do not allocate and
    /// clone the battery inventory again on every unchanged loop turn.
    pub(super) fn publish(&self, controls: &mut Vec<ChargeThresholdControl>) {
        if controls
            .iter()
            .ne(self.devices.values().filter_map(|d| d.control.as_ref()))
        {
            *controls = self.snapshot();
        }
    }
    pub(super) fn take_results(&mut self) -> Vec<PowerResult> {
        std::mem::take(&mut self.results)
    }
    pub(super) fn next_deadline(&self) -> Option<Instant> {
        self.pending.values().map(|p| p.deadline).min()
    }

    fn send(
        &mut self,
        bus: &mut impl Bus,
        message: Message,
        query: Query,
        sender: &str,
        now: Instant,
    ) -> Result<()> {
        let serial = bus.send(message)?;
        self.pending.insert(
            serial,
            Pending {
                query,
                sender: sender.into(),
                deadline: now + TIMEOUT,
            },
        );
        Ok(())
    }
    fn finish(&mut self, outcome: PowerOutcome) {
        if let Some(selection) = self.selection.take() {
            if selection.written && outcome != PowerOutcome::Accepted {
                // A failed reply or lost readback is not evidence that firmware
                // remained unchanged. Never retry or restore the old value.
                tracing::warn!(
                    event = "charge_threshold_unconfirmed",
                    ?outcome,
                    "the charge-limit change was not confirmed; no retry was sent"
                );
            }
            self.results.push(PowerResult {
                request: selection.request,
                outcome,
            });
        }
        self.pending.retain(|_, p| {
            !matches!(
                p.query,
                Query::Set
                    | Query::Device {
                        purpose: Read::Before | Read::After,
                        ..
                    }
            )
        });
    }
    pub(super) fn disconnected(&mut self) {
        self.finish(PowerOutcome::Failed);
        self.owner = None;
        self.devices.clear();
        self.pending.clear();
        self.inventory_dirty = false;
    }
    fn owner(&mut self, owner: Option<String>) {
        self.finish(PowerOutcome::DeviceChanged);
        self.owner = owner;
        self.owner_revision += 1;
        self.inventory_revision += 1;
        self.devices.clear();
        self.pending.retain(|_, p| matches!(p.query, Query::Match));
        self.inventory_dirty = self.owner.is_some();
    }
    fn retire(&mut self, path: &str) {
        if self.selection.as_ref().is_some_and(|s| s.path == path) {
            self.finish(PowerOutcome::DeviceChanged);
        }
        self.devices.remove(path);
        self.pending.retain(
            |_, p| !matches!(&p.query, Query::Device { path: pending, .. } if pending == path),
        );
    }
    fn invalidate(&mut self, path: &str) {
        if let Some(device) = self.devices.get_mut(path) {
            device.revision += 1;
            device.control = None;
            device.dirty = true;
        }
        self.pending.retain(|_, p| !matches!(&p.query, Query::Device { path: pending, purpose: Read::Observe, .. } if pending == path));
    }
    fn read(&mut self, bus: &mut impl Bus, path: &str, purpose: Read, now: Instant) -> Result<()> {
        let device = self
            .devices
            .get_mut(path)
            .context("charge battery disappeared")?;
        device.dirty = false;
        let query = Query::Device {
            path: path.into(),
            id: device.id.clone(),
            revision: device.revision,
            purpose,
        };
        let owner = self.owner.clone().context("UPower disappeared")?;
        self.send(
            bus,
            Message::call(&owner, path, PROPERTIES_INTERFACE, "GetAll")
                .with_body(vec![Value::Str(INTERFACE.into())]),
            query,
            &owner,
            now,
        )
    }

    /// Admission is supplied by the broker, including its active-seat epoch.
    /// The fresh pre-write GetAll revalidates facts and advertised capability;
    /// a repeated selection already at the requested value sends no mutation.
    pub(super) fn submit(
        &mut self,
        bus: &mut impl Bus,
        request: u64,
        id: &str,
        enabled: bool,
        admission: Admission,
        now: Instant,
    ) -> Result<()> {
        let device = self.devices.iter().find(|(_, d)| d.id == id);
        let refusal = if request == 0 || !admission.active || self.owner.is_none() {
            Some(PowerOutcome::Unavailable)
        } else if self.selection.is_some() {
            Some(PowerOutcome::Busy)
        } else {
            match device {
                None => Some(PowerOutcome::DeviceChanged),
                Some((_, device)) => (!device
                    .control
                    .as_ref()
                    .is_some_and(|c| c.supported && c.enabled.is_some()))
                .then_some(PowerOutcome::Unavailable),
            }
        };
        if let Some(outcome) = refusal {
            if request != 0 {
                self.results.push(PowerResult { request, outcome });
            }
            return Ok(());
        }
        let (path, device) = device.context("charge battery disappeared")?;
        let path = path.clone();
        self.selection = Some(Selection {
            request,
            path: path.clone(),
            id: id.into(),
            facts: device.facts.clone().context("missing battery facts")?,
            enabled,
            epoch: admission.epoch,
            written: false,
            resampled: false,
        });
        self.pending.retain(
            |_, p| !matches!(&p.query, Query::Device { path: pending, .. } if pending == &path),
        );
        self.invalidate(&path);
        self.read(bus, &path, Read::Before, now)
    }

    /// Called each service turn, before processing replies. Timeouts affect
    /// this optional client alone, never logind or the other power controls.
    pub(super) fn step(
        &mut self,
        bus: &mut impl Bus,
        admission: Admission,
        now: Instant,
    ) -> Result<()> {
        if self
            .selection
            .as_ref()
            .is_some_and(|s| !admission.active || s.epoch != admission.epoch)
        {
            let path = self.selection.as_ref().unwrap().path.clone();
            self.finish(PowerOutcome::Unavailable);
            self.invalidate(&path);
        }
        let expired: Vec<_> = self
            .pending
            .iter()
            .filter_map(|(serial, p)| (now >= p.deadline).then_some(*serial))
            .collect();
        for serial in expired {
            let Some(pending) = self.pending.remove(&serial) else {
                continue;
            };
            match pending.query {
                Query::Match | Query::Owner { .. } => {
                    self.disconnected();
                    return Ok(());
                }
                Query::Enumerate { .. } => {
                    self.finish(PowerOutcome::Failed);
                    self.devices.clear();
                }
                Query::Device { path, purpose, .. } => {
                    if let Some(device) = self.devices.get_mut(&path) {
                        device.control = None;
                    }
                    if purpose != Read::Observe {
                        self.finish(PowerOutcome::Failed);
                    }
                }
                Query::Set => {
                    let path = self.selection.as_ref().map(|s| s.path.clone());
                    self.finish(PowerOutcome::Failed);
                    if let Some(path) = path {
                        self.invalidate(&path);
                    }
                }
            }
        }
        if self.owner.is_none()
            || self
                .pending
                .values()
                .any(|p| matches!(p.query, Query::Match))
        {
            return Ok(());
        }
        if self.inventory_dirty
            && !self
                .pending
                .values()
                .any(|p| matches!(p.query, Query::Enumerate { .. }))
        {
            self.inventory_dirty = false;
            let owner = self.owner.clone().unwrap();
            self.send(
                bus,
                Message::call(&owner, PATH, SERVICE, "EnumerateDevices"),
                Query::Enumerate {
                    revision: self.inventory_revision,
                },
                &owner,
                now,
            )?;
        }
        let paths: Vec<_> = self
            .devices
            .iter()
            .filter_map(|(path, device)| {
                (device.dirty && !self.selection.as_ref().is_some_and(|s| s.path == *path))
                    .then_some(path.clone())
            })
            .collect();
        for path in paths {
            self.read(bus, &path, Read::Observe, now)?;
        }
        Ok(())
    }

    /// Feed decoded messages from the shared bus without consuming its socket.
    /// False leaves unrelated replies/signals for the existing service client.
    pub(super) fn message(
        &mut self,
        bus: &mut impl Bus,
        message: &Message,
        admission: Admission,
        now: Instant,
    ) -> Result<bool> {
        if message.kind == MessageKind::Signal {
            return self.signal(message);
        }
        if !matches!(message.kind, MessageKind::MethodReturn | MessageKind::Error) {
            return Ok(false);
        }
        let Some(serial) = message.reply_serial else {
            return Ok(false);
        };
        let Some(pending) = self.pending.get(&serial) else {
            return Ok(false);
        };
        if message.sender.as_deref() != Some(&pending.sender) {
            return Ok(true);
        }
        let pending = self.pending.remove(&serial).unwrap();
        match pending.query {
            Query::Match => {
                if message.kind != MessageKind::MethodReturn || !message.body.is_empty() {
                    self.disconnected();
                    return Ok(true);
                }
                if !self
                    .pending
                    .values()
                    .any(|p| matches!(p.query, Query::Match))
                {
                    self.send(
                        bus,
                        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
                            .with_body(vec![Value::Str(SERVICE.into())]),
                        Query::Owner {
                            revision: self.owner_revision,
                        },
                        BUS_SERVICE,
                        now,
                    )?;
                }
            }
            Query::Owner { revision } if revision == self.owner_revision => {
                let owner = match (message.kind, message.body.as_slice()) {
                    (MessageKind::MethodReturn, [Value::Str(owner)]) if unique_owner(owner) => {
                        Some(owner.clone())
                    }
                    _ => None,
                };
                self.owner(owner);
            }
            Query::Enumerate { revision } if revision == self.inventory_revision => {
                match enumeration(message) {
                    Ok(paths) => {
                        let removed: Vec<_> = self
                            .devices
                            .keys()
                            .filter(|p| !paths.contains(*p))
                            .cloned()
                            .collect();
                        for path in removed {
                            self.retire(&path);
                        }
                        for path in paths {
                            self.devices.entry(path).or_insert_with(Device::new);
                        }
                    }
                    Err(_) => {
                        self.finish(PowerOutcome::Failed);
                        self.devices.clear();
                    }
                }
            }
            Query::Device {
                path,
                id,
                revision,
                purpose,
            } => {
                let Some(device) = self.devices.get(&path) else {
                    return Ok(true);
                };
                if device.id != id {
                    return Ok(true);
                }
                if device.revision != revision {
                    if purpose != Read::Observe {
                        // A method may emit PropertiesChanged before its
                        // readback returns. Resynchronize once after that
                        // event, never with another mutation or an open loop.
                        if self.selection.as_ref().is_some_and(|s| !s.resampled) {
                            self.selection.as_mut().unwrap().resampled = true;
                            self.read(bus, &path, purpose, now)?;
                        } else {
                            self.finish(PowerOutcome::Failed);
                        }
                    }
                    return Ok(true);
                }
                self.observed(bus, &path, message, purpose, admission, now)?;
            }
            Query::Set => {
                let Some(selection) = self.selection.as_ref() else {
                    return Ok(true);
                };
                let path = selection.path.clone();
                if message.kind == MessageKind::MethodReturn && message.body.is_empty() {
                    self.read(bus, &path, Read::After, now)?;
                } else {
                    let outcome = match message.error_name.as_deref() {
                        Some("org.freedesktop.DBus.Error.AccessDenied") => PowerOutcome::Inhibited,
                        Some(
                            "org.freedesktop.DBus.Error.UnknownMethod"
                            | "org.freedesktop.DBus.Error.NotSupported"
                            | "org.freedesktop.DBus.Error.UnknownInterface",
                        ) => PowerOutcome::Unavailable,
                        _ => PowerOutcome::Failed,
                    };
                    self.finish(outcome);
                    self.invalidate(&path);
                }
            }
            _ => {}
        }
        Ok(true)
    }

    fn signal(&mut self, message: &Message) -> Result<bool> {
        if message.sender.as_deref() == Some(BUS_SERVICE)
            && message.path.as_deref() == Some(BUS_PATH)
            && message.is(BUS_INTERFACE, "NameOwnerChanged")
        {
            if let [Value::Str(service), Value::Str(_old), Value::Str(new)] =
                message.body.as_slice()
            {
                if service == SERVICE && (new.is_empty() || unique_owner(new)) {
                    self.owner((!new.is_empty()).then(|| new.clone()));
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if self.owner.is_none() || message.sender.as_deref() != self.owner.as_deref() {
            return Ok(false);
        }
        if message.path.as_deref() == Some(PATH)
            && (message.is(SERVICE, "DeviceAdded") || message.is(SERVICE, "DeviceRemoved"))
        {
            if let [Value::ObjectPath(path)] = message.body.as_slice() {
                if valid_path(path) && path != DISPLAY {
                    self.retire(path);
                    if message.is(SERVICE, "DeviceAdded") && self.devices.len() < MAX_DEVICES {
                        self.devices.insert(path.clone(), Device::new());
                    }
                    self.inventory_revision += 1;
                    self.inventory_dirty = true;
                }
            }
            return Ok(true);
        }
        if message.is(PROPERTIES_INTERFACE, "PropertiesChanged") {
            if let (Some(path), [Value::Str(interface), changed, Value::Array { element, items }]) =
                (message.path.as_deref(), message.body.as_slice())
            {
                if !self.devices.contains_key(path) {
                    return Ok(false);
                }
                if interface == INTERFACE
                    && element == "s"
                    && items.len() <= 128
                    && items.iter().all(|v| matches!(v, Value::Str(_)))
                    && dictionary(changed).is_ok()
                {
                    // Battery telemetry does not require a second full read.
                    let relevant = |key: &str| {
                        matches!(
                            key,
                            "NativePath"
                                | "Vendor"
                                | "Model"
                                | "Serial"
                                | "Type"
                                | "IsPresent"
                                | "IsRechargeable"
                                | "PowerSupply"
                                | "ChargeThresholdSupported"
                                | "ChargeThresholdEnabled"
                                | "ChargeStartThreshold"
                                | "ChargeEndThreshold"
                        )
                    };
                    let values = dictionary(changed)?;
                    if values.keys().any(|key| relevant(key))
                        || items.iter().any(|v| v.as_str().is_some_and(relevant))
                    {
                        self.invalidate(path);
                    }
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn observed(
        &mut self,
        bus: &mut impl Bus,
        path: &str,
        message: &Message,
        purpose: Read,
        admission: Admission,
        now: Instant,
    ) -> Result<()> {
        if message.kind == MessageKind::Error
            && message.error_name.as_deref() == Some("org.freedesktop.DBus.Error.UnknownObject")
        {
            self.retire(path);
            return Ok(());
        }
        let parsed = if message.kind == MessageKind::MethodReturn {
            parse(&message.body)
        } else {
            Err(anyhow::anyhow!("battery read refused"))
        };
        let (facts, mut control) = match parsed {
            Ok(Some(parsed)) => parsed,
            Ok(None) => {
                self.retire(path);
                let mut device = Device::new();
                device.dirty = false;
                self.devices.insert(path.into(), device);
                return Ok(());
            }
            Err(_) => {
                if let Some(device) = self.devices.get_mut(path) {
                    device.control = None;
                }
                if purpose != Read::Observe {
                    self.finish(PowerOutcome::Failed);
                }
                return Ok(());
            }
        };
        let changed = self.devices[path]
            .facts
            .as_ref()
            .is_some_and(|before| *before != facts);
        if changed {
            self.retire(path);
            self.devices.insert(path.into(), Device::new());
        }
        let device = self.devices.get_mut(path).unwrap();
        control.id.clone_from(&device.id);
        device.facts = Some(facts.clone());
        device.control = Some(control.clone());
        device.dirty = false;
        if changed || purpose == Read::Observe {
            return Ok(());
        }
        let Some(selection) = &self.selection else {
            return Ok(());
        };
        if selection.id != device.id || selection.facts != facts {
            self.finish(PowerOutcome::DeviceChanged);
        } else if !admission.active
            || admission.epoch != selection.epoch
            || !control.supported
            || control.enabled.is_none()
        {
            self.finish(PowerOutcome::Unavailable);
        } else if purpose == Read::After {
            self.finish(if control.enabled == Some(selection.enabled) {
                PowerOutcome::Accepted
            } else {
                PowerOutcome::Failed
            });
        } else if control.enabled == Some(selection.enabled) {
            self.finish(PowerOutcome::Accepted);
        } else {
            let owner = self.owner.clone().unwrap();
            let enabled = selection.enabled;
            self.selection.as_mut().unwrap().written = true;
            self.send(
                bus,
                Message::call(&owner, path, INTERFACE, "EnableChargeThreshold")
                    .with_body(vec![Value::Bool(enabled)]),
                Query::Set,
                &owner,
                now,
            )?;
        }
        Ok(())
    }
}

fn unique_owner(value: &str) -> bool {
    value.len() <= 128
        && value.strip_prefix(':').is_some_and(|v| {
            v.split_once('.').is_some_and(|(a, b)| {
                !a.is_empty()
                    && !b.is_empty()
                    && a.bytes().chain(b.bytes()).all(|c| c.is_ascii_digit())
            })
        })
}
fn valid_path(path: &str) -> bool {
    path.len() <= 256
        && path
            .strip_prefix("/org/freedesktop/UPower/devices/")
            .is_some_and(|name| {
                !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
}
fn enumeration(message: &Message) -> Result<BTreeSet<String>> {
    ensure!(
        message.kind == MessageKind::MethodReturn,
        "UPower inventory unavailable"
    );
    let [Value::Array { element, items }] = message.body.as_slice() else {
        bail!("invalid battery inventory")
    };
    ensure!(
        element == "o" && items.len() <= MAX_DEVICES,
        "invalid battery inventory"
    );
    let mut paths = BTreeSet::new();
    for item in items {
        let Value::ObjectPath(path) = item else {
            bail!("invalid battery path")
        };
        ensure!(valid_path(path), "invalid battery path");
        if path != DISPLAY {
            ensure!(paths.insert(path.clone()), "duplicate battery path");
        }
    }
    Ok(paths)
}
fn dictionary(value: &Value) -> Result<BTreeMap<&str, &Value>> {
    let Value::Array { element, items } = value else {
        bail!("invalid battery properties")
    };
    ensure!(
        element == "{sv}" && items.len() <= 128,
        "invalid battery properties"
    );
    let mut values = BTreeMap::new();
    for item in items {
        let Value::DictEntry(key, variant) = item else {
            bail!("invalid battery property")
        };
        let (Value::Str(key), Value::Variant(value)) = (key.as_ref(), variant.as_ref()) else {
            bail!("invalid battery property types")
        };
        ensure!(
            key.len() <= 128 && values.insert(key.as_str(), value.as_ref()).is_none(),
            "duplicate or oversized battery property"
        );
    }
    Ok(values)
}
fn text(values: &BTreeMap<&str, &Value>, key: &str) -> Result<String> {
    match values.get(key).copied() {
        None => Ok(String::new()),
        Some(Value::Str(value)) if value.len() <= 256 && !value.chars().any(char::is_control) => {
            Ok(value.clone())
        }
        _ => bail!("invalid battery identity"),
    }
}
fn boolean(values: &BTreeMap<&str, &Value>, key: &str) -> Result<Option<bool>> {
    match values.get(key).copied() {
        None => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        _ => bail!("invalid battery capability"),
    }
}
fn percent(values: &BTreeMap<&str, &Value>, key: &str) -> Result<Option<u8>> {
    // UPower uses G_MAXUINT for firmware-selected/unreported thresholds.
    match values.get(key).copied() {
        None | Some(Value::Uint32(u32::MAX)) => Ok(None),
        Some(Value::Uint32(value)) if *value <= 100 => Ok(Some(*value as u8)),
        _ => bail!("invalid charge threshold"),
    }
}
fn parse(body: &[Value]) -> Result<Option<(Facts, ChargeThresholdControl)>> {
    let [properties] = body else {
        bail!("invalid battery response")
    };
    let values = dictionary(properties)?;
    if !matches!(values.get("Type").copied(), Some(Value::Uint32(2))) {
        return Ok(None);
    }
    let native = text(&values, "NativePath")?;
    ensure!(!native.is_empty(), "missing native battery identity");
    let facts = Facts {
        native,
        vendor: text(&values, "Vendor")?,
        model: text(&values, "Model")?,
        serial: text(&values, "Serial")?,
        present: boolean(&values, "IsPresent")? == Some(true),
        rechargeable: boolean(&values, "IsRechargeable")? == Some(true),
        supply: boolean(&values, "PowerSupply")? == Some(true),
    };
    let control = ChargeThresholdControl {
        id: String::new(),
        name: if facts.model.is_empty() {
            facts.native.clone()
        } else {
            facts.model.clone()
        },
        supported: facts.present
            && facts.rechargeable
            && boolean(&values, "ChargeThresholdSupported")? == Some(true),
        enabled: boolean(&values, "ChargeThresholdEnabled")?,
        start: percent(&values, "ChargeStartThreshold")?,
        end: percent(&values, "ChargeEndThreshold")?,
    };
    Ok(Some((facts, control)))
}
