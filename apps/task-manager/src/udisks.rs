//! Lifetime information the machine's built-in solid-state drives report,
//! read from UDisks on the system bus.
//!
//! This is the half of [`crate::storage`] that talks to a system service:
//! which drives are built in, and what their SMART data says. It runs on the
//! storage monitor's own slow worker, which this machine's measurement hands
//! [`collect`]. The headless recorder on another machine has no use for it and
//! is built without it.

use seeddesk_app_services::dbus::{Connection, Message, NoCalls, Value};

use crate::storage::{
    celsius, Health, Inventory, Kind, SolidStateDrive, MAX_DRIVES, MAX_MODEL_BYTES,
};

const SERVICE: &str = "org.freedesktop.UDisks2";
const ROOT_PATH: &str = "/org/freedesktop/UDisks2";
const OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
const DRIVE: &str = "org.freedesktop.UDisks2.Drive";
const NVME: &str = "org.freedesktop.UDisks2.NVMe.Controller";
const NVME_FABRICS: &str = "org.freedesktop.UDisks2.NVMe.Fabrics";
const ATA: &str = "org.freedesktop.UDisks2.Drive.Ata";
const BLOCK: &str = "org.freedesktop.UDisks2.Block";
const PARTITION: &str = "org.freedesktop.UDisks2.Partition";

#[derive(Clone, Debug)]
struct Candidate {
    path: String,
    device: Option<String>,
    model: String,
    size: u64,
    kind: Kind,
    smart_properties: Value,
}

pub fn collect() -> Result<Inventory, String> {
    let mut connection = Connection::system().map_err(|error| error.to_string())?;
    let reply = connection
        .call(
            Message::call(
                SERVICE,
                ROOT_PATH,
                OBJECT_MANAGER,
                "GetManagedObjects",
                Vec::new(),
            ),
            &mut NoCalls,
        )
        .map_err(|error| error.to_string())?;
    let managed = reply
        .body
        .first()
        .ok_or("the disk manager returned no object inventory")?;
    Ok(Inventory {
        unread: candidates(managed).iter().any(Candidate::unread),
        drives: drives(managed, &mut connection),
    })
}

impl Candidate {
    /// Whether the disk service can read the drive's own data and has not done
    /// so since it started.
    fn unread(&self) -> bool {
        entry_u64(&self.smart_properties, "SmartUpdated").unwrap_or(0) == 0
            && match self.kind {
                Kind::Nvme => true,
                Kind::Ata => reports_smart(&self.smart_properties),
            }
    }
}

/// Whether an ATA drive has health data and keeps it up to date.
fn reports_smart(properties: &Value) -> bool {
    value_bool(properties.entry("SmartSupported")) == Some(true)
        && value_bool(properties.entry("SmartEnabled")) == Some(true)
}

