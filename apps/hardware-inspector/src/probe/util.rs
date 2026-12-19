//! The readings more than one page needs.
//!
//! A graphics card, a network interface, and a disk controller are all one PCI
//! function underneath, so the identity of that function is read in one place
//! and reported the same way wherever it appears.

use crate::format;
use crate::ids;
use crate::machine::Machine;
use crate::report::Group;

/// PCI function identity; all fields are optional because virtual devices lack subsystems, old
/// drivers omit revision, and some machines expose no PCI bus.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PciIdentity {
    pub vendor: Option<u32>,
    pub device: Option<u32>,
    pub subsystem_vendor: Option<u32>,
    pub subsystem_device: Option<u32>,
    pub class: Option<u32>,
    pub revision: Option<u32>,
}

impl PciIdentity {
    pub fn read(machine: &Machine, directory: &str) -> Self {
        Self {
            vendor: machine.hex(&format!("{directory}/vendor")),
            device: machine.hex(&format!("{directory}/device")),
            subsystem_vendor: machine.hex(&format!("{directory}/subsystem_vendor")),
            subsystem_device: machine.hex(&format!("{directory}/subsystem_device")),
            class: machine.hex(&format!("{directory}/class")),
            revision: machine.hex(&format!("{directory}/revision")),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.vendor.is_none() && self.device.is_none() && self.class.is_none()
    }

    pub fn vendor_text(&self) -> Option<String> {
        let vendor = self.vendor?;
        Some(match ids::pci_vendor(vendor) {
            Some(name) => format!("{name} (0x{})", format::hex16(vendor)),
            None => format!("0x{}", format::hex16(vendor)),
        })
    }

    pub fn pair_text(&self) -> Option<String> {
        Some(format!(
            "{}:{}",
            format::hex16(self.vendor?),
            format::hex16(self.device?)
        ))
    }

    pub fn class_text(&self) -> Option<String> {
        let class = self.class?;
        Some(format!("{} (0x{class:06x})", ids::pci_class(class)))
    }

    pub fn subsystem_text(&self) -> Option<String> {
        let vendor = self.subsystem_vendor?;
        let device = self.subsystem_device?;
        // A function with no subsystem of its own reads as all zeroes, which is
        // the bus saying there is none rather than a subsystem numbered zero.
        if vendor == 0 && device == 0 {
            return None;
        }
        let pair = format!("{}:{}", format::hex16(vendor), format::hex16(device));
        Some(match ids::pci_vendor(vendor) {
            Some(name) => format!("{pair} ({name})"),
            None => pair,
        })
    }
}

/// Returns the PCI bus address from uevent's PCI_SLOT_NAME (present even for driverless/hidden
/// functions), falling back to the directory name if uevent is missing.
pub fn pci_address(machine: &Machine, directory: &str, fallback: &str) -> String {
    machine
        .uevent_value(&format!("{directory}/uevent"), "PCI_SLOT_NAME")
        .unwrap_or_else(|| fallback.to_owned())
}

pub fn pci_rows(group: &mut Group, machine: &Machine, directory: &str, identity: &PciIdentity) {
    group.maybe(crate::locale::label("Vendor"), identity.vendor_text());
    group.maybe(crate::locale::label("Device ID"), identity.pair_text());
    group.optional(crate::locale::label("Subsystem"), identity.subsystem_text());
    group.optional(
        crate::locale::label("Revision"),
        identity
            .revision
            .map(|revision| format!("0x{revision:02x}")),
    );
    group.maybe(crate::locale::label("Class"), identity.class_text());
    group.maybe(
        crate::locale::label("Driver"),
        machine.link_name(&format!("{directory}/driver")),
    );
    group.optional(
        crate::locale::label("Kernel module"),
        machine.uevent_value(&format!("{directory}/uevent"), "DRIVER"),
    );
    group.optional(
        crate::locale::label("IRQ"),
        machine
            .number(&format!("{directory}/irq"))
            .filter(|irq| *irq > 0)
            .map(|irq| irq.to_string()),
    );
    group.optional(
        crate::locale::label("NUMA node"),
        machine
            .signed(&format!("{directory}/numa_node"))
            .filter(|node| *node >= 0)
            .map(|node| node.to_string()),
    );
    link_rows(group, machine, directory);
}

/// Reading sysfs link files on a D3cold PCI device wakes it from power saving, so check power_state
/// first.
pub fn link_rows(group: &mut Group, machine: &Machine, directory: &str) {
    let state = machine.line(&format!("{directory}/power_state"));
    group.optional(crate::locale::label("Power state"), state.clone());
    match state.as_deref() {
        Some(state) if state != "D0" => {
            group.row(
                crate::locale::label("Link"),
                "Not read while the device is asleep",
            );
        }
        _ => group.optional(crate::locale::label("Link"), link_text(machine, directory)),
    }
}

/// Formats current PCIe link speed/width alongside slot maximum capability so downgraded links
/// (e.g. x4 in an x16 slot) are surfaced.
fn link_text(machine: &Machine, directory: &str) -> Option<String> {
    let current_speed = machine.line(&format!("{directory}/current_link_speed"));
    let current_width = machine.number(&format!("{directory}/current_link_width"));
    let maximum_speed = machine.line(&format!("{directory}/max_link_speed"));
    let maximum_width = machine.number(&format!("{directory}/max_link_width"));
    let current = describe_link(current_speed.as_deref(), current_width)?;
    match describe_link(maximum_speed.as_deref(), maximum_width) {
        Some(maximum) if maximum != current => Some(format!("{current}, of a possible {maximum}")),
        _ => Some(current),
    }
}

fn describe_link(speed: Option<&str>, width: Option<u64>) -> Option<String> {
    match (speed, width) {
        (Some(speed), Some(width)) => Some(format!("{speed} x{width}")),
        (Some(speed), None) => Some(speed.to_owned()),
        (None, Some(width)) => Some(format!("x{width}")),
        (None, None) => None,
    }
}

/// Older drivers and NVMe expose hwmon* directly under device/ rather than device/hwmon/.
pub fn hwmon_directories(machine: &Machine, device: &str) -> Vec<String> {
    let mut directories: Vec<String> = machine
        .entries_starting(&format!("{device}/hwmon"), "hwmon")
        .into_iter()
        .map(|name| format!("{device}/hwmon/{name}"))
        .collect();
    directories.extend(
        machine
            .entries_starting(device, "hwmon")
            .into_iter()
            .filter(|name| *name != "hwmon")
            .map(|name| format!("{device}/{name}")),
    );
    directories
}

/// One `sysfs` size, which is counted in 512-byte sectors whatever the device's
/// own block size is.
pub const SECTOR_BYTES: u64 = 512;

pub fn list(items: &[String], most: usize) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    if items.len() <= most {
        return Some(items.join(", "));
    }
    let shown = items[..most].join(", ");
    Some(format!("{shown} and {} more", items.len() - most))
}

