//! The first page: the few lines somebody wants when they open a hardware
//! inspector without a particular question.
//!
//! Nothing is read here that is not read elsewhere in more detail. This page
//! exists because the answer to "what is this machine" should not require
//! walking fourteen other pages first, and because the sidebar's own summaries
//! are one line each and this is where they are gathered.

use crate::format;
use crate::machine::Machine;
use crate::probe::cpu::CpuInfo;
use crate::probe::util;
use crate::probe::{displays, graphics, memory, network, pci, sound, storage, system, usb};
use crate::report::{Category, Group, Report, Tone};
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;

pub const IDENTITY: WidgetSource = widget_source!(Definition);
pub const HARDWARE: WidgetSource = widget_source!(Definition);
pub const DEVICES: WidgetSource = widget_source!(Definition);

/// Builds the Overview from the already-built report so the processor summary is reused instead of
/// reading every core's sysfs caches twice (the main window-open cost).
pub fn category(machine: &Machine, cpu: &CpuInfo, report: &Report) -> Category {
    let mut category = Category::new("overview", crate::locale::label("Overview"));
    category.add(identity(machine, cpu));
    category.add(hardware(machine, report));
    category.add(devices(machine));
    category.set_summary(
        system::dmi(machine, "product_name")
            .or_else(|| machine.line("proc/sys/kernel/hostname"))
            .map(crate::locale::Label::from)
            .unwrap_or_else(|| crate::locale::label("This machine")),
    );
    category
}

pub fn identity(machine: &Machine, cpu: &CpuInfo) -> Group {
    let mut group = Group::new(crate::locale::label("This machine"), IDENTITY);
    group.optional(
        crate::locale::label("Model"),
        match (
            system::dmi(machine, "sys_vendor"),
            system::dmi(machine, "product_name"),
        ) {
            (Some(vendor), Some(product)) => Some(format!("{vendor} {product}")),
            (None, Some(product)) => Some(product),
            (Some(vendor), None) => Some(vendor),
            (None, None) => None,
        },
    );
    group.optional(
        crate::locale::label("Board"),
        system::dmi(machine, "board_name"),
    );
    group.optional(
        crate::locale::label("Operating system"),
        system::os_release(machine, "PRETTY_NAME").or_else(|| system::os_release(machine, "NAME")),
    );
    group.optional(
        crate::locale::label("Kernel"),
        machine.line("proc/sys/kernel/osrelease").map(|release| {
            crate::locale::label_with_detail(
                "Linux kernel on {architecture}.",
                &[("architecture", std::env::consts::ARCH)],
                format!("Linux {release} on {}", std::env::consts::ARCH),
                release,
            )
        }),
    );
    group.optional(
        crate::locale::label("Host name"),
        machine.line("proc/sys/kernel/hostname"),
    );
    group.optional(
        crate::locale::label("Uptime"),
        system::uptime(machine).map(format::duration),
    );
    group.optional(
        crate::locale::label("Firmware"),
        match (
            system::dmi(machine, "bios_vendor"),
            system::dmi(machine, "bios_version"),
        ) {
            (Some(vendor), Some(version)) => Some(format!("{vendor} {version}")),
            (None, Some(version)) => Some(version),
            _ => None,
        },
    );
    group.optional(
        crate::locale::label("Running under"),
        system::hypervisor(machine, cpu),
    );
    group
}