/// Select physical built-in SSD objects and discard all persistent identity
/// after using the opaque object path to establish a stable order.
fn candidates(managed: &Value) -> Vec<Candidate> {
    let devices = whole_disks(managed);
    let mut candidates = managed
        .as_items()
        .unwrap_or_default()
        .iter()
        .filter_map(|object| {
            let Value::DictEntry(path, interfaces) = object else {
                return None;
            };
            let path = path.as_str()?.to_owned();
            let drive = interfaces.entry(DRIVE)?;
            if value_bool(drive.entry("Removable")) != Some(false)
                || value_i64(drive.entry("RotationRate")) != Some(0)
            {
                return None;
            }
            let bus = drive
                .entry("ConnectionBus")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if matches!(bus, "usb" | "ieee1394" | "sdio") {
                return None;
            }
            if interfaces.entry(NVME_FABRICS).is_some() {
                return None;
            }
            let (kind, smart_properties) = if let Some(properties) = interfaces.entry(NVME) {
                (Kind::Nvme, properties.clone())
            } else {
                let properties = interfaces.entry(ATA)?;
                (Kind::Ata, properties.clone())
            };
            let model = clean_model(
                drive
                    .entry("Model")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            );
            Some(Candidate {
                device: devices.get(&path).cloned(),
                path,
                model,
                size: drive.entry("Size").and_then(Value::as_u64).unwrap_or(0),
                kind,
                smart_properties,
            })
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| left.path.cmp(&right.path));
    candidates.truncate(MAX_DRIVES);
    candidates
}

/// Maps drive object path to whole-disk kernel name (without directory): excludes partition block
/// objects and keeps the first in disk order if multiple whole-disk objects exist.
fn whole_disks(managed: &Value) -> std::collections::HashMap<String, String> {
    let mut devices = std::collections::HashMap::<String, String>::new();
    for object in managed.as_items().unwrap_or_default() {
        let Value::DictEntry(_, interfaces) = object else {
            continue;
        };
        let Some(block) = interfaces.entry(BLOCK) else {
            continue;
        };
        if interfaces.entry(PARTITION).is_some() {
            continue;
        }
        let Some(drive) = block.entry("Drive").and_then(Value::as_str) else {
            continue;
        };
        if drive == "/" {
            continue;
        }
        let Some(node) = block.entry("Device").and_then(Value::as_bytes) else {
            continue;
        };
        let node = node.split(|byte| *byte == 0).next().unwrap_or_default();
        let Some(name) = std::str::from_utf8(node)
            .ok()
            .and_then(|node| node.strip_prefix("/dev/"))
            .filter(|name| crate::disks::valid_name(name))
        else {
            continue;
        };
        let keep = devices
            .get(drive)
            .is_none_or(|kept| crate::disks::natural_order(name, kept) == std::cmp::Ordering::Less);
        if keep {
            devices.insert(drive.to_owned(), name.to_owned());
        }
    }
    devices
}

fn read_candidate(connection: &mut impl Bus, candidate: Candidate) -> SolidStateDrive {
    match candidate.kind {
        Kind::Nvme => read_nvme(connection, candidate),
        Kind::Ata => read_ata(connection, candidate),
    }
}

fn entry_u64(value: &Value, key: &str) -> Option<u64> {
    value.entry(key).and_then(Value::as_u64)
}

fn read_nvme(connection: &mut impl Bus, candidate: Candidate) -> SolidStateDrive {
    let mut drive = empty_drive(&candidate);
    let updated = entry_u64(&candidate.smart_properties, "SmartUpdated").unwrap_or(0);
    let attributes = (updated > 0)
        .then(|| smart_attributes(connection, &candidate.path, NVME, Value::empty_options()))
        .flatten();
    apply_nvme(&mut drive, &candidate.smart_properties, attributes.as_ref());
    drive
}

fn apply_nvme(drive: &mut SolidStateDrive, properties: &Value, attributes: Option<&Value>) {
    if entry_u64(properties, "SmartUpdated").unwrap_or(0) == 0 {
        return;
    }
    drive.power_on_seconds = entry_u64(properties, "SmartPowerOnHours")
        .filter(|hours| *hours > 0)
        .and_then(|hours| hours.checked_mul(3600));
    drive.health = warning_array(properties.entry("SmartCriticalWarning"));
    drive.temperature_celsius = value_f64(properties.entry("SmartTemperature")).and_then(celsius);
    if let Some(attributes) = attributes {
        drive.lifetime_writes = entry_u64(attributes, "total_data_written");
        drive.endurance_used_percent =
            entry_u64(attributes, "percent_used").and_then(|percent| u16::try_from(percent).ok());
        drive.available_spare_percent = entry_u64(attributes, "avail_spare")
            .and_then(|percent| u8::try_from(percent).ok())
            .filter(|percent| *percent <= 100);
        drive.media_errors = entry_u64(attributes, "media_errors");
        if drive.media_errors.is_some_and(|errors| errors > 0) {
            drive.health = Health::Warning;
        }
    }
}

fn read_ata(connection: &mut impl Bus, candidate: Candidate) -> SolidStateDrive {
    let mut drive = empty_drive(&candidate);
    let properties = &candidate.smart_properties;
    if !reports_smart(properties) || entry_u64(properties, "SmartUpdated").unwrap_or(0) == 0 {
        return drive;
    }
    drive.power_on_seconds = entry_u64(properties, "SmartPowerOnSeconds").filter(|s| *s > 0);
    drive.temperature_celsius = value_f64(properties.entry("SmartTemperature")).and_then(celsius);
    let failing = value_bool(properties.entry("SmartFailing"));
    let failing_attributes = value_i64(properties.entry("SmartNumAttributesFailing"));
    let bad_sectors = value_i64(properties.entry("SmartNumBadSectors"))
        .filter(|count| *count >= 0)
        .and_then(|count| u64::try_from(count).ok());
    drive.media_errors = bad_sectors;
    drive.health = if failing == Some(true)
        || failing_attributes.is_some_and(|count| count > 0)
        || bad_sectors.is_some_and(|count| count > 0)
    {
        Health::Warning
    } else if failing == Some(false) {
        Health::NoWarning
    } else {
        Health::Unknown
    };

    let options = Value::options([("nowakeup".to_owned(), Value::Bool(true))]);
    drive.lifetime_writes =
        smart_attributes(connection, &candidate.path, ATA, options).and_then(ata_lifetime_writes);
    drive
}

fn smart_attributes(
    connection: &mut impl Bus,
    path: &str,
    interface: &str,
    options: Value,
) -> Option<Value> {
    connection.smart_attributes(path, interface, options)
}

/// Where a drive's SMART attributes are asked for: this machine's system bus,
/// or the answers another machine's `busctl` already gave.
pub trait Bus {
    fn smart_attributes(&mut self, path: &str, interface: &str, options: Value) -> Option<Value>;
}

impl Bus for Connection {
    fn smart_attributes(&mut self, path: &str, interface: &str, options: Value) -> Option<Value> {
        self.call(
            Message::call(
                SERVICE,
                path,
                interface,
                "SmartGetAttributes",
                vec![options],
            ),
            &mut NoCalls,
        )
        .ok()?
        .body
        .into_iter()
        .next()
    }
}

/// Another machine's answers, by drive object path and interface.
pub struct Answered(pub std::collections::HashMap<(String, String), Value>);

impl Bus for Answered {
    fn smart_attributes(&mut self, path: &str, interface: &str, _: Value) -> Option<Value> {
        self.0
            .get(&(path.to_owned(), interface.to_owned()))
            .cloned()
    }
}

/// The interfaces another machine is asked for attributes on.
pub const ATTRIBUTE_INTERFACES: [&str; 2] = [ATA, NVME];

pub fn drives(managed: &Value, bus: &mut impl Bus) -> Vec<SolidStateDrive> {
    candidates(managed)
        .into_iter()
        .map(|candidate| read_candidate(bus, candidate))
        .collect()
}

/// ATA attribute IDs/raw scales vary by vendor; require UDisks' interpreted name and sector unit.
fn ata_lifetime_writes(attributes: Value) -> Option<u64> {
    attributes.as_items()?.iter().find_map(|attribute| {
        let fields = attribute.as_items()?;
        let name = fields.get(1)?.as_str()?;
        let canonical = name
            .chars()
            .map(|character| match character {
                '_' | ' ' => '-',
                other => other.to_ascii_lowercase(),
            })
            .collect::<String>();
        if !matches!(
            canonical.as_str(),
            "total-lbas-written" | "total-host-sector-writes"
        ) || value_i64(fields.get(7)) != Some(3)
        {
            return None;
        }
        let sectors = value_i64(fields.get(6)).filter(|sectors| *sectors >= 0)?;
        u64::try_from(sectors).ok()?.checked_mul(512)
    })
}

fn empty_drive(candidate: &Candidate) -> SolidStateDrive {
    SolidStateDrive {
        device: candidate.device.clone(),
        model: candidate.model.clone(),
        size: candidate.size,
        kind: candidate.kind,
        lifetime_writes: None,
        endurance_used_percent: None,
        power_on_seconds: None,
        available_spare_percent: None,
        media_errors: None,
        temperature_celsius: None,
        health: Health::Unknown,
    }
}

fn warning_array(value: Option<&Value>) -> Health {
    match value.and_then(Value::as_items) {
        Some([]) => Health::NoWarning,
        Some(_) => Health::Warning,
        None => Health::Unknown,
    }
}

fn value_bool(value: Option<&Value>) -> Option<bool> {
    match value? {
        Value::Bool(value) => Some(*value),
        Value::Variant(inner) => value_bool(Some(inner)),
        _ => None,
    }
}

fn value_i64(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Byte(value) => Some(i64::from(*value)),
        Value::U16(value) => Some(i64::from(*value)),
        Value::I16(value) => Some(i64::from(*value)),
        Value::U32(value) => Some(i64::from(*value)),
        Value::I32(value) => Some(i64::from(*value)),
        Value::U64(value) => i64::try_from(*value).ok(),
        Value::I64(value) => Some(*value),
        Value::Variant(inner) => value_i64(Some(inner)),
        _ => None,
    }
}

