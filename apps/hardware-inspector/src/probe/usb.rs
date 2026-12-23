//! Everything plugged into a USB port, and the controllers the ports are on.
//!
//! USB is the one bus where a hardware inspector barely needs a database: a
//! device carries its manufacturer and its product name as strings of its own,
//! and the kernel puts both straight into `sysfs`. Only the class codes need
//! naming.

use crate::format;
use crate::ids;
use crate::machine::Machine;
use crate::probe::util;
use crate::report::{Category, Group};
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;

pub const DEVICE: WidgetSource = widget_source!(Definition);

/// Cap reported USB devices at 64 so pathological hub-farm topologies do not make the page
/// unusable.
const MOST_DEVICES: usize = 64;

pub fn category(machine: &Machine) -> Category {
    let mut category = Category::new("usb", crate::locale::label("USB"));
    // Share one listing of sys/bus/usb/devices across all devices: interfaces are siblings in that
    // same directory, avoiding repeated directory reads per device.
    let entries = machine.entries("sys/bus/usb/devices");
    let devices = devices_in(&entries);
    for name in devices.iter().take(MOST_DEVICES) {
        category.add(device(machine, name, &entries));
    }
    let hubs = devices.iter().filter(|name| is_root_hub(name)).count();
    let plugged = devices.len().saturating_sub(hubs);
    category.set_summary(match devices.len() {
        0 => crate::locale::label("USB"),
        _ if hubs == 1 => crate::locale::label_plural(
            "summary.usb.one_controller",
            plugged as u64,
            &[("plugged", &plugged.to_string()), ("hubs", "1")],
        ),
        _ => crate::locale::label_plural(
            "summary.usb.many_controllers",
            plugged as u64,
            &[
                ("plugged", &plugged.to_string()),
                ("hubs", &hubs.to_string()),
            ],
        ),
    });
    category
}

/// Lists all USB devices (including root hubs); sys/bus/usb/devices mixes devices and interfaces
/// (e.g. 1-4:1.0), so entries without ':' are devices.
pub fn devices(machine: &Machine) -> Vec<String> {
    devices_in(&machine.entries("sys/bus/usb/devices"))
}

fn devices_in(entries: &[String]) -> Vec<String> {
    entries
        .iter()
        .filter(|name| !name.contains(':'))
        .cloned()
        .collect()
}

fn is_root_hub(name: &str) -> bool {
    name.starts_with("usb")
}

fn interfaces_of<'a>(entries: &'a [String], device: &str) -> Vec<&'a String> {
    let prefix = format!("{device}:");
    entries
        .iter()
        .filter(|name| name.starts_with(&prefix))
        .collect()
}

pub fn device(machine: &Machine, name: &str, entries: &[String]) -> Group {
    let directory = format!("sys/bus/usb/devices/{name}");
    let product = machine
        .line(&format!("{directory}/product"))
        .and_then(|product| format::tidy(&product));
    let manufacturer = machine
        .line(&format!("{directory}/manufacturer"))
        .and_then(|maker| format::tidy(&maker));
    let identity = match (
        machine.line(&format!("{directory}/idVendor")),
        machine.line(&format!("{directory}/idProduct")),
    ) {
        (Some(vendor), Some(product)) => Some(format!("{vendor}:{product}")),
        _ => None,
    };
    let title = match (&product, &manufacturer, &identity) {
        (Some(product), Some(manufacturer), _) => format!("{manufacturer} {product}"),
        (Some(product), None, _) => product.clone(),
        (None, _, Some(identity)) if is_root_hub(name) => format!("USB controller {identity}"),
        (None, _, Some(identity)) => format!("USB device {identity}"),
        (None, _, None) => format!("USB device {name}"),
    };
    let mut group = Group::new(title, DEVICE).noted(name.to_owned());
    group.row(crate::locale::label("Bus path"), name);
    group.maybe(crate::locale::label("Device ID"), identity);
    group.optional(crate::locale::label("Manufacturer"), manufacturer);
    group.optional(crate::locale::label("Product"), product);
    group.optional(
        crate::locale::label("Serial"),
        machine
            .line(&format!("{directory}/serial"))
            .and_then(|serial| format::tidy(&serial)),
    );
    group.maybe(
        crate::locale::label("Speed"),
        machine
            .line(&format!("{directory}/speed"))
            .map(|speed| ids::usb_speed(&speed)),
    );
    group.optional(
        crate::locale::label("USB version"),
        machine
            .line(&format!("{directory}/version"))
            .and_then(|version| format::tidy(&version)),
    );
    group.optional(
        crate::locale::label("Device release"),
        machine.line(&format!("{directory}/bcdDevice")),
    );
    group.optional(
        crate::locale::label("Class"),
        machine
            .line(&format!("{directory}/bDeviceClass"))
            .map(|class| class_text(&class)),
    );
    group.optional(
        crate::locale::label("Bus number"),
        machine.line(&format!("{directory}/busnum")),
    );
    group.optional(
        crate::locale::label("Device number"),
        machine.line(&format!("{directory}/devnum")),
    );
    group.optional(
        crate::locale::label("Port path"),
        machine.line(&format!("{directory}/devpath")),
    );
    group.optional(
        crate::locale::label("Maximum power"),
        machine.line(&format!("{directory}/bMaxPower")),
    );
    group.optional(
        crate::locale::label("Configurations"),
        machine.line(&format!("{directory}/bNumConfigurations")),
    );
    group.optional(
        crate::locale::label("Removable"),
        machine.line(&format!("{directory}/removable")),
    );
    group.optional(
        crate::locale::label("Driver"),
        machine.link_name(&format!("{directory}/driver")),
    );

    let interfaces = interfaces_of(entries, name);
    if !interfaces.is_empty() {
        group.row(
            crate::locale::label("Interfaces"),
            interfaces.len().to_string(),
        );
        let described: Vec<String> = interfaces
            .iter()
            .map(|interface| {
                let path = format!("sys/bus/usb/devices/{interface}");
                // Omit raw hex class codes from the inline interface summary; they are already
                // shown on the device's Class row.
                let class = machine
                    .line(&format!("{path}/bInterfaceClass"))
                    .map_or_else(|| "unknown".to_owned(), |class| class_name(&class));
                match machine.link_name(&format!("{path}/driver")) {
                    Some(driver) => format!("{class} ({driver})"),
                    None => class,
                }
            })
            .collect();
        group.maybe(
            crate::locale::label("Interface classes"),
            util::list(&described, 6),
        );
    }
    group
}

