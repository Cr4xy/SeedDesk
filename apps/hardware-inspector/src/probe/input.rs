//! The keyboards, mice, touchpads, tablets, buttons, and everything else the
//! kernel treats as an input device.
//!
//! `/proc/bus/input/devices` is the one place all of them are listed together,
//! and it is a block of tagged lines for each: `I` for the bus and identity, `N`
//! for the name, `H` for the handlers it is reachable through, and `B` for the
//! bitmaps that say what kinds of event it can send.

use crate::format;
use crate::machine::Machine;
use crate::probe::util;
use crate::report::{Category, Group};
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;

pub const DEVICE: WidgetSource = widget_source!(Definition);

const MOST_DEVICES: usize = 64;

pub fn category(machine: &Machine) -> Category {
    let mut category = Category::new("input", crate::locale::label("Input devices"));
    let devices = devices(machine);
    for device in devices.iter().take(MOST_DEVICES) {
        category.add(group(device));
    }
    category.set_summary(match devices.len() {
        0 => crate::locale::label("Input devices"),
        1 => crate::locale::label("1 input device"),
        count => crate::locale::label_message_raw(
            "{count} input devices",
            &[("count", &(count).to_string())],
            format!("{count} input devices"),
        ),
    });
    category
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    pub name: String,
    pub bus: Option<u32>,
    pub vendor: Option<u32>,
    pub product: Option<u32>,
    pub version: Option<u32>,
    pub physical: Option<String>,
    pub sysfs: Option<String>,
    pub unique: Option<String>,
    pub handlers: Vec<String>,
    /// The `EV` bitmap, which says which kinds of event this device sends.
    pub events: u64,
}

pub fn devices(machine: &Machine) -> Vec<Device> {
    parse(
        machine
            .text("proc/bus/input/devices")
            .unwrap_or_default()
            .as_str(),
    )
}

fn parse(text: &str) -> Vec<Device> {
    let mut devices = Vec::new();
    let mut device = Device::default();
    let mut started = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if started {
                devices.push(std::mem::take(&mut device));
                started = false;
            }
            continue;
        }
        let Some((tag, rest)) = trimmed.split_once(':') else {
            continue;
        };
        let rest = rest.trim();
        started = true;
        match tag.trim() {
            "I" => {
                for pair in rest.split_whitespace() {
                    let Some((key, value)) = pair.split_once('=') else {
                        continue;
                    };
                    let value = u32::from_str_radix(value, 16).ok();
                    match key {
                        "Bus" => device.bus = value,
                        "Vendor" => device.vendor = value,
                        "Product" => device.product = value,
                        "Version" => device.version = value,
                        _ => {}
                    }
                }
            }
            "N" => {
                device.name =
                    format::tidy(rest.strip_prefix("Name=").unwrap_or(rest).trim_matches('"'))
                        .unwrap_or_default();
            }
            "P" => device.physical = value_of(rest, "Phys="),
            "S" => device.sysfs = value_of(rest, "Sysfs="),
            "U" => device.unique = value_of(rest, "Uniq="),
            "H" => {
                device.handlers = rest
                    .strip_prefix("Handlers=")
                    .unwrap_or(rest)
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect();
            }
            "B" => {
                if let Some(bits) = rest.strip_prefix("EV=") {
                    device.events = u64::from_str_radix(bits.trim(), 16).unwrap_or(0);
                }
            }
            _ => {}
        }
    }
    if started {
        devices.push(device);
    }
    devices
}

fn value_of(line: &str, prefix: &str) -> Option<String> {
    let value = line.strip_prefix(prefix).unwrap_or(line).trim();
    format::tidy(value)
}