/// The service states an ATA drive's temperature as a fraction and an NVMe
/// drive's as a whole number.
fn value_f64(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Double(value) => Some(*value),
        Value::Variant(inner) => value_f64(Some(inner)),
        other => value_i64(Some(other)).map(|whole| whole as f64),
    }
}

fn clean_model(model: &str) -> String {
    let clean = model
        .chars()
        .map(|character| {
            if character.is_control() {
                '\u{fffd}'
            } else {
                character
            }
        })
        .collect::<String>();
    let clean = clean.trim();
    if clean.is_empty() {
        return "Solid-state drive".to_owned();
    }
    if clean.len() <= MAX_MODEL_BYTES {
        return clean.to_owned();
    }
    let mut end = MAX_MODEL_BYTES.saturating_sub('…'.len_utf8());
    while end > 0 && !clean.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &clean[..end])
}

#[cfg(test)]
mod tests {
    use super::{
        apply_nvme, ata_lifetime_writes, candidates, clean_model, warning_array, Health, Kind,
        SolidStateDrive, ATA, BLOCK, DRIVE, NVME, NVME_FABRICS, PARTITION,
    };
    use crate::storage::EnduranceEstimate;
    use seeddesk_app_services::dbus::Value;

    fn properties(entries: &[(&str, Value)]) -> Value {
        Value::options(
            entries
                .iter()
                .map(|(name, value)| ((*name).to_owned(), value.clone())),
        )
    }

