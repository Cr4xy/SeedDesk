//! Lists every PCI function in bus address order so unclaimed functions with no driver are
//! surfaced.

use crate::machine::Machine;
use crate::probe::util::{self, PciIdentity};
use crate::report::{Category, Group};
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;

pub const FUNCTION: WidgetSource = widget_source!(Definition);

/// The most functions described before the rest are left out. A machine with
/// more PCI functions than this is a server backplane rather than a desktop.
const MOST_FUNCTIONS: usize = 192;

pub fn category(machine: &Machine) -> Category {
    let mut category = Category::new("pci", crate::locale::label("PCI devices"));
    let addresses = functions(machine);
    let mut unclaimed = 0;
    for address in addresses.iter().take(MOST_FUNCTIONS) {
        if driver(machine, address).is_none() {
            unclaimed += 1;
        }
        category.add(function(machine, address));
    }
    category.set_summary(match (addresses.len(), unclaimed) {
        (0, _) => crate::locale::label("PCI devices"),
        (count, 0) => crate::locale::label_plural(
            "{count} functions",
            count as u64,
            &[("count", &(count).to_string())],
        ),
        (count, unclaimed) => crate::locale::label_plural(
            "{count} functions · {unclaimed} with no driver",
            count as u64,
            &[
                ("count", &(count).to_string()),
                ("unclaimed", &(unclaimed).to_string()),
            ],
        ),
    });
    category
}

pub fn functions(machine: &Machine) -> Vec<String> {
    machine.entries("sys/bus/pci/devices")
}

pub fn driver(machine: &Machine, address: &str) -> Option<String> {
    machine
        .link_name(&format!("sys/bus/pci/devices/{address}/driver"))
        .or_else(|| {
            machine.uevent_value(&format!("sys/bus/pci/devices/{address}/uevent"), "DRIVER")
        })
}

pub fn function(machine: &Machine, address: &str) -> Group {
    let directory = format!("sys/bus/pci/devices/{address}");
    let identity = PciIdentity::read(machine, &directory);
    let title = match (
        identity.class.map(crate::ids::pci_class),
        identity.vendor.and_then(crate::ids::pci_vendor),
    ) {
        (Some(class), Some(vendor)) => format!("{vendor} {class}"),
        (Some(class), None) => class,
        (None, Some(vendor)) => format!("{vendor} device"),
        (None, None) => format!("PCI function {address}"),
    };
    let mut group = Group::new(title, FUNCTION).noted(address.to_owned());
    group.row(crate::locale::label("Address"), address);
    util::pci_rows(&mut group, machine, &directory, &identity);
    group.optional(
        crate::locale::label("Modalias"),
        machine.line(&format!("{directory}/modalias")),
    );
    group.optional(
        crate::locale::label("Local processors"),
        machine.line(&format!("{directory}/local_cpulist")),
    );
    group
}

#[cfg(test)]
mod tests {
    use super::{category, functions};
    use crate::report::ABSENT;
    use crate::scratch::{value, Scratch};

    fn bus(name: &str) -> Scratch {
        let scratch = Scratch::new(&format!("pci-{name}"));
        let card = "sys/bus/pci/devices/0000:c5:00.0";
        scratch.write_under(
            card,
            &[
                ("vendor", "0x1002\n"),
                ("device", "0x1234\n"),
                ("class", "0x030000\n"),
                ("revision", "0xc1\n"),
                ("irq", "120\n"),
                ("numa_node", "0\n"),
                ("current_link_speed", "16.0 GT/s PCIe\n"),
                ("current_link_width", "16\n"),
                ("uevent", "DRIVER=amdgpu\nPCI_SLOT_NAME=0000:c5:00.0\n"),
            ],
        );
        scratch.link(&format!("{card}/driver"), "../../../bus/pci/drivers/amdgpu");

        scratch.write_under(
            "sys/bus/pci/devices/0000:0a:00.0",
            &[
                ("vendor", "0xabcd\n"),
                ("device", "0x1234\n"),
                ("class", "0x118000\n"),
            ],
        );
        scratch
    }

    #[test]
    fn every_function_is_listed_in_bus_order() {
        let scratch = bus("order");
        assert_eq!(
            functions(&scratch.machine()),
            vec!["0000:0a:00.0", "0000:c5:00.0"]
        );
    }

    #[test]
    fn a_function_is_named_by_its_vendor_and_what_it_is_for() {
        let scratch = bus("named");
        let category = category(&scratch.machine());
        assert_eq!(category.id, "pci");
        assert_eq!(category.summary, "2 functions \u{b7} 1 with no driver");
        let card = &category.groups[1];
        assert_eq!(card.title, "AMD (ATI) VGA display controller");
        assert_eq!(value(card, "Address"), "0000:c5:00.0");
        assert_eq!(value(card, "Driver"), "amdgpu");
        assert_eq!(value(card, "IRQ"), "120");
        assert_eq!(value(card, "NUMA node"), "0");
        assert_eq!(value(card, "Link"), "16.0 GT/s PCIe x16");
    }

    #[test]
    fn a_function_nothing_claimed_says_it_has_no_driver() {
        let scratch = bus("orphan");
        let category = category(&scratch.machine());
        let orphan = &category.groups[0];
        assert_eq!(orphan.title, "Signal processing controller");
        assert_eq!(value(orphan, "Vendor"), "0xabcd");
        assert_eq!(
            value(orphan, "Driver"),
            ABSENT,
            "the row a person came here to read is never left out"
        );
    }

    #[test]
    fn a_machine_with_no_pci_bus_has_no_pci_page() {
        let scratch = Scratch::new("pci-none");
        let category = category(&scratch.machine());
        assert!(category.groups.is_empty());
    }
}
