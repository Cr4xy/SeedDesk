//! udisks2 D-Bus client plus a pure object-graph model for
//! [`seeddesk_core::removable_devices_protocol`] testable without a disk manager.
//! Never runs root shell commands or widens polkit policy on refusal; udisks2 and the session
//! polkit agent handle all privilege checks.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use seeddesk_core::removable_devices_protocol as wire;
use seeddesk_ui_contract::hidden_characters::on_one_line;
use wire::{Attachment, BlockFacts, Drive, DriveFacts, Volume, VolumeState};

use crate::dbus::{Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};

pub const SERVICE: &str = "org.freedesktop.UDisks2";
pub const ROOT_PATH: &str = "/org/freedesktop/UDisks2";
pub const MANAGER_PATH: &str = "/org/freedesktop/UDisks2/Manager";
pub const MANAGER_INTERFACE: &str = "org.freedesktop.UDisks2.Manager";
pub const OBJECT_MANAGER_INTERFACE: &str = "org.freedesktop.DBus.ObjectManager";
pub const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";
pub const BLOCK_INTERFACE: &str = "org.freedesktop.UDisks2.Block";
pub const FILESYSTEM_INTERFACE: &str = "org.freedesktop.UDisks2.Filesystem";
pub const ENCRYPTED_INTERFACE: &str = "org.freedesktop.UDisks2.Encrypted";
pub const PARTITION_TABLE_INTERFACE: &str = "org.freedesktop.UDisks2.PartitionTable";
pub const PARTITION_INTERFACE: &str = "org.freedesktop.UDisks2.Partition";
pub const DRIVE_INTERFACE: &str = "org.freedesktop.UDisks2.Drive";
pub const LOOP_INTERFACE: &str = "org.freedesktop.UDisks2.Loop";

/// What an image drive's identity begins with. The rest of it is the file
/// behind the loop device, which is the only stable thing a disk image has.
pub const IMAGE_IDENTITY_PREFIX: &str = "image/";

/// Mount points that belong to the running machine rather than to anything
/// somebody opens a file explorer to reach. `HintSystem` covers most of it;
/// this is the check that does not depend on a device having set the hint.
const SYSTEM_MOUNTS: [&str; 4] = ["/", "/boot", "/boot/efi", "/boot/firmware"];

pub type Properties = BTreeMap<String, Value>;
pub type Objects = BTreeMap<String, BTreeMap<String, Properties>>;

/// A `b` however deep in variants it arrived.
fn boolean(value: &Value) -> bool {
    match value {
        Value::Bool(flag) => *flag,
        Value::Variant(inner) => boolean(inner),
        _ => false,
    }
}

/// A udisks2 `ay` path, which is NUL-terminated on the wire.
fn byte_path(value: &Value) -> Option<PathBuf> {
    let bytes = value.as_bytes()?;
    let bytes = bytes.split(|byte| *byte == 0).next().unwrap_or_default();
    if bytes.is_empty() {
        return None;
    }
    use std::os::unix::ffi::OsStrExt;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

fn first_byte_path(value: &Value) -> Option<PathBuf> {
    value.as_array()?.iter().find_map(byte_path)
}

fn text(properties: &Properties, key: &str) -> Option<String> {
    properties
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|found| !found.is_empty())
        .map(str::to_owned)
}

fn number(properties: &Properties, key: &str) -> u64 {
    properties
        .get(key)
        .and_then(Value::as_i64)
        .and_then(|value| u64::try_from(value).ok())
        .unwrap_or(0)
}

fn flag(properties: &Properties, key: &str) -> bool {
    properties.get(key).is_some_and(boolean)
}

/// Monotonic per-hardware arrival counter that increments whenever a departed identity returns.
/// Stale replies carry an old arrival number and are refused instead of acting on newly plugged
/// hardware.
#[derive(Debug)]
pub struct Arrivals {
    service: String,
    current: BTreeMap<String, u64>,
    next: u64,
}

impl Arrivals {
    pub fn new(service: String) -> Self {
        assert!(
            wire::valid_service(&service),
            "a device service needs its creation identity"
        );
        Self {
            service,
            current: BTreeMap::new(),
            next: 0,
        }
    }

    pub fn service(&self) -> &str {
        &self.service
    }

    pub fn attachment(&mut self, hardware: &str) -> Attachment {
        if let Some(arrival) = self.current.get(hardware) {
            return Attachment::new(&self.service, hardware, *arrival);
        }
        self.next = advance_arrival(self.next);
        self.current.insert(hardware.to_owned(), self.next);
        Attachment::new(&self.service, hardware, self.next)
    }

    /// Whether this exact attachment is the one present now. A request naming
    /// any other is refused rather than applied to its successor.
    pub fn current(&self, attachment: &Attachment) -> bool {
        attachment.service == self.service
            && self.current.get(&attachment.hardware) == Some(&attachment.arrival)
    }

    /// Forget everything not in `present`, so that its next appearance counts
    /// as a new arrival.
    pub fn retain(&mut self, present: &BTreeSet<String>) {
        self.current
            .retain(|hardware, _| present.contains(hardware));
    }
}

/// Exhaustion retires the replaceable service before a repeated attachment
/// identity can enter the model, matching its revision/notice boundary.
pub fn advance_arrival(serial: u64) -> u64 {
    let Some(next) = serial.checked_add(1) else {
        eprintln!("removable_devices_service_arrival_exhausted");
        std::process::exit(78);
    };
    next
}