pub fn group(device: &Device) -> Group {
    let title = if device.name.is_empty() {
        "Unnamed input device".to_owned()
    } else {
        device.name.clone()
    };
    let note = device
        .handlers
        .iter()
        .find(|handler| handler.starts_with("event"))
        .cloned();
    let mut group = Group::new(title, DEVICE);
    if let Some(note) = note {
        group = group.noted(note);
    }
    group.row(crate::locale::label("Name"), device.name.clone());
    group.maybe(
        crate::locale::label("Connected by"),
        device.bus.map(bus_name),
    );
    group.maybe(
        crate::locale::label("Device ID"),
        match (device.vendor, device.product) {
            (Some(vendor), Some(product)) => Some(format!(
                "{}:{}",
                format::hex16(vendor),
                format::hex16(product)
            )),
            _ => None,
        },
    );
    group.optional(
        crate::locale::label("Version"),
        device.version.map(|version| format!("0x{version:04x}")),
    );
    group.optional(
        crate::locale::label("Physical path"),
        device.physical.clone(),
    );
    group.optional(
        crate::locale::label("Unique identifier"),
        device.unique.clone(),
    );
    group.optional(crate::locale::label("Kernel path"), device.sysfs.clone());
    group.maybe(
        crate::locale::label("Capabilities"),
        util::list(&capabilities(device.events), 8),
    );
    group.maybe(
        crate::locale::label("Handlers"),
        util::list(&device.handlers, 8),
    );
    group
}

/// Decodes kernel EV_* event-type bitmap flags from /proc/bus/input/devices (e.g. key,
/// relative/absolute axis, switch) to classify each device.
pub fn capabilities(events: u64) -> Vec<String> {
    const KINDS: [(u32, &str); 12] = [
        (0, "synchronisation"),
        (1, "keys and buttons"),
        (2, "relative axes"),
        (3, "absolute axes"),
        (4, "miscellaneous"),
        (5, "switches"),
        (17, "indicator lights"),
        (18, "sound"),
        (20, "auto-repeat"),
        (21, "force feedback"),
        (22, "power"),
        (23, "force feedback status"),
    ];
    KINDS
        .iter()
        .filter(|(bit, _)| events & (1 << bit) != 0)
        .map(|(_, name)| (*name).to_owned())
        .collect()
}