#[cfg(test)]
mod tests {
    use super::{link_text, list, pci_address, PciIdentity};
    use crate::scratch::{value, Scratch};
    use seeddesk_app_drawing::widget_source;

    fn card(scratch: &Scratch) {
        scratch.write("sys/devices/card/vendor", "0x1002\n");
        scratch.write("sys/devices/card/device", "0x1234\n");
        scratch.write("sys/devices/card/subsystem_vendor", "0xabcd\n");
        scratch.write("sys/devices/card/subsystem_device", "0x8877\n");
        scratch.write("sys/devices/card/class", "0x030000\n");
        scratch.write("sys/devices/card/revision", "0xc1\n");
    }

    #[test]
    fn a_pci_function_reads_as_the_vendor_and_kind_it_is() {
        let scratch = Scratch::new("util-identity");
        card(&scratch);
        let identity = PciIdentity::read(&scratch.machine(), "sys/devices/card");
        assert!(!identity.is_empty());
        assert_eq!(
            identity.vendor_text().as_deref(),
            Some("AMD (ATI) (0x1002)")
        );
        assert_eq!(identity.pair_text().as_deref(), Some("1002:1234"));
        assert_eq!(
            identity.class_text().as_deref(),
            Some("VGA display controller (0x030000)")
        );
        assert_eq!(identity.subsystem_text().as_deref(), Some("abcd:8877"));
    }

    #[test]
    fn a_function_with_nothing_written_about_it_says_so() {
        let scratch = Scratch::new("util-empty");
        scratch.directory("sys/devices/card");
        let identity = PciIdentity::read(&scratch.machine(), "sys/devices/card");
        assert!(identity.is_empty());
        assert_eq!(identity.vendor_text(), None);
        assert_eq!(identity.pair_text(), None);
        assert_eq!(identity.class_text(), None);
        assert_eq!(identity.subsystem_text(), None);
    }

    #[test]
    fn a_function_with_no_subsystem_of_its_own_is_not_given_one() {
        let scratch = Scratch::new("util-nosubsystem");
        card(&scratch);
        scratch.write("sys/devices/card/subsystem_vendor", "0x0000\n");
        scratch.write("sys/devices/card/subsystem_device", "0x0000\n");
        let identity = PciIdentity::read(&scratch.machine(), "sys/devices/card");
        assert_eq!(identity.subsystem_text(), None);
    }