pub fn hardware(machine: &Machine, report: &Report) -> Group {
    let mut group = Group::new(crate::locale::label("Hardware"), HARDWARE);
    if let Some(processor) = report
        .position("processor")
        .and_then(|index| report.categories.get(index))
    {
        group.row(crate::locale::label("Processor"), processor.summary_label());
    }
    let memory_info = memory::MemInfo::read(machine);
    if let Some(total) = memory_info.bytes("MemTotal") {
        match memory_info.bytes("MemAvailable") {
            Some(available) => {
                let used = total.saturating_sub(available);
                group.bar(
                    crate::locale::label("Memory"),
                    crate::locale::label_message_raw(
                        "{used} of {total} in use",
                        &[
                            ("used", &(format::bytes(used)).to_string()),
                            ("total", &(format::bytes(total)).to_string()),
                        ],
                        format!(
                            "{used} of {total} in use",
                            used = format::bytes(used),
                            total = format::bytes(total)
                        ),
                    ),
                    used as f64 / total.max(1) as f64,
                );
            }
            None => group.row(crate::locale::label("Memory"), format::bytes(total)),
        }
    }
    let cards = graphics::cards(machine);
    for card in &cards {
        group.row(
            if cards.len() == 1 {
                crate::locale::label("Graphics")
            } else {
                crate::locale::label_message_raw(
                    "Graphics ({card})",
                    &[("card", &(card).to_string())],
                    format!("Graphics ({card})"),
                )
            },
            graphics::adapter_name(machine, card),
        );
    }
    let connected = displays::connected(machine);
    for connector in &connected {
        group.row(
            crate::locale::label("Display"),
            displays::one_line(machine, connector),
        );
    }
    for drive in storage::drives(machine) {
        let title = storage::drive_name(machine, &drive);
        let capacity = storage::capacity(machine, &drive)
            .map(format::disk_capacity)
            .unwrap_or_else(|| crate::report::ABSENT.to_owned());
        group.row(
            crate::locale::label_message_raw(
                "Drive {drive}",
                &[("drive", &(drive).to_string())],
                format!("Drive {drive}"),
            ),
            format!("{title}, {capacity}"),
        );
    }
    let up: Vec<String> = network::interfaces(machine)
        .into_iter()
        .filter(|name| {
            name != "lo"
                && machine
                    .line(&format!("sys/class/net/{name}/operstate"))
                    .as_deref()
                    == Some("up")
        })
        .collect();
    group.optional(crate::locale::label("Network up"), util::list(&up, 4));
    if !group.rows.is_empty() {
        if let Some(readiness) = report
            .position("readiness")
            .and_then(|index| report.categories.get(index))
        {
            let tone = if readiness
                .groups
                .iter()
                .any(|group| group.rows.iter().any(|row| row.tone == Tone::Bad))
            {
                Tone::Bad
            } else {
                Tone::Good
            };
            group.linked(
                crate::locale::label("Drivers and firmware"),
                readiness.summary_label(),
                tone,
                "readiness",
            );
        }
    }
    group
}

pub fn devices(machine: &Machine) -> Group {
    let mut group = Group::new(crate::locale::label("Devices"), DEVICES);
    let counts = [
        ("PCI functions", pci::functions(machine).len()),
        (
            "USB devices",
            usb::devices(machine)
                .iter()
                .filter(|name| !name.starts_with("usb"))
                .count(),
        ),
        ("Network interfaces", network::interfaces(machine).len()),
        ("Block devices", machine.entries("sys/block").len()),
        ("Sound cards", sound::cards(machine).len()),
        ("Input devices", crate::probe::input::devices(machine).len()),
        (
            "Monitoring chips",
            machine.entries_starting("sys/class/hwmon", "hwmon").len(),
        ),
    ];
    for (label, count) in counts {
        if count > 0 {
            group.row(crate::locale::label(label), count.to_string());
        }
    }
    group
}

#[cfg(test)]
mod tests {
    use super::category;
    use crate::machine::Machine;
    use crate::probe::cpu::CpuInfo;
    use crate::scratch::{value, Scratch};

    fn built(scratch: &Scratch) -> (Machine, CpuInfo, crate::report::Report) {
        let machine = scratch.machine();
        let cpu = CpuInfo::read(&machine);
        let report = crate::probe::report(&machine);
        (machine, cpu, report)
    }

    fn desktop(name: &str) -> Scratch {
        let scratch = Scratch::new(&format!("overview-{name}"));
        scratch.write_all(&[
            (
                "sys/class/dmi/id/sys_vendor",
                "Example Computers Co., Ltd.\n",
            ),
            ("sys/class/dmi/id/product_name", "EX-1234\n"),
            ("sys/class/dmi/id/board_name", "Example Board X1 WIFI\n"),
            ("etc/os-release", "PRETTY_NAME=\"Linux Mint 22.3\"\n"),
            ("proc/sys/kernel/osrelease", "7.0.0-30-generic\n"),
            ("proc/sys/kernel/hostname", "workshop\n"),
            ("proc/uptime", "3600.00 1000.00\n"),
            (
                "proc/meminfo",
                "MemTotal: 8388608 kB\nMemAvailable: 4194304 kB\n",
            ),
            (
                "proc/cpuinfo",
                "processor\t: 0\nmodel name\t: A Test Processor\n",
            ),
            ("sys/class/drm/card0/device/vendor", "0x1002\n"),
            ("sys/class/drm/card0/device/uevent", "DRIVER=amdgpu\n"),
            ("sys/class/drm/card0-DP-1/status", "connected\n"),
            ("sys/class/drm/card0-DP-1/modes", "3440x1440\n"),
            ("sys/block/nvme0n1/size", "3907029168\n"),
            (
                "sys/block/nvme0n1/device/model",
                "Acme SSD Rapid 9000 2TB\n",
            ),
            ("sys/class/net/enp1s0/operstate", "up\n"),
            ("sys/class/net/lo/operstate", "unknown\n"),
        ]);
        scratch.directory("sys/bus/pci/devices/0000:00:00.0");
        scratch
    }