fn class_name(class: &str) -> String {
    let code = u32::from_str_radix(class.trim(), 16).ok();
    match code.and_then(ids::usb_class) {
        Some(name) => name.to_owned(),
        None => format!("0x{}", class.trim()),
    }
}

fn class_text(class: &str) -> String {
    let code = u32::from_str_radix(class.trim(), 16).ok();
    match code.and_then(ids::usb_class) {
        Some(name) => format!("{name} (0x{})", class.trim()),
        None => format!("0x{}", class.trim()),
    }
}

#[cfg(test)]
mod tests {
    use super::{category, class_name, class_text, devices};
    use crate::scratch::{value, Scratch};

    fn desk(name: &str) -> Scratch {
        let scratch = Scratch::new(&format!("usb-{name}"));
        let base = "sys/bus/usb/devices";
        scratch.write_under(
            base,
            &[
                ("usb1/idVendor", "1d6b\n"),
                ("usb1/idProduct", "0002\n"),
                ("usb1/speed", "480\n"),
                ("usb1/bDeviceClass", "09\n"),
                ("1-5/idVendor", "1209\n"),
                ("1-5/idProduct", "a1b2\n"),
                ("1-5/manufacturer", "Example Instruments\n"),
                ("1-5/product", "keys 49\n"),
                ("1-5/speed", "12\n"),
                ("1-5/version", " 1.00\n"),
                ("1-5/bDeviceClass", "00\n"),
                ("1-5/bMaxPower", "100mA\n"),
                ("1-5/busnum", "1\n"),
                ("1-5/devnum", "7\n"),
                ("1-5:1.0/bInterfaceClass", "01\n"),
                ("1-5:1.1/bInterfaceClass", "03\n"),
            ],
        );
        scratch.link(
            &format!("{base}/1-5:1.0/driver"),
            "../../../../bus/usb/drivers/snd-usb-audio",
        );
        scratch
    }

    #[test]
    fn the_devices_are_the_entries_that_are_not_interfaces() {
        let scratch = desk("devices");
        assert_eq!(
            devices(&scratch.machine()),
            vec!["1-5", "usb1"],
            "an entry with a colon in it is one interface of a device"
        );
    }

    #[test]
    fn a_device_is_named_by_the_strings_it_carries_itself() {
        let scratch = desk("named");
        let category = category(&scratch.machine());
        assert_eq!(category.id, "usb");
        assert_eq!(category.summary, "1 device \u{b7} 1 controller");
        let keyboard = &category.groups[0];
        assert_eq!(keyboard.title, "Example Instruments keys 49");
        assert_eq!(keyboard.note.as_deref(), Some("1-5"));
        assert_eq!(value(keyboard, "Device ID"), "1209:a1b2");
        assert_eq!(value(keyboard, "Speed"), "12 Mb/s (Full Speed, USB 1.1)");
        assert_eq!(value(keyboard, "USB version"), "1.00");
        assert_eq!(value(keyboard, "Class"), "Stated by each interface (0x00)");
        assert_eq!(value(keyboard, "Maximum power"), "100mA");
        assert_eq!(value(keyboard, "Interfaces"), "2");
        assert_eq!(
            value(keyboard, "Interface classes"),
            "Audio (snd-usb-audio), Human interface"
        );
    }

    #[test]
    fn a_controller_that_carries_no_strings_is_named_by_its_identity() {
        let scratch = desk("hub");
        let category = category(&scratch.machine());
        let hub = &category.groups[1];
        assert_eq!(hub.title, "USB controller 1d6b:0002");
        assert_eq!(value(hub, "Class"), "Hub (0x09)");
    }

    #[test]
    fn a_class_code_reads_as_its_name_when_there_is_one() {
        assert_eq!(class_name("03"), "Human interface");
        assert_eq!(class_name("42"), "0x42");
        assert_eq!(class_text("03"), "Human interface (0x03)");
        assert_eq!(class_text("ff"), "Vendor specific (0xff)");
        assert_eq!(class_text("42"), "0x42");
        assert_eq!(class_text("zz"), "0xzz");
    }

    #[test]
    fn a_machine_with_no_usb_has_no_usb_page() {
        let scratch = Scratch::new("usb-none");
        let category = category(&scratch.machine());
        assert!(category.groups.is_empty());
    }
}
