//! Hardware fixes a person writes for their own computer.
//!
//! A fix is one small JSON file in `~/.config/seeddesk/hardware-fixes/`. It
//! names the computer or device it is for and a few typed changes: an option
//! for a kernel module, a module to keep from loading, or a property for one
//! device. SeedDesk's privileged setup step (`sudo make run-fast`) reads the
//! same files with its own reader, applies the fixes that match this computer
//! as SeedDesk-named drop-in files, and removes those of a fix that is gone.
//!
//! Nothing here is a script. Every value is checked against a narrow set of
//! characters, so a fix can only ever become the lines it describes. This
//! module reads fixes for Hardware Inspector to show: whether each one is
//! valid, whether it matches this computer, and whether setup has applied it.
//! `docs/agents/reference/HARDWARE_FIXES.md` is the format's description.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::machine::Machine;
use crate::probe::{pci, system, usb};

/// The most fixes read, and the most bytes of one. Setup holds the same
/// limits, so a fix that is shown is one it will read.
pub const MOST_FIXES: usize = 8;
pub const MOST_BYTES: u64 = 4096;
const MOST_ACTIONS: usize = 16;

/// The identity fields of the computer a fix may match, as the firmware
/// tables below `/sys/class/dmi/id` name them.
pub const DMI_FIELDS: [&str; 6] = [
    "sys_vendor",
    "product_name",
    "product_version",
    "product_family",
    "board_vendor",
    "board_name",
];

/// What a device property may set: how libinput and the input stack treat a
/// device, and nothing that starts programs or services.
const PROPERTY_PREFIXES: [&str; 2] = ["ID_INPUT_", "LIBINPUT_"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    ModuleOption {
        module: String,
        option: String,
        value: String,
    },
    BlockModule {
        module: String,
    },
    DeviceProperty {
        device: Device,
        property: String,
        value: String,
    },
}

/// A device named by its bus and its vendor and product numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Device {
    Pci(u16, u16),
    Usb(u16, u16),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fix {
    pub name: String,
    pub title: String,
    pub dmi: BTreeMap<String, String>,
    pub devices: Vec<Device>,
    pub actions: Vec<Action>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Valid(Fix),
    /// The file cannot be a fix; the text says why, in English, for the
    /// person writing it.
    Invalid {
        name: String,
        reason: String,
    },
}

/// Must stay under $HOME/.config (not XDG_CONFIG_HOME) because sudo setup cannot see
/// XDG_CONFIG_HOME.
pub fn directory() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| home.join(".config/seeddesk/hardware-fixes"))
}

fn token(text: &str, most: usize, allowed: impl Fn(char) -> bool) -> bool {
    !text.is_empty() && text.len() <= most && text.chars().all(allowed)
}

pub fn valid_name(name: &str) -> bool {
    token(name, 48, |c| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
    })
}

fn valid_module(module: &str) -> bool {
    token(module, 64, |c| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'
    })
}

fn valid_option(option: &str) -> bool {
    token(option, 64, |c| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'
    })
}

fn valid_value(value: &str) -> bool {
    token(value, 128, |c| {
        c.is_ascii_alphanumeric() || "_.,:+-".contains(c)
    })
}

fn valid_dmi(value: &str) -> bool {
    token(value, 128, |c| {
        (c.is_ascii_graphic() && !"\"\\".contains(c)) || c == ' '
    })
}

fn device_numbers(text: &str) -> Option<(u16, u16)> {
    let (vendor, product) = text.split_once(':')?;
    if vendor.len() != 4 || product.len() != 4 {
        return None;
    }
    Some((
        u16::from_str_radix(vendor, 16).ok()?,
        u16::from_str_radix(product, 16).ok()?,
    ))
}

fn text<'a>(object: &'a serde_json::Value, key: &str) -> Result<&'a str, String> {
    object
        .get(key)
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| format!("\"{key}\" is missing or is not text"))
}

fn device(object: &serde_json::Value) -> Result<Device, String> {
    match (object.get("pci"), object.get("usb")) {
        (Some(pci), None) => pci
            .as_str()
            .and_then(device_numbers)
            .map(|(vendor, product)| Device::Pci(vendor, product))
            .ok_or_else(|| "\"pci\" must be vvvv:pppp".to_owned()),
        (None, Some(usb)) => usb
            .as_str()
            .and_then(device_numbers)
            .map(|(vendor, product)| Device::Usb(vendor, product))
            .ok_or_else(|| "\"usb\" must be vvvv:pppp".to_owned()),
        _ => Err("a device property names exactly one \"pci\" or \"usb\" device".to_owned()),
    }
}