    fn interfaces(entries: &[(&str, Value)]) -> Value {
        Value::Array {
            element: "{sa{sv}}".to_owned(),
            items: entries
                .iter()
                .map(|(name, value)| {
                    Value::DictEntry(
                        Box::new(Value::Str((*name).to_owned())),
                        Box::new(value.clone()),
                    )
                })
                .collect(),
        }
    }

    fn object(path: &str, interfaces: Value) -> Value {
        Value::DictEntry(
            Box::new(Value::ObjectPath(path.to_owned())),
            Box::new(interfaces),
        )
    }

    fn managed(objects: Vec<Value>) -> Value {
        Value::Array {
            element: "{oa{sa{sv}}}".to_owned(),
            items: objects,
        }
    }

    fn drive(kind: &str, model: &str, removable: bool, rotation: i32, bus: &str) -> Value {
        interfaces(&[
            (
                DRIVE,
                properties(&[
                    ("Model", Value::Str(model.to_owned())),
                    ("Size", Value::U64(2_000_000_000_000)),
                    ("Removable", Value::Bool(removable)),
                    ("RotationRate", Value::I32(rotation)),
                    ("ConnectionBus", Value::Str(bus.to_owned())),
                ]),
            ),
            (kind, properties(&[("SmartUpdated", Value::U64(1))])),
        ])
    }