    #[test]
    fn an_address_comes_from_the_uevent_and_falls_back_to_the_directory() {
        let scratch = Scratch::new("util-address");
        scratch.write("sys/devices/card/uevent", "PCI_SLOT_NAME=0000:c5:00.0\n");
        scratch.directory("sys/devices/other");
        let machine = scratch.machine();
        assert_eq!(
            pci_address(&machine, "sys/devices/card", "card0"),
            "0000:c5:00.0"
        );
        assert_eq!(
            pci_address(&machine, "sys/devices/other", "0000:01:00.0"),
            "0000:01:00.0"
        );
    }

    #[test]
    fn a_sleeping_device_is_left_asleep_rather_than_woken_for_a_reading() {
        let scratch = Scratch::new("util-asleep");
        scratch.write("sys/devices/card/power_state", "D3cold\n");
        scratch.write("sys/devices/card/current_link_speed", "2.5 GT/s PCIe\n");
        scratch.write("sys/devices/card/current_link_width", "4\n");
        let machine = scratch.machine();
        let mut group = crate::report::Group::new("Card", widget_source!(Definition));
        super::link_rows(&mut group, &machine, "sys/devices/card");
        assert_eq!(value(&group, "Power state"), "D3cold");
        assert_eq!(value(&group, "Link"), "Not read while the device is asleep");

        let awake = Scratch::new("util-awake");
        awake.write("sys/devices/card/power_state", "D0\n");
        awake.write("sys/devices/card/current_link_speed", "2.5 GT/s PCIe\n");
        awake.write("sys/devices/card/current_link_width", "4\n");
        let mut group = crate::report::Group::new("Card", widget_source!(Definition));
        super::link_rows(&mut group, &awake.machine(), "sys/devices/card");
        assert_eq!(value(&group, "Link"), "2.5 GT/s PCIe x4");
    }

    #[test]
    fn a_link_that_negotiated_down_says_both_what_it_is_and_what_it_could_be() {
        let scratch = Scratch::new("util-link");
        scratch.write("sys/devices/card/current_link_speed", "2.5 GT/s PCIe\n");
        scratch.write("sys/devices/card/current_link_width", "4\n");
        scratch.write("sys/devices/card/max_link_speed", "16.0 GT/s PCIe\n");
        scratch.write("sys/devices/card/max_link_width", "16\n");
        let machine = scratch.machine();
        assert_eq!(
            link_text(&machine, "sys/devices/card").as_deref(),
            Some("2.5 GT/s PCIe x4, of a possible 16.0 GT/s PCIe x16")
        );
    }

    #[test]
    fn a_link_running_at_its_full_speed_is_said_once() {
        let scratch = Scratch::new("util-link-full");
        scratch.write("sys/devices/card/current_link_speed", "16.0 GT/s PCIe\n");
        scratch.write("sys/devices/card/current_link_width", "16\n");
        scratch.write("sys/devices/card/max_link_speed", "16.0 GT/s PCIe\n");
        scratch.write("sys/devices/card/max_link_width", "16\n");
        let machine = scratch.machine();
        assert_eq!(
            link_text(&machine, "sys/devices/card").as_deref(),
            Some("16.0 GT/s PCIe x16")
        );
        assert_eq!(link_text(&machine, "sys/devices/nothing"), None);
    }

    #[test]
    fn sensors_are_found_in_both_places_a_driver_may_have_put_them() {
        let scratch = Scratch::new("util-hwmon");
        scratch.write("sys/devices/card/hwmon/hwmon5/temp1_input", "48750\n");
        scratch.write("sys/devices/disk/hwmon2/temp1_input", "41850\n");
        let machine = scratch.machine();
        assert_eq!(
            super::hwmon_directories(&machine, "sys/devices/card"),
            vec!["sys/devices/card/hwmon/hwmon5"]
        );
        assert_eq!(
            super::hwmon_directories(&machine, "sys/devices/disk"),
            vec!["sys/devices/disk/hwmon2"]
        );
        assert!(super::hwmon_directories(&machine, "sys/devices/none").is_empty());
    }

    #[test]
    fn a_long_list_is_cut_with_the_rest_counted() {
        let items: Vec<String> = (0..9).map(|index| format!("m{index}")).collect();
        assert_eq!(list(&items, 3).as_deref(), Some("m0, m1, m2 and 6 more"));
        assert_eq!(
            list(&items[..2], 3).as_deref(),
            Some("m0, m1"),
            "a short list is said in full"
        );
        assert_eq!(list(&[], 3), None);
    }
}