fn action(object: &serde_json::Value) -> Result<Action, String> {
    match text(object, "kind")? {
        "module-option" => {
            let (module, option, value) = (
                text(object, "module")?,
                text(object, "option")?,
                text(object, "value")?,
            );
            if !valid_module(module) || !valid_option(option) || !valid_value(value) {
                return Err(format!("the option {option} for {module} has characters a fix may not use"));
            }
            Ok(Action::ModuleOption {
                module: module.to_owned(),
                option: option.to_owned(),
                value: value.to_owned(),
            })
        }
        "block-module" => {
            let module = text(object, "module")?;
            if !valid_module(module) {
                return Err(format!("the module name {module} has characters a fix may not use"));
            }
            Ok(Action::BlockModule {
                module: module.to_owned(),
            })
        }
        "device-property" => {
            let (property, value) = (text(object, "property")?, text(object, "value")?);
            let allowed_name = PROPERTY_PREFIXES.iter().any(|prefix| {
                property.starts_with(prefix)
                    && token(property, 64, |c| {
                        c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'
                    })
            });
            if !allowed_name {
                return Err(format!(
                    "the property {property} is not one a fix may set: it must start with ID_INPUT_ or LIBINPUT_"
                ));
            }
            if !valid_value(value) {
                return Err(format!("the value for {property} has characters a fix may not use"));
            }
            Ok(Action::DeviceProperty {
                device: device(object)?,
                property: property.to_owned(),
                value: value.to_owned(),
            })
        }
        other => Err(format!(
            "\"{other}\" is not a kind of change a fix can make: use module-option, block-module or device-property"
        )),
    }
}

pub fn parse(name: &str, document: &str) -> Result<Fix, String> {
    if !valid_name(name) {
        return Err(
            "a fix's file name is lower-case letters, digits and hyphens, then .json".to_owned(),
        );
    }
    let root: serde_json::Value =
        serde_json::from_str(document).map_err(|error| format!("it is not valid JSON: {error}"))?;
    if root.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
        return Err("it does not say \"version\": 1".to_owned());
    }
    let title = text(&root, "title")?;
    if title.trim().is_empty() || title.chars().count() > 120 {
        return Err("its title is empty or longer than 120 characters".to_owned());
    }
    let matching = root.get("match").ok_or_else(|| {
        "it says nothing under \"match\" about which computer it is for".to_owned()
    })?;
    let mut dmi = BTreeMap::new();
    if let Some(fields) = matching.get("dmi") {
        let fields = fields
            .as_object()
            .ok_or_else(|| "\"dmi\" is not an object".to_owned())?;
        for (field, value) in fields {
            if !DMI_FIELDS.contains(&field.as_str()) {
                return Err(format!(
                    "\"{field}\" is not an identity field a fix can match"
                ));
            }
            let value = value
                .as_str()
                .filter(|value| valid_dmi(value))
                .ok_or_else(|| format!("the value for {field} is not plain text"))?;
            dmi.insert(field.clone(), value.trim().to_owned());
        }
    }
    let mut devices = Vec::new();
    for (bus, make) in [
        ("pci", Device::Pci as fn(u16, u16) -> Device),
        ("usb", Device::Usb),
    ] {
        if let Some(listed) = matching.get(bus) {
            for entry in listed
                .as_array()
                .ok_or_else(|| format!("\"{bus}\" is not a list"))?
            {
                let (vendor, product) = entry
                    .as_str()
                    .and_then(device_numbers)
                    .ok_or_else(|| format!("each \"{bus}\" device is vvvv:pppp"))?;
                devices.push(make(vendor, product));
            }
        }
    }
    if dmi.is_empty() && devices.is_empty() {
        return Err(
            "its \"match\" names no computer and no device, so it would apply everywhere"
                .to_owned(),
        );
    }
    let listed = root
        .get("actions")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "it has no \"actions\" list".to_owned())?;
    if listed.is_empty() || listed.len() > MOST_ACTIONS {
        return Err(format!("it must make between 1 and {MOST_ACTIONS} changes"));
    }
    let actions = listed.iter().map(action).collect::<Result<Vec<_>, _>>()?;
    Ok(Fix {
        name: name.to_owned(),
        title: title.trim().to_owned(),
        dmi,
        devices,
        actions,
    })
}