    fn block(drive: &str, node: &str, partition: bool) -> Value {
        let mut node = node.as_bytes().to_vec();
        node.push(0);
        let block = (
            BLOCK,
            properties(&[
                ("Drive", Value::ObjectPath(drive.to_owned())),
                ("Device", Value::bytes(&node)),
            ]),
        );
        if partition {
            interfaces(&[block, (PARTITION, properties(&[]))])
        } else {
            interfaces(&[block])
        }
    }

    fn ssd() -> SolidStateDrive {
        SolidStateDrive {
            device: Some("nvme0n1".to_owned()),
            model: "Example SSD".to_owned(),
            size: 2_000_000_000_000,
            kind: Kind::Nvme,
            lifetime_writes: Some(200 * 1024 * 1024 * 1024),
            endurance_used_percent: Some(20),
            power_on_seconds: Some(4 * 86_400),
            available_spare_percent: Some(98),
            media_errors: Some(0),
            temperature_celsius: Some(42),
            health: Health::NoWarning,
        }
    }

    #[test]
    fn a_temperature_is_read_from_either_command_set_once_the_drive_was_read() {
        let object = |kind: &str, smart: &[(&str, Value)]| {
            let mut entries = vec![(
                DRIVE,
                properties(&[
                    ("Removable", Value::Bool(false)),
                    ("RotationRate", Value::I32(0)),
                ]),
            )];
            entries.push((kind, properties(smart)));
            managed(vec![self::object("/drives/a", interfaces(&entries))])
        };
        let read = |kind: &str, smart: &[(&str, Value)]| {
            let inventory = object(kind, smart);
            let unread = candidates(&inventory)[0].unread();
            let drives = super::drives(&inventory, &mut super::Answered(Default::default()));
            (drives[0].temperature_celsius, unread)
        };
        let updated = ("SmartUpdated", Value::U64(1_755_000_000));
        let never = ("SmartUpdated", Value::U64(0));
        let whole = ("SmartTemperature", Value::U16(315));
        assert_eq!(
            read(NVME, &[updated.clone(), whole.clone()]),
            (Some(42), false)
        );
        assert_eq!(
            read(NVME, &[never.clone(), whole]),
            (None, true),
            "a drive nobody has read yet states nothing"
        );
        assert_eq!(
            read(
                NVME,
                &[updated.clone(), ("SmartTemperature", Value::U16(0))]
            ),
            (None, false)
        );

        let on = [
            ("SmartSupported", Value::Bool(true)),
            ("SmartEnabled", Value::Bool(true)),
        ];
        let fraction = ("SmartTemperature", Value::Double(306.15));
        let ata =
            |more: &[(&'static str, Value)]| on.iter().chain(more).cloned().collect::<Vec<_>>();
        assert_eq!(
            read(ATA, &ata(&[updated, fraction.clone()])),
            (Some(33), false)
        );
        assert_eq!(read(ATA, &ata(&[never.clone(), fraction])), (None, true));
        assert_eq!(
            read(ATA, &[never]),
            (None, false),
            "a drive without health data is not waited for"
        );
    }

    #[test]
    fn the_inventory_keeps_each_internal_physical_ssd_once() {
        let inventory = managed(vec![
            object("/drives/z", drive(NVME, "Second", false, 0, "pci")),
            object("/drives/a", drive(NVME, "First", false, 0, "pci")),
            object("/drives/hdd", drive(ATA, "Spinning", false, 7200, "ata")),
            object("/drives/usb", drive(ATA, "Portable", true, 0, "usb")),
            // A namespace/block object has no Drive interface and therefore
            // cannot duplicate the controller above.
            object(
                "/block_devices/nvme0n1",
                interfaces(&[("org.freedesktop.UDisks2.Block", properties(&[]))]),
            ),
        ]);
        let selected = candidates(&inventory);
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].model, "First");
        assert_eq!(selected[1].model, "Second");
        assert!(selected.iter().all(|drive| drive.kind == Kind::Nvme));
    }