/// Which bus one device is on, from the kernel's `BUS_*` constants.
pub fn bus_name(bus: u32) -> String {
    let name = match bus {
        0x01 => Some("PCI"),
        0x02 => Some("ISA Plug and Play"),
        0x03 => Some("USB"),
        0x04 => Some("HIL"),
        0x05 => Some("Bluetooth"),
        0x06 => Some("Virtual"),
        0x10 => Some("ISA"),
        0x11 => Some("i8042 keyboard controller"),
        0x12 => Some("XT keyboard controller"),
        0x13 => Some("RS-232"),
        0x14 => Some("Game port"),
        0x15 => Some("Parallel port"),
        0x16 => Some("Amiga"),
        0x17 => Some("ADB"),
        0x18 => Some("I2C"),
        0x19 => Some("Host"),
        0x1a => Some("GSC"),
        0x1b => Some("Atari"),
        0x1c => Some("SPI"),
        0x1d => Some("RMI"),
        0x1e => Some("CEC"),
        0x1f => Some("Intel ISH"),
        _ => None,
    };
    match name {
        Some(name) => format!("{name} (0x{bus:04x})"),
        None => format!("0x{bus:04x}"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn feedback_capabilities_use_the_kernel_event_positions() {
        assert!(capabilities(1 << 19).is_empty());
        for (bit, name) in [
            (20, "auto-repeat"),
            (21, "force feedback"),
            (22, "power"),
            (23, "force feedback status"),
        ] {
            assert_eq!(capabilities(1 << bit), vec![name], "bit {bit}");
        }
    }

    use super::{bus_name, capabilities, category, parse};
    use crate::scratch::{value, Scratch};

    const DEVICES: &str = "\
I: Bus=0019 Vendor=0000 Product=0001 Version=0000
N: Name=\"Power Button\"
P: Phys=PNP0C0C/button/input0
S: Sysfs=/devices/platform/PNP0C0C:00/input/input0
U: Uniq=
H: Handlers=kbd event0\x20
B: PROP=0
B: EV=3
B: KEY=8000 10000000000000 0

I: Bus=0003 Vendor=046d Product=c548 Version=0111
N: Name=\"Logitech USB Receiver Mouse\"
P: Phys=usb-0000:12:00.0-6/input1
S: Sysfs=/devices/pci0000:00/0000:12:00.0/usb5/5-6/5-6:1.1/input/input8
U: Uniq=
H: Handlers=mouse0 event8\x20
B: PROP=0
B: EV=17
";

    #[test]
    fn each_block_of_tagged_lines_is_one_device() {
        let devices = parse(DEVICES);
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].name, "Power Button");
        assert_eq!(devices[0].bus, Some(0x19));
        assert_eq!(devices[0].events, 3);
        assert_eq!(devices[0].handlers, vec!["kbd", "event0"]);
        assert_eq!(devices[0].unique, None, "an empty field is no answer");
        assert_eq!(devices[1].vendor, Some(0x046d));
        assert_eq!(devices[1].product, Some(0xc548));
        assert!(parse("").is_empty());
    }

    #[test]
    fn a_device_says_what_it_is_and_what_it_can_send() {
        let scratch = Scratch::new("input-devices");
        scratch.write("proc/bus/input/devices", DEVICES);
        let category = category(&scratch.machine());
        assert_eq!(category.id, "input");
        assert_eq!(category.summary, "2 input devices");
        let mouse = &category.groups[1];
        assert_eq!(mouse.title, "Logitech USB Receiver Mouse");
        assert_eq!(mouse.note.as_deref(), Some("event8"));
        assert_eq!(value(mouse, "Connected by"), "USB (0x0003)");
        assert_eq!(value(mouse, "Device ID"), "046d:c548");
        assert_eq!(
            value(mouse, "Capabilities"),
            "synchronisation, keys and buttons, relative axes, miscellaneous"
        );
        assert_eq!(value(mouse, "Handlers"), "mouse0, event8");
    }

    #[test]
    fn a_name_the_device_chose_heads_its_panel_tidied() {
        let devices = parse(
            "I: Bus=0003 Vendor=dead Product=beef Version=0001\n\
             N: Name=\"Evil\u{1b}[2J\r Keyboard \u{202e}txt.exe\"\n\
             H: Handlers=event9\n\
             \n\
             I: Bus=0003 Vendor=dead Product=bef0 Version=0001\n\
             N: Name=\"\u{1b}\u{202e}\"\n",
        );
        let named = super::group(&devices[0]);
        assert_eq!(named.title, "Evil[2J Keyboard txt.exe");
        assert_eq!(value(&named, "Name"), "Evil[2J Keyboard txt.exe");
        assert_eq!(
            super::group(&devices[1]).title,
            "Unnamed input device",
            "a name of nothing but controls is no name"
        );
    }

    #[test]
    fn the_event_bitmap_reads_as_the_kinds_of_event_it_names() {
        assert_eq!(capabilities(0), Vec::<String>::new());
        assert_eq!(
            capabilities(0x12_0013),
            vec![
                "synchronisation".to_owned(),
                "keys and buttons".to_owned(),
                "miscellaneous".to_owned(),
                "indicator lights".to_owned(),
                "auto-repeat".to_owned(),
            ]
        );
    }

    #[test]
    fn a_bus_reads_as_its_name_when_the_kernel_has_one_for_it() {
        assert_eq!(bus_name(0x03), "USB (0x0003)");
        assert_eq!(bus_name(0x19), "Host (0x0019)");
        assert_eq!(bus_name(0x99), "0x0099");
    }

    #[test]
    fn a_machine_with_no_input_devices_has_no_input_page() {
        let scratch = Scratch::new("input-none");
        let category = category(&scratch.machine());
        assert!(category.groups.is_empty());
    }
}