/// Every fix file in `directory`, in name order, as many as setup reads.
/// Other files are ignored.
pub fn read(directory: &Path) -> Vec<Entry> {
    let Ok(listing) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut names: Vec<String> = listing
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter_map(|file| file.strip_suffix(".json").map(str::to_owned))
        .collect();
    names.sort();
    // Setup reads the first validly named files only; others are said to be
    // misnamed rather than counted.
    let (valid, misnamed): (Vec<String>, Vec<String>) =
        names.into_iter().partition(|name| valid_name(name));
    let misnamed = misnamed.into_iter().map(|name| Entry::Invalid {
        name,
        reason: "its file name is not lower-case letters, digits and hyphens, then .json"
            .to_owned(),
    });
    valid
        .into_iter()
        .take(MOST_FIXES)
        .map(|name| {
            let path = directory.join(format!("{name}.json"));
            let document = std::fs::File::open(&path).and_then(|file| {
                use std::io::Read;
                let mut text = String::new();
                file.take(MOST_BYTES + 1).read_to_string(&mut text)?;
                Ok(text)
            });
            match document {
                Ok(text) if text.len() as u64 > MOST_BYTES => Entry::Invalid {
                    name,
                    reason: format!("it is larger than {MOST_BYTES} bytes"),
                },
                Ok(text) => match parse(&name, &text) {
                    Ok(fix) => Entry::Valid(fix),
                    Err(reason) => Entry::Invalid { name, reason },
                },
                Err(error) => Entry::Invalid {
                    name,
                    reason: format!("it cannot be read: {error}"),
                },
            }
        })
        .chain(misnamed)
        .collect()
}

fn present(machine: &Machine) -> Vec<Device> {
    let mut devices: Vec<Device> = pci::functions(machine)
        .iter()
        .filter_map(|address| {
            let directory = format!("sys/bus/pci/devices/{address}");
            Some(Device::Pci(
                machine.hex(&format!("{directory}/vendor"))? as u16,
                machine.hex(&format!("{directory}/device"))? as u16,
            ))
        })
        .collect();
    devices.extend(usb::devices(machine).iter().filter_map(|name| {
        let directory = format!("sys/bus/usb/devices/{name}");
        Some(Device::Usb(
            machine.hex(&format!("{directory}/idVendor"))? as u16,
            machine.hex(&format!("{directory}/idProduct"))? as u16,
        ))
    }));
    devices
}

pub fn matches(fix: &Fix, machine: &Machine) -> bool {
    let fields_match = fix.dmi.iter().all(|(field, wanted)| {
        machine
            .line(&format!("sys/class/dmi/id/{field}"))
            .is_some_and(|value| value.trim() == wanted)
    });
    let present = present(machine);
    fields_match && fix.devices.iter().all(|device| present.contains(device))
}

pub fn identity(machine: &Machine) -> Vec<(&'static str, String)> {
    DMI_FIELDS
        .iter()
        .filter_map(|field| Some((*field, system::dmi(machine, field)?)))
        .collect()
}