    #[test]
    fn each_drive_is_named_by_its_whole_disk_and_never_by_a_path_or_partition() {
        let inventory = managed(vec![
            object("/drives/b", drive(NVME, "Second", false, 0, "pci")),
            object("/drives/a", drive(NVME, "First", false, 0, "pci")),
            object("/drives/c", drive(NVME, "Unnamed", false, 0, "pci")),
            object(
                "/block_devices/nvme1n1p1",
                block("/drives/a", "/dev/nvme1n1p1", true),
            ),
            object(
                "/block_devices/nvme1n1",
                block("/drives/a", "/dev/nvme1n1", false),
            ),
            object(
                "/block_devices/nvme0n1",
                block("/drives/b", "/dev/nvme0n1", false),
            ),
            // A LUKS mapping has no drive of its own.
            object("/block_devices/dm_2d0", block("/", "/dev/dm-0", false)),
            // A node outside /dev, or one that is not a plain name, names
            // nothing.
            object(
                "/block_devices/odd",
                block("/drives/c", "/tmp/../sda", false),
            ),
        ]);
        let selected = candidates(&inventory);
        let named = selected
            .iter()
            .map(|drive| (drive.model.as_str(), drive.device.as_deref()))
            .collect::<Vec<_>>();
        assert_eq!(
            named,
            [
                ("First", Some("nvme1n1")),
                ("Second", Some("nvme0n1")),
                ("Unnamed", None),
            ]
        );
    }

    #[test]
    fn an_external_or_ambiguous_drive_is_not_called_built_in() {
        let inventory = managed(vec![
            object("/drives/usb", drive(NVME, "USB", false, 0, "usb")),
            object(
                "/drives/fabrics",
                interfaces(&[
                    (
                        DRIVE,
                        properties(&[
                            ("Model", Value::Str("Remote NVMe".to_owned())),
                            ("Size", Value::U64(1_000_000_000_000)),
                            ("Removable", Value::Bool(false)),
                            ("RotationRate", Value::I32(0)),
                            ("ConnectionBus", Value::Str("nvme".to_owned())),
                        ]),
                    ),
                    (NVME, properties(&[("SmartUpdated", Value::U64(1))])),
                    (NVME_FABRICS, properties(&[])),
                ]),
            ),
            object(
                "/drives/unknown",
                interfaces(&[
                    (
                        DRIVE,
                        properties(&[
                            ("Model", Value::Str("Unknown".to_owned())),
                            ("Size", Value::U64(1)),
                            ("RotationRate", Value::I32(0)),
                        ]),
                    ),
                    (NVME, properties(&[])),
                ]),
            ),
        ]);
        assert!(candidates(&inventory).is_empty());
    }

    #[test]
    fn ata_writes_require_an_interpreted_sector_count() {
        let attribute = |name: &str, pretty: i64, unit: i32| {
            Value::Struct(vec![
                Value::Byte(241),
                Value::Str(name.to_owned()),
                Value::U16(0),
                Value::I32(100),
                Value::I32(100),
                Value::I32(0),
                Value::I64(pretty),
                Value::I32(unit),
                Value::options([]),
            ])
        };
        let attributes = |item| Value::Array {
            element: "(ysqiiixia{sv})".to_owned(),
            items: vec![item],
        };
        assert_eq!(
            ata_lifetime_writes(attributes(attribute("Total_LBAs_Written", 10, 3))),
            Some(5120)
        );
        assert_eq!(
            ata_lifetime_writes(attributes(attribute("Vendor Counter", 10, 3))),
            None,
            "a sector-shaped vendor counter is not necessarily host writes"
        );
        assert_eq!(
            ata_lifetime_writes(attributes(attribute("Total_LBAs_Written", 10, 1))),
            None,
            "a raw dimensionless value has no trustworthy byte scale"
        );
    }