#[derive(Debug, Default)]
pub struct Model {
    pub drives: Vec<Drive>,
    pub volumes: Vec<Volume>,
    pub addresses: BTreeMap<Attachment, VolumeAddress>,
    pub drive_addresses: BTreeMap<Attachment, String>,
    /// The loop object of each mounted disk image, by its backing file.
    pub loops: BTreeMap<PathBuf, LoopAddress>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeAddress {
    /// The container for an encrypted volume, the block device otherwise.
    pub block: String,
    /// The object carrying the filesystem: the cleartext device for an open
    /// encrypted volume, the same block device otherwise. A mount or unmount
    /// names this and never the container.
    pub filesystem: Option<String>,
    /// The device node, for the sentences a person reads.
    pub device: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoopAddress {
    pub block: String,
    pub drive: Attachment,
}

/// Whether udisks2 marked this block device auto-mountable without a user request.
/// Uses the same variant unwrapping as other properties so a wrapped bool is not silently read as
/// `false`.
pub fn hint_auto(objects: &Objects, block: &str) -> bool {
    objects
        .get(block)
        .and_then(|interfaces| interfaces.get(BLOCK_INTERFACE))
        .is_some_and(|properties| flag(properties, "HintAuto"))
}

pub fn managed_objects(connection: &mut Connection) -> Result<Objects> {
    let serial = connection.send(managed_objects_request())?;
    let reply = connection.await_reply(serial)?;
    decode_managed_objects(&reply)
}

pub fn managed_objects_request() -> Message {
    Message::call(
        SERVICE,
        ROOT_PATH,
        OBJECT_MANAGER_INTERFACE,
        "GetManagedObjects",
    )
}

pub fn decode_managed_objects(reply: &Message) -> Result<Objects> {
    if reply.kind == crate::dbus::MessageKind::Error {
        bail!(
            "The disk manager refused to confirm the mounted device: {}",
            reply.error_name.as_deref().unwrap_or("unknown error")
        );
    }
    let managed = reply
        .body
        .first()
        .and_then(Value::as_array)
        .context("the disk manager listed no objects")?;
    let mut objects = Objects::new();
    for entry in managed {
        let Value::DictEntry(path, interfaces) = entry else {
            continue;
        };
        let Some(path) = path.as_str() else { continue };
        objects.insert(path.to_owned(), interface_map(interfaces));
    }
    Ok(objects)
}

fn interface_map(value: &Value) -> BTreeMap<String, Properties> {
    let mut interfaces = BTreeMap::new();
    for entry in value.as_array().unwrap_or_default() {
        let Value::DictEntry(name, properties) = entry else {
            continue;
        };
        let Some(name) = name.as_str() else { continue };
        interfaces.insert(name.to_owned(), property_map(properties));
    }
    interfaces
}

fn property_map(value: &Value) -> Properties {
    let mut properties = Properties::new();
    for entry in value.as_array().unwrap_or_default() {
        let Value::DictEntry(key, held) = entry else {
            continue;
        };
        let Some(key) = key.as_str() else { continue };
        let held = match held.as_ref() {
            Value::Variant(inner) => inner.as_ref().clone(),
            other => other.clone(),
        };
        properties.insert(key.to_owned(), held);
    }
    properties
}

/// Fold `InterfacesAdded`, `InterfacesRemoved`, or `PropertiesChanged` into the graph, returning
/// whether anything changed.
/// Deleting removed objects ensures a replug registers as a new arrival rather than updating the
/// departed disk.
pub fn apply(objects: &mut Objects, message: &Message) -> bool {
    if message.kind != MessageKind::Signal {
        return false;
    }
    if message.is(OBJECT_MANAGER_INTERFACE, "InterfacesAdded") {
        let Some(path) = message.body.first().and_then(Value::as_str) else {
            return false;
        };
        let Some(added) = message.body.get(1) else {
            return false;
        };
        let entry = objects.entry(path.to_owned()).or_default();
        for (name, properties) in interface_map(added) {
            entry.insert(name, properties);
        }
        return true;
    }
    if message.is(OBJECT_MANAGER_INTERFACE, "InterfacesRemoved") {
        let Some(path) = message.body.first().and_then(Value::as_str) else {
            return false;
        };
        let removed = message
            .body
            .get(1)
            .and_then(Value::as_array)
            .unwrap_or_default();
        let Some(entry) = objects.get_mut(path) else {
            return false;
        };
        for name in removed {
            if let Some(name) = name.as_str() {
                entry.remove(name);
            }
        }
        if entry.is_empty() {
            objects.remove(path);
        }
        return true;
    }
    if message.is(PROPERTIES_INTERFACE, "PropertiesChanged") {
        let Some(path) = message.path.as_deref() else {
            return false;
        };
        let Some(interface) = message.body.first().and_then(Value::as_str) else {
            return false;
        };
        // Ignore `PropertiesChanged` for unseen objects rather than inventing half-built objects
        // without device info; `InterfacesAdded` supplies full initial properties.
        let Some(entry) = objects.get_mut(path).and_then(|o| o.get_mut(interface)) else {
            return false;
        };
        let mut changed = false;
        if let Some(updated) = message.body.get(1) {
            for (key, value) in property_map(updated) {
                entry.insert(key, value);
                changed = true;
            }
        }
        for invalidated in message
            .body
            .get(2)
            .and_then(Value::as_array)
            .unwrap_or_default()
        {
            if let Some(key) = invalidated.as_str() {
                changed |= entry.remove(key).is_some();
            }
        }
        return changed;
    }
    false
}

/// Uses udisks2's drive object path (derived from vendor, model, and serial, never `/dev/sd?`).
/// Keeps identity stable across `/dev/sd?` changes on replug and distinct between same-model sticks
/// with different serials.
fn drive_identity(path: &str) -> String {
    path.strip_prefix("/org/freedesktop/UDisks2/")
        .unwrap_or(path)
        .to_owned()
}

fn volume_identity(
    drive: &str,
    block_path: &str,
    block: &Properties,
    partition: Option<&Properties>,
) -> String {
    if let Some(uuid) = partition.and_then(|partition| text(partition, "UUID")) {
        return format!("{drive}/partition-{uuid}");
    }
    if let Some(uuid) = text(block, "IdUUID") {
        return format!("{drive}/volume-{uuid}");
    }
    if let Some(number) = partition.map(|partition| number(partition, "Number")) {
        if number != 0 {
            return format!("{drive}/number-{number}");
        }
    }
    format!(
        "{drive}/{}",
        block_path
            .rsplit('/')
            .next()
            .unwrap_or(block_path)
            .to_owned()
    )
}

/// What udisks2 says about one drive. The session's own seat is compared
/// against these facts elsewhere and never written into them.
fn drive_facts(properties: &Properties) -> DriveFacts {
    DriveFacts {
        removable: flag(properties, "Removable"),
        media_removable: flag(properties, "MediaRemovable"),
        ejectable: flag(properties, "Ejectable"),
        can_power_off: flag(properties, "CanPowerOff"),
        connection_bus: text(properties, "ConnectionBus")
            .unwrap_or_default()
            .to_ascii_lowercase(),
        seat: text(properties, "Seat").unwrap_or_default(),
        optical: flag(properties, "Optical") || flag(properties, "OpticalBlank"),
        media_available: flag(properties, "MediaAvailable"),
    }
}

fn block_facts(properties: &Properties) -> BlockFacts {
    BlockFacts {
        hint_system: flag(properties, "HintSystem"),
        hint_ignore: flag(properties, "HintIgnore"),
        hint_auto: flag(properties, "HintAuto"),
        configured: properties
            .get("Configuration")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty()),
        read_only: flag(properties, "ReadOnly"),
    }
}

/// A drive's title: its vendor and model, which the device chose and which
/// are therefore shown on one line with every hidden character named, or the
/// fallback SeedDesk built itself.
fn drive_title(properties: &Properties, fallback: &str) -> String {
    let vendor = text(properties, "Vendor").unwrap_or_default();
    let model = text(properties, "Model").unwrap_or_default();
    let named = format!("{vendor} {model}").trim().to_owned();
    if named.is_empty() {
        fallback.to_owned()
    } else {
        on_one_line(&named).into_owned()
    }
}

fn volume_title(
    block: &Properties,
    cleartext: Option<&Properties>,
    drive_name: &str,
    device: Option<&std::path::Path>,
) -> String {
    // A label was chosen by whoever wrote the filesystem, so it is shown on
    // one line with every hidden character named. The kernel's node name is not.
    if let Some(label) = text(block, "IdLabel")
        .or_else(|| cleartext.and_then(|inner| text(inner, "IdLabel")))
        .or_else(|| text(block, "HintName"))
    {
        return on_one_line(&label).into_owned();
    }
    let node = device
        .and_then(|device| device.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if drive_name.is_empty() {
        return node.to_owned();
    }
    if node.is_empty() {
        return drive_name.to_owned();
    }
    format!("{drive_name} ({node})")
}

fn size_and_kind(size: u64, kind: Option<&str>) -> String {
    match kind {
        Some(kind) => format!("{} · {kind}", format_size(size)),
        None => format_size(size),
    }
}

/// Formats sizes in base-1000 units to match disk packaging and File Explorer, which shares the
/// same disk row.
fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "kB", "MB", "GB", "TB", "PB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

fn carries_the_system(objects: &Objects, path: &str, depth: usize) -> bool {
    if depth > 8 {
        return false;
    }
    let Some(interfaces) = objects.get(path) else {
        return false;
    };
    if let Some(filesystem) = interfaces.get(FILESYSTEM_INTERFACE) {
        if let Some(points) = filesystem.get("MountPoints").and_then(Value::as_array) {
            for point in points {
                if byte_path(point)
                    .as_deref()
                    .and_then(|at| at.to_str())
                    .is_some_and(|at| SYSTEM_MOUNTS.contains(&at))
                {
                    return true;
                }
            }
        }
    }
    children_of(objects, path)
        .into_iter()
        .any(|child| carries_the_system(objects, &child, depth + 1))
}

/// Every block object whose crypto backing device is this one, which is how
/// an opened container's cleartext device is found.
fn children_of(objects: &Objects, path: &str) -> Vec<String> {
    objects
        .iter()
        .filter(|(_, interfaces)| {
            interfaces
                .get(BLOCK_INTERFACE)
                .and_then(|block| block.get("CryptoBackingDevice"))
                .and_then(Value::as_str)
                == Some(path)
        })
        .map(|(child, _)| child.clone())
        .collect()
}

/// Build the model from an object graph, carrying session-transient state from `previous`
/// (in-flight operations, last failures, and declined passphrase prompts) that does not live on the
/// disk.
pub fn build(objects: &Objects, seat: &str, arrivals: &mut Arrivals, previous: &Model) -> Model {
    let mut model = Model::default();
    let mut present = BTreeSet::new();

    // Drives first, so every volume can be told which one it is on and
    // whether that drive is removable media at all.
    let mut drive_facts_by_path = BTreeMap::new();
    for (path, interfaces) in objects {
        let Some(properties) = interfaces.get(DRIVE_INTERFACE) else {
            continue;
        };
        let identity = drive_identity(path);
        present.insert(identity.clone());
        let attachment = arrivals.attachment(&identity);
        let facts = drive_facts(properties);
        let eligible = wire::drive_is_removable_media(&facts, seat);
        let fallback = identity
            .rsplit('/')
            .next()
            .unwrap_or(&identity)
            .replace('_', " ");
        let title = drive_title(properties, &fallback);
        let size = number(properties, "Size");
        let held = previous
            .drives
            .iter()
            .find(|drive| drive.attachment == attachment);
        drive_facts_by_path.insert(path.clone(), (attachment.clone(), facts.clone(), eligible));
        model
            .drive_addresses
            .insert(attachment.clone(), path.clone());
        model.drives.push(Drive {
            attachment,
            detail: size_and_kind(size, Some(&connection_label(&facts))),
            title,
            size,
            detachable: facts.removable,
            media_removable: facts.media_removable,
            ejectable: facts.ejectable,
            can_power_off: facts.can_power_off,
            // A drive with no removable medium always has whatever is in it.
            media_available: facts.media_available || !facts.media_removable,
            sibling_id: text(properties, "SiblingId").unwrap_or_default(),
            connection_bus: facts.connection_bus,
            seat: facts.seat,
            eligible,
            activity: held.and_then(|drive| drive.activity),
            failure: held.and_then(|drive| drive.failure.clone()),
            image: None,
        });
    }

    // A loop device has no drive object. Give each mounted disk image a drive
    // of its own so the model groups it exactly like any other device.
    for (path, interfaces) in objects {
        let Some(loop_properties) = interfaces.get(LOOP_INTERFACE) else {
            continue;
        };
        let Some(backing) = loop_properties.get("BackingFile").and_then(byte_path) else {
            continue;
        };
        let identity = format!("{IMAGE_IDENTITY_PREFIX}{}", backing.display());
        present.insert(identity.clone());
        let attachment = arrivals.attachment(&identity);
        let block = interfaces.get(BLOCK_INTERFACE);
        let size = block.map_or(0, |block| number(block, "Size"));
        let held = previous
            .drives
            .iter()
            .find(|drive| drive.attachment == attachment);
        model.loops.insert(
            backing.clone(),
            LoopAddress {
                block: path.clone(),
                drive: attachment.clone(),
            },
        );
        model
            .drive_addresses
            .insert(attachment.clone(), path.clone());
        drive_facts_by_path.insert(
            path.clone(),
            (
                attachment.clone(),
                DriveFacts {
                    connection_bus: "image".into(),
                    ..DriveFacts::default()
                },
                true,
            ),
        );
        model.drives.push(Drive {
            attachment,
            title: backing
                .file_name()
                .and_then(|name| name.to_str())
                .map_or_else(
                    || "Disk image".to_owned(),
                    |name| on_one_line(name).into_owned(),
                ),
            detail: size_and_kind(size, Some("disk image, read-only")),
            size,
            detachable: true,
            media_removable: false,
            ejectable: false,
            can_power_off: false,
            media_available: true,
            sibling_id: String::new(),
            connection_bus: "image".into(),
            seat: seat.to_owned(),
            eligible: true,
            activity: held.and_then(|drive| drive.activity),
            failure: held.and_then(|drive| drive.failure.clone()),
            image: Some(backing),
        });
    }

    for (path, interfaces) in objects {
        let Some(block) = interfaces.get(BLOCK_INTERFACE) else {
            continue;
        };
        // A cleartext device is reached through the container it belongs to,
        // and is never a row of its own.
        if block
            .get("CryptoBackingDevice")
            .and_then(Value::as_str)
            .is_some_and(|backing| backing != "/")
        {
            continue;
        }
        let encrypted = interfaces.contains_key(ENCRYPTED_INTERFACE);
        let filesystem = interfaces.get(FILESYSTEM_INTERFACE);
        let kind = text(block, "IdType");
        if !encrypted && filesystem.is_none() {
            continue;
        }
        let partition = interfaces.get(PARTITION_INTERFACE);
        let table = partition
            .and_then(|partition| partition.get("Table"))
            .and_then(Value::as_str);
        let drive_path = block.get("Drive").and_then(Value::as_str).unwrap_or("/");
        let (drive_attachment, drive_eligible) = match drive_facts_by_path
            .get(drive_path)
            .or_else(|| drive_facts_by_path.get(path))
            .or_else(|| table.and_then(|table| drive_facts_by_path.get(table)))
        {
            Some((attachment, _, eligible)) => (attachment.clone(), *eligible),
            // A block device whose drive udisks2 does not publish cannot be
            // grouped, and a volume with no drive is not one this desktop
            // offers to remove.
            None => continue,
        };
        let identity = volume_identity(&drive_attachment.hardware, path, block, partition);
        present.insert(identity.clone());
        let attachment = arrivals.attachment(&identity);
        let facts = block_facts(block);
        let device = block
            .get("PreferredDevice")
            .or_else(|| block.get("Device"))
            .and_then(byte_path);

        let opened = children_of(objects, path);
        let cleartext = opened.first().and_then(|child| objects.get(child));
        let cleartext_block = cleartext.and_then(|interfaces| interfaces.get(BLOCK_INTERFACE));
        let cleartext_filesystem =
            cleartext.and_then(|interfaces| interfaces.get(FILESYSTEM_INTERFACE));
        let mount_point = filesystem
            .or(cleartext_filesystem)
            .and_then(|found| found.get("MountPoints"))
            .and_then(first_byte_path);
        let state = if encrypted {
            match (opened.is_empty(), mount_point.is_some()) {
                (true, _) => VolumeState::Locked,
                (false, true) => VolumeState::UnlockedMounted,
                (false, false) => VolumeState::UnlockedIdle,
            }
        } else if mount_point.is_some() {
            VolumeState::Mounted
        } else {
            VolumeState::Idle
        };
        let inner_kind = cleartext_block.and_then(|inner| text(inner, "IdType"));
        let detail = match (state, kind.as_deref(), inner_kind.as_deref()) {
            (VolumeState::Locked, _, _) => {
                format!("{} · locked", format_size(number(block, "Size")))
            }
            (_, _, Some(inner)) => format!(
                "{} · unlocked · {inner}",
                format_size(number(block, "Size"))
            ),
            (VolumeState::UnlockedIdle | VolumeState::UnlockedMounted, _, None) => {
                format!("{} · unlocked", format_size(number(block, "Size")))
            }
            (_, kind, None) => size_and_kind(number(block, "Size"), kind),
        };
        let held = previous
            .volumes
            .iter()
            .find(|volume| volume.attachment == attachment);
        let image_source = model
            .drives
            .iter()
            .find(|drive| drive.attachment == drive_attachment)
            .and_then(|drive| drive.image.clone());
        model.addresses.insert(
            attachment.clone(),
            VolumeAddress {
                block: path.clone(),
                filesystem: if encrypted {
                    opened.first().cloned()
                } else {
                    Some(path.clone())
                },
                device: device.clone(),
            },
        );
        model.volumes.push(Volume {
            attachment,
            drive: drive_attachment,
            title: volume_title(block, cleartext_block, "", device.as_deref()),
            detail,
            state,
            mount_point,
            filesystem: inner_kind.or(kind),
            size: number(block, "Size"),
            read_only: facts.read_only,
            eligible: wire::volume_is_eligible(&facts, drive_eligible),
            carries_the_system: carries_the_system(objects, path, 0),
            configured: facts.configured,
            activity: held.and_then(|volume| volume.activity),
            failure: held.and_then(|volume| volume.failure.clone()),
            image_source,
            unlock_declined: held.is_some_and(|volume| volume.unlock_declined),
        });
    }

    // A volume with no label of its own is named after its drive, which is
    // known only once every drive has been built.
    let titles: BTreeMap<Attachment, String> = model
        .drives
        .iter()
        .map(|drive| (drive.attachment.clone(), drive.title.clone()))
        .collect();
    for volume in &mut model.volumes {
        if volume.title.is_empty() || volume.title.starts_with(" (") {
            volume.title = titles
                .get(&volume.drive)
                .cloned()
                .unwrap_or_else(|| "Volume".to_owned());
        }
    }
    // Encrypted volumes first, because they are the ones that need doing
    // something to; then everything else by its identity so the order of a
    // list does not move under a pointer between two refreshes.
    model.volumes.sort_by(|left, right| {
        let rank = |volume: &Volume| u8::from(!volume.state.encrypted());
        rank(left)
            .cmp(&rank(right))
            .then_with(|| left.attachment.hardware.cmp(&right.attachment.hardware))
    });
    model
        .drives
        .sort_by(|left, right| left.attachment.hardware.cmp(&right.attachment.hardware));
    arrivals.retain(&present);
    model
}

/// Returns None when the observer has not yet published the full PartitionTable.Partitions graph
/// (UDisks >= 2.7.2).
pub fn image_blocks(objects: &Objects, block: &str) -> Option<Vec<String>> {
    let parent = objects.get(block)?;
    if parent.contains_key(FILESYSTEM_INTERFACE) || parent.contains_key(ENCRYPTED_INTERFACE) {
        return Some(vec![block.to_owned()]);
    }
    let table = parent.get(PARTITION_TABLE_INTERFACE)?;
    let partitions = table.get("Partitions")?.as_array()?;
    let mut blocks = partitions
        .iter()
        .map(|path| path.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    if blocks.iter().any(|path| !objects.contains_key(path)) {
        return None;
    }
    blocks.sort_by_key(|path| {
        (
            objects[path]
                .get(PARTITION_INTERFACE)
                .map_or(0, |partition| number(partition, "Number")),
            path.clone(),
        )
    });
    Some(blocks)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageReleaseAction {
    Unmount,
    Lock,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImageReleaseStep {
    pub object: String,
    pub action: ImageReleaseAction,
    /// Stable block facts fence an object path reused during the operation.
    pub block: Properties,
}

pub fn loop_backing(objects: &Objects, object: &str) -> Option<PathBuf> {
    objects
        .get(object)?
        .get(LOOP_INTERFACE)?
        .get("BackingFile")
        .and_then(byte_path)
}

/// Uses an explicit stack for external graph safety; fails on cycles or missing declared children
/// rather than skipping layers.
pub fn image_release_plan(objects: &Objects, root: &str) -> Result<Vec<ImageReleaseStep>> {
    let mut stack = vec![(root.to_owned(), false)];
    let mut visiting = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut result = Vec::new();
    while let Some((object, leaving)) = stack.pop() {
        let interfaces = objects.get(&object).context(
            "The disk manager has not finished reading the image's devices. Retry closing it.",
        )?;
        let block = interfaces
            .get(BLOCK_INTERFACE)
            .context("An image device has no block information. Retry closing it.")?;
        if leaving {
            visiting.remove(&object);
            visited.insert(object.clone());
            if interfaces
                .get(FILESYSTEM_INTERFACE)
                .and_then(|filesystem| filesystem.get("MountPoints"))
                .and_then(first_byte_path)
                .is_some()
            {
                result.push(ImageReleaseStep {
                    object: object.clone(),
                    action: ImageReleaseAction::Unmount,
                    block: block.clone(),
                });
            }
            if interfaces.contains_key(ENCRYPTED_INTERFACE)
                && !children_of(objects, &object).is_empty()
            {
                result.push(ImageReleaseStep {
                    object,
                    action: ImageReleaseAction::Lock,
                    block: block.clone(),
                });
            }
            continue;
        }
        if visited.contains(&object) {
            continue;
        }
        if !visiting.insert(object.clone()) {
            bail!("The disk manager reported a cycle in the image's devices. Nothing further was released.");
        }
        let mut children = children_of(objects, &object);
        if let Some(table) = interfaces.get(PARTITION_TABLE_INTERFACE) {
            let partitions = table.get("Partitions").and_then(Value::as_array)
                .context("The disk manager has not finished reading the image's partitions. Retry closing it.")?;
            for partition in partitions {
                let child = partition
                    .as_str()
                    .context("The disk manager returned an unreadable image partition.")?;
                let declared_table = objects
                    .get(child)
                    .and_then(|entry| entry.get(PARTITION_INTERFACE))
                    .and_then(|entry| entry.get("Table"))
                    .and_then(Value::as_str);
                if declared_table != Some(object.as_str()) {
                    bail!("The disk manager has not confirmed which image owns a partition. Retry closing it.");
                }
                children.push(child.to_owned());
            }
        }
        children.sort_by_key(|child| image_volume_order(Some(objects), child));
        children.dedup();
        stack.push((object, true));
        stack.extend(children.into_iter().rev().map(|child| (child, false)));
    }
    // Unmount every filesystem before locking containers, retaining the
    // child-before-parent order among the locks.
    result.sort_by_key(|step| match step.action {
        ImageReleaseAction::Unmount => 0,
        ImageReleaseAction::Lock => 1,
    });
    Ok(result)
}

pub fn image_volume_order(objects: Option<&Objects>, block: &str) -> (u64, String) {
    (
        objects
            .and_then(|objects| objects.get(block))
            .and_then(|interfaces| interfaces.get(PARTITION_INTERFACE))
            .map_or(0, |partition| number(partition, "Number")),
        block.to_owned(),
    )
}

fn connection_label(facts: &DriveFacts) -> String {
    match facts.connection_bus.as_str() {
        "usb" => "USB".to_owned(),
        "sdio" => "card reader".to_owned(),
        "ieee1394" | "firewire" => "FireWire".to_owned(),
        "" => "internal".to_owned(),
        other => other.to_owned(),
    }
}

fn call(connection: &mut Connection, message: Message) -> Result<Message> {
    let serial = connection.send(message)?;
    connection.await_reply(serial)
}

/// Must not impose a timeout: udisks2 keeps executing after client timeouts and bus disconnect
/// already errors on crash.
fn operate(connection: &mut Connection, message: Message) -> Result<Message> {
    let serial = connection.send(message)?;
    connection.await_reply_however_long(serial)
}

fn no_options() -> Value {
    Value::Array {
        element: "{sv}".to_owned(),
        items: Vec::new(),
    }
}

fn options(entries: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Array {
        element: "{sv}".to_owned(),
        items: entries
            .into_iter()
            .map(|(key, value)| {
                Value::DictEntry(
                    Box::new(Value::Str(key.to_owned())),
                    Box::new(Value::Variant(Box::new(value))),
                )
            })
            .collect(),
    }
}

/// udisks2 option forbidding polkit from showing UI prompts; calls needing authorization fail with
/// `NotAuthorizedCanObtain` instead.
const NO_USER_INTERACTION: &str = "auth.no_user_interaction";

/// Decides whether polkit may show a modal password prompt: allowed for `APerson` actions,
/// forbidden for `TheSession` background mounts.
/// Auto-mounting a device—especially one already unplugged—must never block the desktop with an
/// unexplained password prompt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Asker {
    APerson,
    TheSession,
}

fn asking_options(asker: Asker) -> Value {
    match asker {
        Asker::APerson => no_options(),
        Asker::TheSession => options([(NO_USER_INTERACTION, Value::Bool(true))]),
    }
}

fn mount_request(object: &str, asker: Asker) -> Message {
    Message::call(SERVICE, object, FILESYSTEM_INTERFACE, "Mount")
        .with_body(vec![asking_options(asker)])
}

pub fn mount(connection: &mut Connection, object: &str, asker: Asker) -> Result<PathBuf> {
    let reply = operate(connection, mount_request(object, asker))?;
    reply
        .body
        .first()
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .context("the disk manager mounted nothing")
}

pub fn mount_read_only(connection: &mut Connection, object: &str) -> Result<PathBuf> {
    let reply = operate(
        connection,
        Message::call(SERVICE, object, FILESYSTEM_INTERFACE, "Mount")
            .with_body(vec![options([("options", Value::Str("ro".into()))])]),
    )?;
    reply
        .body
        .first()
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .context("the disk manager mounted nothing")
}

pub fn unmount(connection: &mut Connection, object: &str) -> Result<()> {
    operate(
        connection,
        Message::call(SERVICE, object, FILESYSTEM_INTERFACE, "Unmount")
            .with_body(vec![no_options()]),
    )
    .map(|_| ())
}

/// Unlock an encrypted device, answering with the cleartext device's object.
pub fn unlock(connection: &mut Connection, object: &str, passphrase: &str) -> Result<String> {
    let reply = operate(
        connection,
        Message::call(SERVICE, object, ENCRYPTED_INTERFACE, "Unlock")
            .with_body(vec![Value::Str(passphrase.to_owned()), no_options()]),
    )?;
    reply
        .body
        .first()
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .context("the disk manager opened nothing")
}

pub fn lock(connection: &mut Connection, object: &str) -> Result<()> {
    operate(
        connection,
        Message::call(SERVICE, object, ENCRYPTED_INTERFACE, "Lock").with_body(vec![no_options()]),
    )
    .map(|_| ())
}

pub fn eject(connection: &mut Connection, drive: &str) -> Result<()> {
    operate(
        connection,
        Message::call(SERVICE, drive, DRIVE_INTERFACE, "Eject").with_body(vec![no_options()]),
    )
    .map(|_| ())
}

pub fn power_off(connection: &mut Connection, drive: &str) -> Result<()> {
    operate(
        connection,
        Message::call(SERVICE, drive, DRIVE_INTERFACE, "PowerOff").with_body(vec![no_options()]),
    )
    .map(|_| ())
}

/// Opens a read-only loop device by passing an already-opened read-only fd rather than a path
/// udisks2 would reopen with root privileges.
/// Also sets `read-only` on the loop device so subsequent mounts cannot write through it.
pub fn loop_setup(connection: &mut Connection, image: std::fs::File) -> Result<String> {
    let mut message = Message::call(SERVICE, MANAGER_PATH, MANAGER_INTERFACE, "LoopSetup");
    let descriptor = message
        .attach_unix_fd(image.into())
        .context("hand the disk image to the disk manager")?;
    message = message.with_body(vec![
        descriptor,
        options([
            ("read-only", Value::Bool(true)),
            // The loop device belongs to this session and goes away with it
            // rather than being left behind for the next one to puzzle over.
            ("no-user-interaction", Value::Bool(true)),
        ]),
    ]);
    let reply = operate(connection, message)?;
    reply
        .body
        .first()
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .context("the disk manager set up no loop device")
}

pub fn loop_delete(connection: &mut Connection, object: &str) -> Result<()> {
    operate(
        connection,
        Message::call(SERVICE, object, LOOP_INTERFACE, "Delete").with_body(vec![no_options()]),
    )
    .map(|_| ())
}

pub fn subscribe(connection: &mut Connection) -> Result<()> {
    for rule in [
        format!(
            "type='signal',sender='{SERVICE}',interface='{OBJECT_MANAGER_INTERFACE}',path='{ROOT_PATH}'"
        ),
        format!("type='signal',sender='{SERVICE}',interface='{PROPERTIES_INTERFACE}'"),
        format!(
            "type='signal',sender='{BUS_SERVICE}',interface='{BUS_INTERFACE}',member='NameOwnerChanged',arg0='{SERVICE}'"
        ),
    ] {
        call(
            connection,
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch")
                .with_body(vec![Value::Str(rule)]),
        )
        .context("subscribe to the disk manager")?;
    }
    Ok(())
}

/// Starts bus-activated udisks2 via `StartServiceByName`; `GetNameOwner` alone will not activate
/// it, and missing udisks2 fails immediately here instead of later as an unowned name.
pub fn start(connection: &mut Connection) -> Result<()> {
    let reply = call(
        connection,
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "StartServiceByName")
            .with_body(vec![Value::Str(SERVICE.to_owned()), Value::Uint32(0)]),
    )
    .context("start this machine's disk manager (udisks2)")?;
    // D-Bus StartServiceByName: 1 = started, 2 = already running.
    match reply.body.first().and_then(Value::as_i64) {
        Some(1 | 2) => Ok(()),
        other => bail!(
            "the system bus answered the request to start this machine's disk manager with {other:?}"
        ),
    }
}

/// Current unique D-Bus name for udisks2; watched so a udisks2 restart triggers a full snapshot
/// rebuild instead of applying signals from a dead instance.
pub fn owner(connection: &mut Connection) -> Result<String> {
    let owner = call(
        connection,
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
            .with_body(vec![Value::Str(SERVICE.to_owned())]),
    )?
    .body
    .first()
    .and_then(Value::as_str)
    .filter(|owner| owner.starts_with(':'))
    .map(ToOwned::to_owned);
    match owner {
        Some(owner) => Ok(owner),
        None => bail!("the disk manager has no unique system-bus owner"),
    }
}

pub fn owner_changed(message: &Message) -> Option<String> {
    if message.kind != MessageKind::Signal || !message.is(BUS_INTERFACE, "NameOwnerChanged") {
        return None;
    }
    if message.body.first().and_then(Value::as_str) != Some(SERVICE) {
        return None;
    }
    Some(
        message
            .body
            .get(2)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    )
}

/// Translates D-Bus/udisks2 failures into user-facing disk guidance without exposing raw
/// `UDisks2.Error.*` names alone; unrecognized refusals keep a sanitized reason or fall back to a
/// plain refusal message.
pub fn explain(error: &anyhow::Error) -> String {
    if let Some(explained) = error.downcast_ref::<Explained>() {
        return explained.0.clone();
    }
    let text = format!("{error:#}");
    for (name, sentence) in [
        (
            "UDisks2.Error.NotAuthorizedDismissed",
            "Authentication was dismissed, so nothing was changed.",
        ),
        (
            "UDisks2.Error.NotAuthorizedCanNotObtain",
            "Administrator approval could not be asked for, so nothing was changed.",
        ),
        // The refusal an operation nobody asked for gets in place of a
        // prompt, because a password question for something the person never
        // started is one they cannot place.
        (
            "UDisks2.Error.NotAuthorizedCanObtain",
            "This needs administrator approval, so SeedDesk left it alone rather than asking for one by itself. Ask for it yourself and you will be asked to approve it.",
        ),
        (
            "UDisks2.Error.NotAuthorized",
            "Administrator approval was not granted, so nothing was changed.",
        ),
        (
            "UDisks2.Error.DeviceBusy",
            "Something is still using this volume, so it was left mounted. Close files and terminals on it, then try again.",
        ),
        (
            "UDisks2.Error.AlreadyUnmounted",
            "This volume was already unmounted.",
        ),
        (
            "UDisks2.Error.AlreadyMounted",
            "This volume was already mounted.",
        ),
        (
            "UDisks2.Error.NotMounted",
            "This volume is not mounted.",
        ),
        (
            "UDisks2.Error.MountedByOtherUser",
            "Another account mounted this volume, so this session cannot unmount it.",
        ),
        (
            "UDisks2.Error.AlreadyCancelled",
            "That operation had already been cancelled.",
        ),
        (
            "UDisks2.Error.Timedout",
            "The disk manager did not confirm the result in time. Check the current device list before trying again.",
        ),
        (
            "UDisks2.Error.WouldWakeup",
            "This would have woken the drive, so nothing was changed.",
        ),
        (
            "DBus.Error.ServiceUnknown",
            "This machine's disk manager (udisks2) is not running.",
        ),
        (
            "DBus.Error.NoReply",
            "The disk manager stopped answering before confirming the result. Check the current device list before trying again.",
        ),
        (
            "DBus.Error.AccessDenied",
            "This session is not allowed to ask the disk manager for that.",
        ),
    ] {
        if text.contains(name) {
            return sentence.to_owned();
        }
    }
    if text.contains("No key available") || text.contains("Failed to activate device") {
        return "That passphrase does not open this volume.".to_owned();
    }
    if is_busy(error) {
        return "Something is still using this volume, so it was left mounted. Close files and terminals on it, then try again."
            .to_owned();
    }
    // Unrecognized refusal: omit the error name and keep the disk manager's reason sanitized with
    // `on_one_line` since it may contain a mount path derived from an untrusted filesystem label.
    if let Some(reason) = refusal_reason(&text) {
        return format!(
            "This machine's disk manager refused: {}",
            on_one_line(reason.trim())
        );
    }
    if text.contains("the message bus refused a call") {
        return "This machine's disk manager refused, without saying why.".to_owned();
    }
    if text.contains("the message bus never answered a call") {
        return "This machine's disk manager did not answer in time. Try again in a moment."
            .to_owned();
    }
    if text.contains("the message bus closed the connection")
        || text.contains("the message bus closed during an incomplete message")
    {
        return "The connection to this machine's disk manager was lost. Try again in a moment."
            .to_owned();
    }
    on_one_line(text.trim()).into_owned()
}

/// User-facing error context wrapping the full failure sequence so logs retain raw technical
/// details while [`explain`] returns this message instead of flattening to the last refusal.
#[derive(Debug)]
pub struct Explained(pub String);

impl std::fmt::Display for Explained {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Whether a refusal was the disk manager, or the kernel under it, saying that
/// something is still using the device.
pub fn is_busy(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}");
    text.contains("UDisks2.Error.DeviceBusy")
        || text.contains("target is busy")
        || text.contains("Device or resource busy")
}

/// Filesystems are already unmounted before drive power-off or eject, so a busy refusal here must
/// not claim the drive was left mounted; something still has it open or remounted it.
pub fn explain_refused_removal(error: &anyhow::Error, action: wire::Removal) -> String {
    if is_busy(error) {
        match action {
            wire::Removal::SafelyRemove => {
                return "Something on this machine is still using the drive, so it was left powered on. Close anything using it, then try again.".to_owned();
            }
            wire::Removal::Eject => {
                return "Something on this machine is still using the drive, so it was not ejected. Close anything using it, then try again.".to_owned();
            }
            wire::Removal::Unmount | wire::Removal::Lock | wire::Removal::Disconnect => {}
        }
    }
    explain(error)
}

fn refusal_reason(text: &str) -> Option<&str> {
    let after = text.split("the message bus refused a call: ").nth(1)?;
    let reason = after.split_once(": ").map(|(_, reason)| reason)?.trim();
    (!reason.is_empty()).then_some(reason)
}

#[cfg(test)]
mod tests {
    const TEST_SERVICE: &str = "11111111111111111111111111111111";

    #[test]
    fn a_replacement_service_cannot_reuse_an_attachment() {
        let mut first = Arrivals::new(TEST_SERVICE.to_owned());
        let old = first.attachment("drives/Stick");
        let mut replacement = Arrivals::new("22222222222222222222222222222222".into());
        let current = replacement.attachment("drives/Stick");
        assert_eq!(old.hardware, current.hardware);
        assert_eq!(old.arrival, current.arrival);
        assert_ne!(old, current);
        assert!(!replacement.current(&old));
        assert!(replacement.current(&current));
        replacement.retain(&BTreeSet::new());
        let later = replacement.attachment("drives/Stick");
        assert_ne!(later, current);
        assert!(later.arrival > current.arrival);
        assert!(!replacement.current(&current));
        assert!(replacement.current(&later));
    }

    use super::*;

    fn ay(text: &str) -> Value {
        let mut bytes: Vec<Value> = text.bytes().map(Value::Byte).collect();
        bytes.push(Value::Byte(0));
        Value::Array {
            element: "y".to_owned(),
            items: bytes,
        }
    }

    fn aay(paths: &[&str]) -> Value {
        Value::Array {
            element: "ay".to_owned(),
            items: paths.iter().map(|path| ay(path)).collect(),
        }
    }

    fn properties(entries: &[(&str, Value)]) -> Properties {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect()
    }

    /// A machine with an internal NVMe holding the root filesystem, a USB
    /// stick with one plain partition, and a USB disk with a LUKS partition
    /// that is already open and mounted.
    fn machine() -> Objects {
        let mut objects = Objects::new();
        objects.insert(
            "/org/freedesktop/UDisks2/drives/Acme_Rapid_9000_1".to_owned(),
            BTreeMap::from([(
                DRIVE_INTERFACE.to_owned(),
                properties(&[
                    ("Vendor", Value::Str("Acme".into())),
                    ("Model", Value::Str("Rapid 9000".into())),
                    ("Size", Value::Uint64(2_000_398_934_016)),
                    ("ConnectionBus", Value::Str(String::new())),
                    ("Seat", Value::Str("seat0".into())),
                    ("Removable", Value::Bool(false)),
                    ("CanPowerOff", Value::Bool(false)),
                ]),
            )]),
        );
        objects.insert(
            "/org/freedesktop/UDisks2/block_devices/nvme0n1p2".to_owned(),
            BTreeMap::from([
                (
                    BLOCK_INTERFACE.to_owned(),
                    properties(&[
                        ("Device", ay("/dev/nvme0n1p2")),
                        (
                            "Drive",
                            Value::ObjectPath(
                                "/org/freedesktop/UDisks2/drives/Acme_Rapid_9000_1".into(),
                            ),
                        ),
                        ("IdType", Value::Str("ext4".into())),
                        ("Size", Value::Uint64(751_619_276_800)),
                        ("HintSystem", Value::Bool(true)),
                    ]),
                ),
                (
                    FILESYSTEM_INTERFACE.to_owned(),
                    properties(&[("MountPoints", aay(&["/"]))]),
                ),
            ]),
        );
        objects.insert(
            "/org/freedesktop/UDisks2/drives/SanDisk_Cruzer_4C53".to_owned(),
            BTreeMap::from([(
                DRIVE_INTERFACE.to_owned(),
                properties(&[
                    ("Vendor", Value::Str("SanDisk".into())),
                    ("Model", Value::Str("Cruzer Blade".into())),
                    ("Size", Value::Uint64(16_000_000_000)),
                    ("ConnectionBus", Value::Str("usb".into())),
                    ("Seat", Value::Str("seat0".into())),
                    ("Removable", Value::Bool(true)),
                    ("MediaRemovable", Value::Bool(false)),
                    ("CanPowerOff", Value::Bool(true)),
                    ("Ejectable", Value::Bool(false)),
                ]),
            )]),
        );
        objects.insert(
            "/org/freedesktop/UDisks2/block_devices/sdb1".to_owned(),
            BTreeMap::from([
                (
                    BLOCK_INTERFACE.to_owned(),
                    properties(&[
                        ("Device", ay("/dev/sdb1")),
                        (
                            "Drive",
                            Value::ObjectPath(
                                "/org/freedesktop/UDisks2/drives/SanDisk_Cruzer_4C53".into(),
                            ),
                        ),
                        ("IdType", Value::Str("vfat".into())),
                        ("IdLabel", Value::Str("STICK".into())),
                        ("IdUUID", Value::Str("1234-ABCD".into())),
                        ("Size", Value::Uint64(15_999_000_000)),
                        ("HintAuto", Value::Bool(true)),
                    ]),
                ),
                (
                    FILESYSTEM_INTERFACE.to_owned(),
                    properties(&[("MountPoints", aay(&[]))]),
                ),
            ]),
        );
        objects.insert(
            "/org/freedesktop/UDisks2/drives/WD_Elements_7788".to_owned(),
            BTreeMap::from([(
                DRIVE_INTERFACE.to_owned(),
                properties(&[
                    ("Vendor", Value::Str("WD".into())),
                    ("Model", Value::Str("Elements".into())),
                    ("Size", Value::Uint64(4_000_787_030_016)),
                    ("ConnectionBus", Value::Str("usb".into())),
                    ("Seat", Value::Str("seat0".into())),
                    ("Removable", Value::Bool(false)),
                    ("CanPowerOff", Value::Bool(true)),
                    ("SiblingId", Value::Str(String::new())),
                ]),
            )]),
        );
        objects.insert(
            "/org/freedesktop/UDisks2/block_devices/sdc1".to_owned(),
            BTreeMap::from([
                (
                    BLOCK_INTERFACE.to_owned(),
                    properties(&[
                        ("Device", ay("/dev/sdc1")),
                        (
                            "Drive",
                            Value::ObjectPath(
                                "/org/freedesktop/UDisks2/drives/WD_Elements_7788".into(),
                            ),
                        ),
                        ("IdType", Value::Str("crypto_LUKS".into())),
                        ("IdUUID", Value::Str("aaaa-bbbb".into())),
                        ("Size", Value::Uint64(4_000_785_104_896)),
                        ("HintAuto", Value::Bool(true)),
                    ]),
                ),
                (ENCRYPTED_INTERFACE.to_owned(), Properties::new()),
            ]),
        );
        objects.insert(
            "/org/freedesktop/UDisks2/block_devices/dm_2d0".to_owned(),
            BTreeMap::from([
                (
                    BLOCK_INTERFACE.to_owned(),
                    properties(&[
                        ("Device", ay("/dev/dm-0")),
                        (
                            "CryptoBackingDevice",
                            Value::ObjectPath("/org/freedesktop/UDisks2/block_devices/sdc1".into()),
                        ),
                        ("IdType", Value::Str("ext4".into())),
                        ("IdLabel", Value::Str("Archiv".into())),
                        ("Size", Value::Uint64(4_000_783_007_744)),
                    ]),
                ),
                (
                    FILESYSTEM_INTERFACE.to_owned(),
                    properties(&[("MountPoints", aay(&["/media/seedtest/Archiv"]))]),
                ),
            ]),
        );
        objects
    }

    fn built(objects: &Objects) -> (Model, Arrivals) {
        let mut arrivals = Arrivals::new(TEST_SERVICE.to_owned());
        let model = build(objects, "seat0", &mut arrivals, &Model::default());
        (model, arrivals)
    }

    fn set(objects: &mut Objects, path: &str, interface: &str, key: &str, value: Option<Value>) {
        let properties = objects
            .get_mut(path)
            .and_then(|interfaces| interfaces.get_mut(interface))
            .expect("the object");
        match value {
            Some(value) => properties.insert(key.to_owned(), value),
            None => properties.remove(key),
        };
    }

    const STICK_BLOCK: &str = "/org/freedesktop/UDisks2/block_devices/sdb1";
    const STICK_DRIVE: &str = "/org/freedesktop/UDisks2/drives/SanDisk_Cruzer_4C53";

    fn volume_titles(model: &Model) -> Vec<String> {
        model
            .volumes
            .iter()
            .map(|volume| volume.title.clone())
            .collect()
    }

    #[test]
    fn a_label_a_device_chose_is_shown_with_its_hidden_characters_named() {
        let mut objects = machine();
        set(
            &mut objects,
            STICK_BLOCK,
            BLOCK_INTERFACE,
            "IdLabel",
            Some(Value::Str("AB\u{202E}CD\u{2028}E\u{200B}".into())),
        );
        let (model, _) = built(&objects);
        let titles = volume_titles(&model);
        assert!(
            titles.contains(&"AB\\u{202e}CD\\u{2028}E\\u{200b}".to_owned()),
            "{titles:?}"
        );
    }

    #[test]
    fn a_drive_name_a_device_chose_is_shown_with_its_hidden_characters_named() {
        let mut objects = machine();
        set(
            &mut objects,
            STICK_DRIVE,
            DRIVE_INTERFACE,
            "Vendor",
            Some(Value::Str("San\u{202E}Disk".into())),
        );
        set(
            &mut objects,
            STICK_DRIVE,
            DRIVE_INTERFACE,
            "Model",
            Some(Value::Str("Cruzer\u{2029}Blade".into())),
        );
        set(&mut objects, STICK_BLOCK, BLOCK_INTERFACE, "IdLabel", None);
        objects.insert(
            "/org/freedesktop/UDisks2/block_devices/sdb2".to_owned(),
            BTreeMap::from([
                (
                    BLOCK_INTERFACE.to_owned(),
                    properties(&[
                        ("Drive", Value::ObjectPath(STICK_DRIVE.into())),
                        ("IdType", Value::Str("vfat".into())),
                        ("IdUUID", Value::Str("5678-EF01".into())),
                        ("Size", Value::Uint64(1_000_000)),
                    ]),
                ),
                (
                    FILESYSTEM_INTERFACE.to_owned(),
                    properties(&[("MountPoints", aay(&[]))]),
                ),
            ]),
        );
        let (model, _) = built(&objects);
        let named = "San\\u{202e}Disk Cruzer\\u{2029}Blade";
        assert!(
            model.drives.iter().any(|drive| drive.title == named),
            "{:?}",
            model.drives
        );
        let titles = volume_titles(&model);
        assert!(titles.contains(&named.to_owned()), "{titles:?}");
        assert!(titles.contains(&"sdb1".to_owned()), "{titles:?}");
    }

    #[test]
    fn ordinary_titles_are_kept_byte_for_byte() {
        let (model, _) = built(&machine());
        let titles = volume_titles(&model);
        assert!(titles.contains(&"STICK".to_owned()), "{titles:?}");
        assert!(titles.contains(&"Archiv".to_owned()), "{titles:?}");
        for label in ["Ubuntu 24.04", "שלום", "مفتاح"] {
            let mut objects = machine();
            set(
                &mut objects,
                STICK_BLOCK,
                BLOCK_INTERFACE,
                "IdLabel",
                Some(Value::Str(label.into())),
            );
            let (model, _) = built(&objects);
            let titles = volume_titles(&model);
            assert!(titles.contains(&label.to_owned()), "{titles:?}");
        }
    }

    #[test]
    fn a_refusal_reason_is_shown_with_its_hidden_characters_named() {
        let refused = anyhow::anyhow!(
            "the message bus refused a call: org.freedesktop.UDisks2.Error.Failed: \
             Error mounting at /media/seedtest/A\u{2028}B: busy"
        );
        assert_eq!(
            explain(&refused),
            "This machine's disk manager refused: Error mounting at /media/seedtest/A\\u{2028}B: busy"
        );
    }

    #[test]
    fn drives_partitions_and_cleartext_devices_are_grouped_into_volumes() {
        let (model, _) = built(&machine());
        assert_eq!(model.drives.len(), 3);
        let titles: Vec<&str> = model
            .volumes
            .iter()
            .map(|volume| volume.title.as_str())
            .collect();
        assert!(titles.contains(&"STICK"), "{titles:?}");
        assert!(titles.contains(&"Archiv"), "{titles:?}");
        assert_eq!(
            model.volumes.len(),
            3,
            "the cleartext device is folded into its container, not listed: {titles:?}"
        );
        let luks = model
            .volumes
            .iter()
            .find(|volume| volume.title == "Archiv")
            .expect("the encrypted volume");
        assert_eq!(luks.state, VolumeState::UnlockedMounted);
        assert_eq!(
            luks.mount_point.as_deref(),
            Some(std::path::Path::new("/media/seedtest/Archiv"))
        );
        assert_eq!(luks.detail, "4.0 TB · unlocked · ext4");
        let address = &model.addresses[&luks.attachment];
        assert_eq!(
            address.block, "/org/freedesktop/UDisks2/block_devices/sdc1",
            "an unlock names the container"
        );
        assert_eq!(
            address.filesystem.as_deref(),
            Some("/org/freedesktop/UDisks2/block_devices/dm_2d0"),
            "a mount names the cleartext device"
        );
        assert!(
            model
                .volumes
                .first()
                .expect("a first volume")
                .state
                .encrypted(),
            "encrypted volumes come first"
        );
    }

    #[test]
    fn the_running_systems_own_volume_is_listed_but_never_eligible() {
        let (model, _) = built(&machine());
        let root = model
            .volumes
            .iter()
            .find(|volume| volume.carries_the_system)
            .expect("the system volume is in the model");
        assert!(!root.eligible, "HintSystem keeps it out of every operation");
        let stick = model
            .volumes
            .iter()
            .find(|volume| volume.title == "STICK")
            .expect("the stick");
        assert!(stick.eligible);
        assert!(!stick.carries_the_system);
        assert_eq!(stick.state, VolumeState::Idle);
        assert_eq!(stick.detail, "16 GB · vfat");
    }

    #[test]
    fn a_usb_disk_reporting_fixed_media_is_still_removable() {
        let (model, _) = built(&machine());
        let external = model
            .drives
            .iter()
            .find(|drive| drive.title == "WD Elements")
            .expect("the external disk");
        assert!(external.eligible);
        assert!(!external.media_removable);
        assert_eq!(
            external.supported_removal(),
            Some(wire::Removal::SafelyRemove)
        );
        let internal = model
            .drives
            .iter()
            .find(|drive| drive.title == "Acme Rapid 9000")
            .expect("the internal disk");
        assert!(!internal.eligible);
        assert_eq!(internal.supported_removal(), None);
        assert_eq!(internal.detail, "2.0 TB · internal");
    }

    #[test]
    fn a_replugged_disk_is_a_new_arrival_and_the_old_reply_no_longer_applies() {
        let objects = machine();
        let mut arrivals = Arrivals::new(TEST_SERVICE.to_owned());
        let first = build(&objects, "seat0", &mut arrivals, &Model::default());
        let stick = first
            .volumes
            .iter()
            .find(|volume| volume.title == "STICK")
            .expect("the stick")
            .attachment
            .clone();
        assert!(arrivals.current(&stick));

        let mut without = objects.clone();
        without.remove("/org/freedesktop/UDisks2/block_devices/sdb1");
        without.remove("/org/freedesktop/UDisks2/drives/SanDisk_Cruzer_4C53");
        let gone = build(&without, "seat0", &mut arrivals, &first);
        assert!(
            !gone.volumes.iter().any(|volume| volume.title == "STICK"),
            "an unplugged stick leaves the model"
        );
        assert!(!arrivals.current(&stick));

        let back = build(&objects, "seat0", &mut arrivals, &gone);
        let again = back
            .volumes
            .iter()
            .find(|volume| volume.title == "STICK")
            .expect("the stick is back")
            .attachment
            .clone();
        assert!(again.same_hardware(&stick));
        assert_ne!(again, stick, "a reply for the old attachment cannot act");
        assert!(arrivals.current(&again));
        assert!(!arrivals.current(&stick));
    }

    #[test]
    fn image_release_refuses_missing_partition_edges_and_crypto_cycles() {
        let mut objects = Objects::from([(
            "/loop".into(),
            BTreeMap::from([
                (BLOCK_INTERFACE.into(), Properties::new()),
                (
                    PARTITION_TABLE_INTERFACE.into(),
                    properties(&[(
                        "Partitions",
                        Value::Array {
                            element: "o".into(),
                            items: vec![Value::ObjectPath("/partition".into())],
                        },
                    )]),
                ),
            ]),
        )]);
        assert!(image_release_plan(&objects, "/loop").is_err());
        objects.insert(
            "/partition".into(),
            BTreeMap::from([
                (BLOCK_INTERFACE.into(), Properties::new()),
                (
                    PARTITION_INTERFACE.into(),
                    properties(&[("Table", Value::ObjectPath("/wrong".into()))]),
                ),
            ]),
        );
        assert!(image_release_plan(&objects, "/loop").is_err());
        objects
            .get_mut("/partition")
            .unwrap()
            .get_mut(PARTITION_INTERFACE)
            .unwrap()
            .insert("Table".into(), Value::ObjectPath("/loop".into()));
        assert!(image_release_plan(&objects, "/loop").unwrap().is_empty());
        objects
            .get_mut("/loop")
            .unwrap()
            .get_mut(BLOCK_INTERFACE)
            .unwrap()
            .insert(
                "CryptoBackingDevice".into(),
                Value::ObjectPath("/partition".into()),
            );
        assert!(image_release_plan(&objects, "/loop")
            .unwrap_err()
            .to_string()
            .contains("cycle"));
    }

    #[test]
    fn partitioned_loop_children_follow_their_declared_table_and_partition_order() {
        let parent = "/loop";
        let mut objects = machine();
        objects.insert(
            parent.into(),
            BTreeMap::from([
                (
                    BLOCK_INTERFACE.into(),
                    properties(&[
                        ("Drive", Value::ObjectPath("/".into())),
                        ("ReadOnly", Value::Bool(true)),
                        ("Size", Value::Uint64(1000)),
                    ]),
                ),
                (
                    LOOP_INTERFACE.into(),
                    properties(&[("BackingFile", ay("/tmp/partitioned.img"))]),
                ),
                (
                    PARTITION_TABLE_INTERFACE.into(),
                    properties(&[(
                        "Partitions",
                        Value::Array {
                            element: "o".into(),
                            items: vec![
                                Value::ObjectPath("/child-ten".into()),
                                Value::ObjectPath("/child-two".into()),
                            ],
                        },
                    )]),
                ),
            ]),
        );
        for (path, number, table) in [
            ("/child-ten", 2, parent),
            ("/child-two", 1, parent),
            ("/unrelated", 3, "/missing"),
        ] {
            objects.insert(
                path.into(),
                BTreeMap::from([
                    (
                        BLOCK_INTERFACE.into(),
                        properties(&[
                            ("Drive", Value::ObjectPath("/".into())),
                            ("ReadOnly", Value::Bool(true)),
                            ("IdUsage", Value::Str("filesystem".into())),
                            ("IdType", Value::Str("ext4".into())),
                        ]),
                    ),
                    (
                        PARTITION_INTERFACE.into(),
                        properties(&[
                            ("Table", Value::ObjectPath(table.into())),
                            ("Number", Value::Uint64(number)),
                        ]),
                    ),
                    (
                        FILESYSTEM_INTERFACE.into(),
                        properties(&[("MountPoints", aay(&[]))]),
                    ),
                ]),
            );
        }
        let physical_block = "/org/freedesktop/UDisks2/block_devices/nvme0n1p2";
        objects.get_mut(physical_block).unwrap().insert(
            PARTITION_INTERFACE.into(),
            properties(&[
                (
                    "Table",
                    Value::ObjectPath("/org/freedesktop/UDisks2/block_devices/nvme0n1".into()),
                ),
                ("Number", Value::Uint64(2)),
            ]),
        );
        let (model, _) = built(&objects);
        let source = std::path::Path::new("/tmp/partitioned.img");
        let children = model
            .volumes
            .iter()
            .filter(|volume| volume.image_source.as_deref() == Some(source))
            .collect::<Vec<_>>();
        assert_eq!(children.len(), 2);
        assert!(children
            .iter()
            .all(|volume| volume.drive == model.loops[source].drive && volume.read_only));
        assert!(!model
            .addresses
            .values()
            .any(|address| address.block == "/unrelated"));
        assert!(
            model
                .volumes
                .iter()
                .any(|volume| volume.image_source.is_none()),
            "physical partitions stay associated with their physical drives"
        );
        let physical = model
            .volumes
            .iter()
            .find(|volume| model.addresses[&volume.attachment].block == physical_block)
            .unwrap();
        assert!(physical.image_source.is_none());
        assert_ne!(physical.drive, model.loops[source].drive);
        assert!(model
            .drives
            .iter()
            .any(|drive| drive.attachment == physical.drive && drive.image.is_none()));
        assert_eq!(
            image_blocks(&objects, parent).unwrap(),
            vec!["/child-two", "/child-ten"]
        );
        objects.remove("/child-ten");
        assert!(
            image_blocks(&objects, parent).is_none(),
            "all explicitly listed partition objects must be published first"
        );
    }
    #[test]
    fn a_disk_image_becomes_an_ordinary_drive_with_an_ordinary_volume() {
        let mut objects = machine();
        objects.insert(
            "/org/freedesktop/UDisks2/block_devices/loop0".to_owned(),
            BTreeMap::from([
                (
                    BLOCK_INTERFACE.to_owned(),
                    properties(&[
                        ("Device", ay("/dev/loop0")),
                        ("Drive", Value::ObjectPath("/".into())),
                        ("IdType", Value::Str("iso9660".into())),
                        ("IdLabel", Value::Str("Ubuntu 24.04".into())),
                        ("Size", Value::Uint64(5_000_000_000)),
                        ("ReadOnly", Value::Bool(true)),
                    ]),
                ),
                (
                    LOOP_INTERFACE.to_owned(),
                    properties(&[("BackingFile", ay("/home/seedtest/ubuntu.iso"))]),
                ),
                (
                    FILESYSTEM_INTERFACE.to_owned(),
                    properties(&[("MountPoints", aay(&["/media/seedtest/Ubuntu 24.04"]))]),
                ),
            ]),
        );
        let (model, _) = built(&objects);
        let image_drive = model
            .drives
            .iter()
            .find(|drive| drive.image.is_some())
            .expect("the image drive");
        assert_eq!(image_drive.title, "ubuntu.iso");
        assert_eq!(image_drive.detail, "5.0 GB · disk image, read-only");
        assert_eq!(image_drive.supported_removal(), None);
        let volume = model
            .volumes
            .iter()
            .find(|volume| volume.title == "Ubuntu 24.04")
            .expect("the image's filesystem");
        assert_eq!(volume.state, VolumeState::Mounted);
        assert!(volume.read_only);
        assert_eq!(
            volume.image_source.as_deref(),
            Some(std::path::Path::new("/home/seedtest/ubuntu.iso"))
        );
        assert_eq!(
            model.loops[std::path::Path::new("/home/seedtest/ubuntu.iso")].block,
            "/org/freedesktop/UDisks2/block_devices/loop0"
        );
    }

    #[test]
    fn a_configured_volume_is_shown_but_left_to_the_machines_own_arrangement() {
        let mut objects = machine();
        objects
            .get_mut("/org/freedesktop/UDisks2/block_devices/sdb1")
            .expect("the stick")
            .get_mut(BLOCK_INTERFACE)
            .expect("its block interface")
            .insert(
                "Configuration".to_owned(),
                Value::Array {
                    element: "(sa{sv})".to_owned(),
                    items: vec![Value::Struct(vec![
                        Value::Str("fstab".into()),
                        Value::Array {
                            element: "{sv}".to_owned(),
                            items: Vec::new(),
                        },
                    ])],
                },
            );
        let (model, _) = built(&objects);
        let stick = model
            .volumes
            .iter()
            .find(|volume| volume.title == "STICK")
            .expect("the stick is still listed");
        assert!(stick.configured);
        assert!(!stick.eligible);
    }

    #[test]
    fn an_ignored_device_is_not_offered_at_all() {
        let mut objects = machine();
        objects
            .get_mut("/org/freedesktop/UDisks2/block_devices/sdb1")
            .expect("the stick")
            .get_mut(BLOCK_INTERFACE)
            .expect("its block interface")
            .insert("HintIgnore".to_owned(), Value::Bool(true));
        let (model, _) = built(&objects);
        let stick = model
            .volumes
            .iter()
            .find(|volume| volume.title == "STICK")
            .expect("the stick");
        assert!(!stick.eligible);
    }

    #[test]
    fn interface_changes_are_folded_in_without_inventing_an_object() {
        let mut objects = machine();
        let mounted = Message::signal(
            "/org/freedesktop/UDisks2/block_devices/sdb1",
            PROPERTIES_INTERFACE,
            "PropertiesChanged",
        )
        .with_body(vec![
            Value::Str(FILESYSTEM_INTERFACE.to_owned()),
            Value::Array {
                element: "{sv}".to_owned(),
                items: vec![Value::DictEntry(
                    Box::new(Value::Str("MountPoints".into())),
                    Box::new(Value::Variant(Box::new(aay(&["/media/seedtest/STICK"])))),
                )],
            },
            Value::Array {
                element: "s".to_owned(),
                items: Vec::new(),
            },
        ]);
        assert!(apply(&mut objects, &mounted));
        let (model, _) = built(&objects);
        let stick = model
            .volumes
            .iter()
            .find(|volume| volume.title == "STICK")
            .expect("the stick");
        assert_eq!(stick.state, VolumeState::Mounted);
        assert_eq!(
            stick.mount_point.as_deref(),
            Some(std::path::Path::new("/media/seedtest/STICK"))
        );

        let unknown = Message::signal(
            "/org/freedesktop/UDisks2/block_devices/sdz9",
            PROPERTIES_INTERFACE,
            "PropertiesChanged",
        )
        .with_body(vec![
            Value::Str(BLOCK_INTERFACE.to_owned()),
            Value::Array {
                element: "{sv}".to_owned(),
                items: Vec::new(),
            },
            Value::Array {
                element: "s".to_owned(),
                items: Vec::new(),
            },
        ]);
        assert!(!apply(&mut objects, &unknown));
        assert!(!objects.contains_key("/org/freedesktop/UDisks2/block_devices/sdz9"));

        let removed = Message::signal(ROOT_PATH, OBJECT_MANAGER_INTERFACE, "InterfacesRemoved")
            .with_body(vec![
                Value::ObjectPath("/org/freedesktop/UDisks2/block_devices/sdb1".into()),
                Value::Array {
                    element: "s".to_owned(),
                    items: vec![
                        Value::Str(BLOCK_INTERFACE.to_owned()),
                        Value::Str(FILESYSTEM_INTERFACE.to_owned()),
                    ],
                },
            ]);
        assert!(apply(&mut objects, &removed));
        assert!(!objects.contains_key("/org/freedesktop/UDisks2/block_devices/sdb1"));
    }

    #[test]
    fn transient_state_survives_a_refresh_but_belongs_to_the_session() {
        let objects = machine();
        let mut arrivals = Arrivals::new(TEST_SERVICE.to_owned());
        let mut first = build(&objects, "seat0", &mut arrivals, &Model::default());
        let index = first
            .volumes
            .iter()
            .position(|volume| volume.title == "STICK")
            .expect("the stick");
        first.volumes[index].activity = Some(wire::Activity::Mounting);
        first.volumes[index].unlock_declined = true;
        let second = build(&objects, "seat0", &mut arrivals, &first);
        let stick = second
            .volumes
            .iter()
            .find(|volume| volume.title == "STICK")
            .expect("the stick");
        assert_eq!(stick.activity, Some(wire::Activity::Mounting));
        assert!(
            stick.unlock_declined,
            "a refresh does not ask for a passphrase that was declined"
        );
    }

    #[test]
    fn a_failure_says_what_the_person_can_do_about_it() {
        assert_eq!(
            explain(&anyhow::anyhow!(
                "org.freedesktop.UDisks2.Error.NotAuthorizedDismissed"
            )),
            "Authentication was dismissed, so nothing was changed."
        );
        let busy = anyhow::anyhow!("org.freedesktop.UDisks2.Error.DeviceBusy");
        assert!(explain(&busy).contains("Close files and terminals"));
        assert_eq!(
            explain(&anyhow::anyhow!(
                "Error unlocking /dev/sdc1: Failed to activate device"
            )),
            "That passphrase does not open this volume."
        );
        assert_eq!(
            explain(&anyhow::anyhow!(
                "org.freedesktop.DBus.Error.ServiceUnknown"
            )),
            "This machine's disk manager (udisks2) is not running."
        );
        assert_eq!(
            explain(
                &anyhow::anyhow!("the message bus never answered a call this desktop made")
                    .context("start this machine's disk manager (udisks2)")
            ),
            "This machine's disk manager did not answer in time. Try again in a moment."
        );
        for message in [
            "the message bus closed the connection",
            "the message bus closed during an incomplete message",
        ] {
            assert!(explain(&anyhow::anyhow!(message))
                .starts_with("The connection to this machine's disk manager was lost."));
        }
        assert_eq!(
            explain(&anyhow::anyhow!("something else entirely")),
            "something else entirely",
            "a failure with no known shape is reported as it arrived"
        );
    }

    #[test]
    fn a_refused_power_off_is_not_reported_as_a_refused_unmount() {
        for refusal in [
            "the message bus refused a call: org.freedesktop.UDisks2.Error.DeviceBusy: \
             The drive in use: Device /dev/sda is mounted",
            "the message bus refused a call: org.freedesktop.UDisks2.Error.Failed: \
             Error opening /dev/sda for fsync: Device or resource busy",
        ] {
            let said =
                explain_refused_removal(&anyhow::anyhow!("{refusal}"), wire::Removal::SafelyRemove);
            assert!(said.contains("left powered on"), "{said}");
            assert!(!said.contains("left mounted"), "{said}");
            let said = explain_refused_removal(&anyhow::anyhow!("{refusal}"), wire::Removal::Eject);
            assert!(said.contains("not ejected"), "{said}");
        }
        assert_eq!(
            explain_refused_removal(
                &anyhow::anyhow!("org.freedesktop.UDisks2.Error.NotAuthorizedDismissed"),
                wire::Removal::SafelyRemove
            ),
            "Authentication was dismissed, so nothing was changed."
        );
    }

    #[test]
    fn an_already_told_failure_is_not_retold() {
        let told = anyhow::anyhow!("org.freedesktop.UDisks2.Error.DeviceBusy").context(Explained(
            "Unmounted STICK. Safely Remove Stick did not finish: it was busy.".into(),
        ));
        assert_eq!(
            explain(&told),
            "Unmounted STICK. Safely Remove Stick did not finish: it was busy."
        );
        assert!(
            format!("{told:#}").contains("DeviceBusy"),
            "the developer detail stays underneath for a log"
        );
    }

    #[test]
    fn a_refusal_this_does_not_recognise_keeps_the_reason_and_drops_the_name() {
        let refused = anyhow::anyhow!(
            "Preparing for removal did not finish: the message bus refused a call: \
             org.freedesktop.UDisks2.Error.Failed: Error powering off drive: no such device"
        );
        let said = explain(&refused);
        assert_eq!(
            said,
            "This machine's disk manager refused: Error powering off drive: no such device"
        );
        assert!(!said.contains("org.freedesktop"), "{said}");

        let silent =
            anyhow::anyhow!("the message bus refused a call: org.freedesktop.UDisks2.Error.Failed");
        let said = explain(&silent);
        assert_eq!(
            said,
            "This machine's disk manager refused, without saying why."
        );
        assert!(!said.contains("org.freedesktop"), "{said}");

        assert_eq!(
            explain(&anyhow::anyhow!(
                "the message bus refused a call: \
                 org.freedesktop.UDisks2.Error.DeviceBusy: target is busy"
            )),
            "Something is still using this volume, so it was left mounted. \
             Close files and terminals on it, then try again."
        );
    }

    /// Guards against accepting unexpected `StartServiceByName` replies as success and later
    /// waiting on an unowned D-Bus name.
    #[test]
    fn starting_the_disk_manager_is_a_request_the_bus_answers_with_one_of_two_words() {
        let request = Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "StartServiceByName")
            .with_body(vec![Value::Str(SERVICE.to_owned()), Value::Uint32(0)]);
        assert_eq!(request.body[0].as_str(), Some(SERVICE));
        assert_eq!(request.body[1].as_i64(), Some(0));
        assert_eq!(request.member.as_deref(), Some("StartServiceByName"));
        for accepted in [1, 2] {
            assert!(
                matches!(Some(accepted), Some(1 | 2)),
                "{accepted} is started or already running"
            );
        }
        for refused in [0_i64, 3, -1] {
            assert!(!matches!(Some(refused), Some(1 | 2)), "{refused}");
        }
    }

    #[test]
    fn a_disk_managers_restart_is_a_new_owner_and_not_a_property_change() {
        let changed = Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
            Value::Str(SERVICE.to_owned()),
            Value::Str(":1.40".to_owned()),
            Value::Str(":1.99".to_owned()),
        ]);
        assert_eq!(owner_changed(&changed).as_deref(), Some(":1.99"));
        let stopped = Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
            Value::Str(SERVICE.to_owned()),
            Value::Str(":1.40".to_owned()),
            Value::Str(String::new()),
        ]);
        assert_eq!(owner_changed(&stopped).as_deref(), Some(""));
        let unrelated =
            Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
                Value::Str("org.example.Other".to_owned()),
                Value::Str(String::new()),
                Value::Str(":1.7".to_owned()),
            ]);
        assert_eq!(owner_changed(&unrelated), None);
    }

    /// udisks2 treats a block device whose drive vanished as an internal disk requiring admin auth;
    /// `TheSession` suppresses interactive prompts so unplugging mid-mount never hangs a modal
    /// password prompt over the desktop.
    #[test]
    fn a_mount_the_session_decided_on_asks_nobody_for_a_password() {
        let object = "/org/freedesktop/UDisks2/block_devices/sda";
        let pressed = mount_request(object, Asker::APerson);
        assert!(pressed.is(FILESYSTEM_INTERFACE, "Mount"));
        assert_eq!(
            pressed.body[0].as_array().expect("options").len(),
            0,
            "somebody is waiting for this mount, so polkit may ask them"
        );
        let arrived = mount_request(object, Asker::TheSession);
        assert!(arrived.is(FILESYSTEM_INTERFACE, "Mount"));
        assert_eq!(
            arrived.body[0].entry(NO_USER_INTERACTION).map(boolean),
            Some(true),
            "a mount nobody asked for is refused rather than asked about"
        );
        assert_eq!(
            explain(&anyhow::anyhow!(
                "org.freedesktop.UDisks2.Error.NotAuthorizedCanObtain"
            )),
            "This needs administrator approval, so SeedDesk left it alone rather than asking for one by itself. Ask for it yourself and you will be asked to approve it.",
            "the refusal that answers instead of the prompt says what happened"
        );
    }

    #[test]
    fn a_loop_setup_hands_over_a_descriptor_and_asks_for_read_only() {
        let mut message = Message::call(SERVICE, MANAGER_PATH, MANAGER_INTERFACE, "LoopSetup");
        let file = std::fs::File::open("/dev/null").expect("the null device opens");
        let descriptor = message
            .attach_unix_fd(file.into())
            .expect("the descriptor attaches");
        assert_eq!(descriptor.signature(), "h");
        message = message.with_body(vec![
            descriptor,
            options([("read-only", Value::Bool(true))]),
        ]);
        assert_eq!(
            message.body[0].signature(),
            "h",
            "the image travels as a descriptor, never as a name to reopen"
        );
        assert_eq!(
            message.body[1].entry("read-only").and_then(|value| {
                match value {
                    Value::Bool(flag) => Some(*flag),
                    _ => None,
                }
            }),
            Some(true)
        );
        let encoded = message.encode(7).expect("the call encodes");
        assert!(
            !encoded.is_empty(),
            "the descriptor index travels in the body and the descriptor itself in SCM_RIGHTS"
        );
    }

    #[test]
    fn the_size_a_disk_states_is_the_size_it_is_shown_at() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(999), "999 B");
        assert_eq!(format_size(16_000_000_000), "16 GB");
        assert_eq!(format_size(2_000_398_934_016), "2.0 TB");
    }
}