    #[test]
    fn the_first_page_answers_what_this_machine_is() {
        let scratch = desktop("identity");
        let (machine, cpu, report) = built(&scratch);
        let category = category(&machine, &cpu, &report);
        assert_eq!(category.id, "overview");
        assert_eq!(category.summary, "EX-1234");
        let identity = &category.groups[0];
        assert_eq!(
            value(identity, "Model"),
            "Example Computers Co., Ltd. EX-1234"
        );
        assert_eq!(value(identity, "Operating system"), "Linux Mint 22.3");
        assert!(value(identity, "Kernel").starts_with("Linux 7.0.0-30-generic on "));
        assert_eq!(value(identity, "Uptime"), "1 h 0 min");
    }

    #[test]
    fn the_first_page_answers_what_is_in_it() {
        let scratch = desktop("hardware");
        let (machine, cpu, report) = built(&scratch);
        let category = category(&machine, &cpu, &report);
        let hardware = &category.groups[1];
        assert_eq!(value(hardware, "Processor"), "A Test Processor");
        assert_eq!(value(hardware, "Memory"), "4.0 GiB of 8.0 GiB in use");
        assert_eq!(value(hardware, "Graphics"), "AMD (ATI) display adapter");
        assert_eq!(value(hardware, "Display"), "DP-1: offers 3440x1440");
        assert_eq!(
            value(hardware, "Drive nvme0n1"),
            "Acme SSD Rapid 9000 2TB, 2.0 TB (1.8 TiB)"
        );
        assert_eq!(
            value(hardware, "Network up"),
            "enp1s0",
            "the loopback is not a network somebody is on"
        );
    }

    #[test]
    fn the_first_page_counts_everything_else() {
        let scratch = desktop("devices");
        let (machine, cpu, report) = built(&scratch);
        let category = category(&machine, &cpu, &report);
        let devices = &category.groups[2];
        assert_eq!(value(devices, "PCI functions"), "1");
        assert_eq!(value(devices, "Network interfaces"), "2");
        assert_eq!(value(devices, "Block devices"), "1");
        assert!(
            !devices.rows.iter().any(|row| row.label == "Sound cards"),
            "a machine with no sound cards is not given a count of zero"
        );
    }

    #[test]
    fn overview_localizes_processor_summary_and_links_readiness() {
        use seeddesk_app_services::regional;
        let scratch = desktop("localized-overview");
        scratch.write(
            "proc/cpuinfo",
            "processor\t: 0\nmodel name\t: Test CPU\n\nprocessor\t: 1\nmodel name\t: Test CPU\n",
        );
        let (machine, cpu, report) = built(&scratch);
        let category = category(&machine, &cpu, &report);
        let hardware = &category.groups[1];
        let processor = crate::scratch::row(hardware, "Processor");
        regional::with_preferences(&crate::scratch::german(), || {
            assert!(
                processor.display_value().starts_with("Prozessor mit"),
                "overview processor value should follow the active language: {}",
                processor.display_value()
            );
        });
        let readiness = crate::scratch::row(hardware, "Drivers and firmware");
        assert_eq!(readiness.target, Some("readiness"));
    }

    #[test]
    fn a_machine_that_says_nothing_has_no_overview() {
        let scratch = Scratch::new("overview-none");
        let (machine, cpu, report) = built(&scratch);
        let category = category(&machine, &cpu, &report);
        assert!(category.groups.is_empty());
    }
}