    #[test]
    fn rate_and_remaining_time_use_powered_time() {
        let drive = ssd();
        assert_eq!(
            drive.writes_per_powered_day(),
            Some(50 * 1024 * 1024 * 1024)
        );
        assert_eq!(
            drive.endurance_estimate(),
            EnduranceEstimate::Remaining(16 * 86_400)
        );
    }

    #[test]
    fn nvme_health_attributes_become_the_normalized_lifetime_reading() {
        let mut drive = ssd();
        drive.lifetime_writes = None;
        drive.endurance_used_percent = None;
        drive.power_on_seconds = None;
        drive.available_spare_percent = None;
        drive.media_errors = None;
        drive.health = Health::Unknown;
        let smart = properties(&[
            ("SmartUpdated", Value::U64(1_755_000_000)),
            ("SmartPowerOnHours", Value::U64(12_000)),
            (
                "SmartCriticalWarning",
                Value::Array {
                    element: "s".to_owned(),
                    items: Vec::new(),
                },
            ),
        ]);
        let attributes = properties(&[
            ("total_data_written", Value::U64(88_000_000_000_000)),
            ("percent_used", Value::Byte(7)),
            ("avail_spare", Value::Byte(99)),
            ("media_errors", Value::U64(0)),
        ]);
        apply_nvme(&mut drive, &smart, Some(&attributes));
        assert_eq!(drive.lifetime_writes, Some(88_000_000_000_000));
        assert_eq!(drive.endurance_used_percent, Some(7));
        assert_eq!(drive.power_on_seconds, Some(12_000 * 3600));
        assert_eq!(drive.available_spare_percent, Some(99));
        assert_eq!(drive.media_errors, Some(0));
        assert_eq!(drive.health, Health::NoWarning);

        let media_errors = properties(&[("media_errors", Value::U64(2))]);
        apply_nvme(&mut drive, &smart, Some(&media_errors));
        assert_eq!(drive.health, Health::Warning);
    }

    #[test]
    fn edge_percentages_never_claim_a_failure_date() {
        let mut drive = ssd();
        drive.endurance_used_percent = Some(0);
        assert_eq!(drive.endurance_estimate(), EnduranceEstimate::NotEnoughWear);
        drive.endurance_used_percent = Some(100);
        assert_eq!(
            drive.endurance_estimate(),
            EnduranceEstimate::RatedEnduranceReached
        );
        drive.endurance_used_percent = Some(140);
        assert_eq!(
            drive.endurance_estimate(),
            EnduranceEstimate::RatedEnduranceReached,
            "NVMe explicitly permits percentage used to pass 100"
        );
    }

    #[test]
    fn warnings_and_published_names_are_bounded() {
        assert_eq!(
            warning_array(Some(&Value::Array {
                element: "s".to_owned(),
                items: Vec::new(),
            })),
            Health::NoWarning
        );
        assert_eq!(
            warning_array(Some(&Value::Array {
                element: "s".to_owned(),
                items: vec![Value::Str("degraded".to_owned())],
            })),
            Health::Warning
        );
        let cleaned = clean_model(&format!("{}\nsecret", "x".repeat(200)));
        assert!(!cleaned.chars().any(char::is_control));
        assert!(cleaned.len() <= super::MAX_MODEL_BYTES);
    }

    #[test]
    fn implausible_published_drive_data_is_refused() {
        assert!(ssd().plausible());
        assert!(!SolidStateDrive {
            model: "bad\nmodel".to_owned(),
            ..ssd()
        }
        .plausible());
        for celsius in [-41, 151] {
            assert!(!SolidStateDrive {
                temperature_celsius: Some(celsius),
                ..ssd()
            }
            .plausible());
        }
        assert!(
            !SolidStateDrive {
                device: Some("/dev/nvme0n1".to_owned()),
                ..ssd()
            }
            .plausible(),
            "a path is never kept"
        );
        assert!(!SolidStateDrive {
            health: Health::NoWarning,
            media_errors: Some(1),
            ..ssd()
        }
        .plausible());
    }
}