pub fn describe(action: &Action) -> String {
    match action {
        Action::ModuleOption {
            module,
            option,
            value,
        } => format!("options {module} {option}={value}"),
        Action::BlockModule { module } => format!("blacklist {module}"),
        Action::DeviceProperty {
            device,
            property,
            value,
        } => {
            let (bus, vendor, product) = match device {
                Device::Pci(vendor, product) => ("pci", vendor, product),
                Device::Usb(vendor, product) => ("usb", vendor, product),
            };
            format!("{bus} {vendor:04x}:{product:04x}: {property}={value}")
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub source_sha256: String,
    /// False if setup was interrupted mid-apply: setup records intent before writing any bytes and
    /// marks complete only after the last.
    pub complete: bool,
}

pub fn applied(machine: &Machine) -> BTreeMap<String, Applied> {
    let Some(document) = machine.text("var/lib/seeddesk/hardware-fixes-v1.json") else {
        return BTreeMap::new();
    };
    let Ok(record) = serde_json::from_str::<serde_json::Value>(&document) else {
        return BTreeMap::new();
    };
    record
        .get("applied")
        .and_then(serde_json::Value::as_object)
        .map(|applied| {
            applied
                .iter()
                .filter_map(|(name, entry)| {
                    Some((
                        name.clone(),
                        Applied {
                            source_sha256: entry.get("source_sha256")?.as_str()?.to_owned(),
                            complete: entry.get("state").and_then(serde_json::Value::as_str)
                                == Some("complete"),
                        },
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    const YOGA: &str = r#"{
        "version": 1,
        "title": "Bass speakers on the Yoga Pro 7",
        "match": {"dmi": {"sys_vendor": "LENOVO", "product_version": "Yoga Pro 7 14IAH10"}},
        "actions": [
            {"kind": "module-option", "module": "snd_sof_intel_hda_generic",
             "option": "hda_model", "value": "alc287-yoga9-bass-spk-pin"},
            {"kind": "block-module", "module": "clevo_xsm_wmi"},
            {"kind": "device-property", "usb": "0b05:1a30",
             "property": "ID_INPUT_TOUCHPAD_INTEGRATION", "value": "internal"}
        ]
    }"#;

    #[test]
    fn a_fix_reads_as_the_typed_changes_it_describes() {
        let fix = parse("yoga-bass", YOGA).expect("a valid fix");
        assert_eq!(fix.dmi["sys_vendor"], "LENOVO");
        assert_eq!(
            fix.actions.iter().map(describe).collect::<Vec<_>>(),
            [
                "options snd_sof_intel_hda_generic hda_model=alc287-yoga9-bass-spk-pin",
                "blacklist clevo_xsm_wmi",
                "usb 0b05:1a30: ID_INPUT_TOUCHPAD_INTEGRATION=internal",
            ]
        );
    }

    #[test]
    fn nothing_in_a_fix_can_become_more_than_the_line_it_describes() {
        let refused = |actions: &str| {
            let document = format!(
                r#"{{"version": 1, "title": "t", "match": {{"pci": ["8086:7728"]}}, "actions": [{actions}]}}"#
            );
            parse("probe", &document).unwrap_err()
        };
        // A modprobe command, a second line, and an option with spaces.
        refused(
            r#"{"kind": "module-option", "module": "x", "option": "y", "value": "1 install x /bin/sh"}"#,
        );
        refused(r#"{"kind": "block-module", "module": "x\ninstall y /bin/sh"}"#);
        // A property that starts programs or services.
        refused(
            r#"{"kind": "device-property", "pci": "8086:7728", "property": "SYSTEMD_WANTS", "value": "x"}"#,
        );
        refused(
            r#"{"kind": "device-property", "pci": "8086:7728", "property": "ID_INPUT_X", "value": "a\"; RUN+=\"/bin/sh"}"#,
        );
        refused(r#"{"kind": "shell", "command": "true"}"#);
        // A fix that would apply to every computer.
        assert!(parse(
            "everywhere",
            r#"{"version": 1, "title": "t", "match": {}, "actions": [{"kind": "block-module", "module": "x"}]}"#
        )
        .is_err());
        assert!(parse("Bad Name", YOGA).is_err());
    }

    #[test]
    fn a_fix_matches_only_the_computer_and_devices_it_names() {
        let scratch = Scratch::new("fixes-match");
        scratch.write("sys/class/dmi/id/sys_vendor", "LENOVO\n");
        scratch.write("sys/class/dmi/id/product_version", "Yoga Pro 7 14IAH10\n");
        let machine = Machine::at(scratch.path());
        let fix = parse("yoga-bass", YOGA).unwrap();
        assert!(matches(&fix, &machine));

        scratch.write("sys/class/dmi/id/product_version", "Yoga Slim 7\n");
        assert!(!matches(&fix, &Machine::at(scratch.path())));

        let by_device = parse(
            "wifi",
            r#"{"version": 1, "title": "Wi-Fi 7", "match": {"pci": ["8086:e440"]},
                "actions": [{"kind": "module-option", "module": "iwlwifi", "option": "disable_11be", "value": "Y"}]}"#,
        )
        .unwrap();
        assert!(!matches(&by_device, &Machine::at(scratch.path())));
        scratch.write("sys/bus/pci/devices/0000:00:14.3/vendor", "0x8086\n");
        scratch.write("sys/bus/pci/devices/0000:00:14.3/device", "0xe440\n");
        assert!(matches(&by_device, &Machine::at(scratch.path())));
    }

    #[test]
    fn the_fixes_directory_is_read_in_order_and_bad_files_say_why() {
        let scratch = Scratch::new("fixes-read");
        scratch.write("fixes/yoga-bass.json", YOGA);
        scratch.write("fixes/broken.json", "{");
        scratch.write("fixes/notes.txt", "ignored");
        let entries = read(&scratch.path().join("fixes"));
        assert_eq!(entries.len(), 2);
        assert!(
            matches!(&entries[0], Entry::Invalid { name, reason } if name == "broken" && reason.contains("JSON"))
        );
        assert!(matches!(&entries[1], Entry::Valid(fix) if fix.name == "yoga-bass"));
    }

    #[test]
    fn what_setup_applied_is_read_from_its_record() {
        let scratch = Scratch::new("fixes-applied");
        scratch.write(
            "var/lib/seeddesk/hardware-fixes-v1.json",
            r#"{"version": 1, "applied": {
                "yoga-bass": {"source_sha256": "ab12", "state": "complete", "files": {}},
                "wifi": {"source_sha256": "cd34", "state": "pending", "files": {}}}}"#,
        );
        let applied = applied(&Machine::at(scratch.path()));
        assert_eq!(
            applied["yoga-bass"],
            Applied {
                source_sha256: "ab12".into(),
                complete: true
            }
        );
        assert_eq!(
            applied["wifi"],
            Applied {
                source_sha256: "cd34".into(),
                complete: false
            },
            "an interrupted setup leaves its entry pending"
        );
    }
}
