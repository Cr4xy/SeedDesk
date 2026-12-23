//! The graphics adapters: what they are, what memory they have, and how hard
//! they are working.
//!
//! What a card publishes is entirely up to its driver. `amdgpu` writes its
//! video memory, its occupancy, and its firmware versions into `sysfs`; `i915`
//! writes almost none of that; the proprietary NVIDIA driver writes none of it
//! at all. So every reading below is optional, and a card that says nothing but
//! its PCI identity is still described by that.

use crate::format;
use crate::machine::Machine;
use crate::probe::util::{self, PciIdentity};
use crate::report::{Category, Group, Tone};
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;

pub const ADAPTER: WidgetSource = widget_source!(Definition);
pub const SUBSYSTEM: WidgetSource = widget_source!(Definition);

pub fn category(machine: &Machine) -> Category {
    let mut category = Category::new("graphics", crate::locale::label("Graphics"));
    let cards = cards(machine);
    for card in &cards {
        category.add(adapter(machine, card));
    }
    category.add(subsystem(machine, &cards));
    category.set_summary(match cards.len() {
        0 => crate::locale::label("Graphics"),
        1 => summary(machine, &cards[0]).into(),
        count => crate::locale::label_message_raw(
            "{count} adapters",
            &[("count", &(count).to_string())],
            format!("{count} adapters"),
        ),
    });
    category
}

fn summary(machine: &Machine, card: &str) -> String {
    let directory = format!("sys/class/drm/{card}/device");
    let identity = PciIdentity::read(machine, &directory);
    let driver = machine
        .link_name(&format!("{directory}/driver"))
        .or_else(|| machine.uevent_value(&format!("{directory}/uevent"), "DRIVER"));
    match (vendor_name(&identity), driver) {
        (Some(vendor), Some(driver)) => format!("{vendor} \u{b7} {driver}"),
        (Some(vendor), None) => vendor,
        (None, Some(driver)) => driver,
        (None, None) => card.to_owned(),
    }
}

/// Returns DRM cards in kernel-numbered order; /sys/class/drm mixes cards with connectors (e.g.
/// card0-DP-1), so cards are the entries without a hyphen.
pub fn cards(machine: &Machine) -> Vec<String> {
    machine
        .entries_starting("sys/class/drm", "card")
        .into_iter()
        .filter(|name| name["card".len()..].chars().all(|c| c.is_ascii_digit()))
        .collect()
}

fn vendor_name(identity: &PciIdentity) -> Option<String> {
    let vendor = identity.vendor?;
    crate::ids::pci_vendor(vendor).map(str::to_owned)
}

/// Reads only the adapter's display name for the overview, avoiding the duplicate VRAM, sensor, and
/// connector sysfs reads of adapter().
pub fn adapter_name(machine: &Machine, card: &str) -> String {
    let identity = PciIdentity::read(machine, &format!("sys/class/drm/{card}/device"));
    vendor_name(&identity).map_or_else(
        || "Display adapter".to_owned(),
        |vendor| format!("{vendor} display adapter"),
    )
}

pub fn adapter(machine: &Machine, card: &str) -> Group {
    let directory = format!("sys/class/drm/{card}/device");
    let identity = PciIdentity::read(machine, &directory);
    let address = util::pci_address(machine, &directory, card);
    let title = vendor_name(&identity).map_or_else(
        || "Display adapter".to_owned(),
        |vendor| format!("{vendor} display adapter"),
    );
    let mut group = Group::new(title, ADAPTER).noted(format!("{card} \u{b7} {address}"));
    group.row(crate::locale::label("Card"), card);
    group.row(crate::locale::label("Bus address"), address);
    util::pci_rows(&mut group, machine, &directory, &identity);
    group.optional(
        crate::locale::label("Primary adapter"),
        machine
            .flag(&format!("{directory}/boot_vga"))
            .map(|primary| {
                if primary {
                    crate::locale::label("Yes")
                } else {
                    crate::locale::label("No")
                }
            }),
    );

    // Video memory, which only some drivers publish.
    memory_row(&mut group, machine, &directory, "Video memory", "vram");
    memory_row(
        &mut group,
        machine,
        &directory,
        "Video memory the processor can see",
        "vis_vram",
    );
    memory_row(
        &mut group,
        machine,
        &directory,
        "Graphics translation table",
        "gtt",
    );
    if let Some(busy) = machine.number(&format!("{directory}/gpu_busy_percent")) {
        let fraction = busy as f64 / 100.0;
        group.bar(
            crate::locale::label("Busy"),
            format::percent(fraction),
            fraction,
        );
    }
    group.optional(
        crate::locale::label("Video engine busy"),
        machine
            .number(&format!("{directory}/vcn_busy_percent"))
            .map(|busy| format::percent(busy as f64 / 100.0)),
    );
    group.optional(
        crate::locale::label("Performance level"),
        machine.line(&format!("{directory}/power_dpm_force_performance_level")),
    );
    group.optional(
        crate::locale::label("Power profile"),
        machine.line(&format!("{directory}/power_dpm_state")),
    );
    group.optional(
        crate::locale::label("Video BIOS"),
        machine.line(&format!("{directory}/vbios_version")),
    );
    group.optional(
        crate::locale::label("Firmware"),
        machine.line(&format!("{directory}/fw_version")),
    );

    // Whatever the card's own sensors say, which is where a graphics card's
    // temperature really lives.
    for sensors in util::hwmon_directories(machine, &directory) {
        for index in 1..=3 {
            let Some(temp) = machine.signed(&format!("{sensors}/temp{index}_input")) else {
                continue;
            };
            let formatted = format::millidegrees(temp);
            let label = machine.line(&format!("{sensors}/temp{index}_label"));
            match label.as_deref().map(str::to_ascii_lowercase).as_deref() {
                Some("edge") => group.row(crate::locale::label("Temperature"), formatted),
                Some("junction") => {
                    group.row(crate::locale::label("Junction temperature"), formatted)
                }
                Some("mem" | "memory") => {
                    group.row(crate::locale::label("Memory temperature"), formatted)
                }
                Some(_) => group.explained(
                    label.unwrap_or_default(),
                    formatted,
                    Tone::Normal,
                    crate::help::sensor("temp"),
                ),
                None if index == 1 => group.row(crate::locale::label("Temperature"), formatted),
                None => group.explained(
                    format!("temp{index}"),
                    formatted,
                    Tone::Normal,
                    crate::help::sensor("temp"),
                ),
            }
        }
        group.optional(
            crate::locale::label("Fan"),
            machine
                .number(&format!("{sensors}/fan1_input"))
                .map(|rpm| format!("{rpm} rpm")),
        );
        group.optional(
            crate::locale::label("Power draw"),
            machine
                .signed(&format!("{sensors}/power1_average"))
                .or_else(|| machine.signed(&format!("{sensors}/power1_input")))
                .map(format::microwatts),
        );
        group.optional(
            crate::locale::label("Power cap"),
            machine
                .signed(&format!("{sensors}/power1_cap"))
                .map(format::microwatts),
        );
        group.optional(
            crate::locale::label("Core clock"),
            machine
                .number(&format!("{sensors}/freq1_input"))
                .map(|hertz| format::kilohertz(hertz / 1000)),
        );
        group.optional(
            crate::locale::label("Memory clock"),
            machine
                .number(&format!("{sensors}/freq2_input"))
                .map(|hertz| format::kilohertz(hertz / 1000)),
        );
    }

    let connectors = super::displays::connectors_of(machine, card);
    let connected = connectors
        .iter()
        .filter(|connector| {
            machine
                .line(&format!("sys/class/drm/{connector}/status"))
                .as_deref()
                == Some("connected")
        })
        .count();
    if !connectors.is_empty() {
        group.row(
            crate::locale::label("Outputs"),
            crate::locale::label_message_raw(
                "{connected} of {total} connected",
                &[
                    ("connected", &(connected).to_string()),
                    ("total", &(connectors.len()).to_string()),
                ],
                format!("{connected} of {total} connected", total = connectors.len()),
            ),
        );
    }
    group
}

fn memory_row(
    group: &mut Group,
    machine: &Machine,
    directory: &str,
    label: &'static str,
    kind: &str,
) {
    let total = machine.number(&format!("{directory}/mem_info_{kind}_total"));
    let used = machine.number(&format!("{directory}/mem_info_{kind}_used"));
    match (total, used) {
        (Some(total), Some(used)) if total > 0 => group.bar(
            crate::locale::label(label),
            crate::locale::label_message_raw(
                "{used} of {total}",
                &[
                    ("used", &(format::bytes(used)).to_string()),
                    ("total", &(format::bytes(total)).to_string()),
                ],
                format!(
                    "{used} of {total}",
                    used = format::bytes(used),
                    total = format::bytes(total)
                ),
            ),
            used as f64 / total as f64,
        ),
        (Some(total), _) => group.row(crate::locale::label(label), format::bytes(total)),
        (None, _) => {}
    }
}

pub fn subsystem(machine: &Machine, cards: &[String]) -> Group {
    let mut group = Group::new(crate::locale::label("Direct Rendering Manager"), SUBSYSTEM);
    if !cards.is_empty() {
        group.row(crate::locale::label("Cards"), cards.len().to_string());
    }
    let render = machine.entries_starting("sys/class/drm", "renderD");
    if !render.is_empty() {
        group.row(crate::locale::label("Render nodes"), render.join(", "));
    }
    group.optional(
        crate::locale::label("Version"),
        machine.line("sys/class/drm/version"),
    );
    group.optional(
        crate::locale::label("Framebuffer devices"),
        util::list(&machine.entries_starting("sys/class/graphics", "fb"), 8),
    );
    group.optional(
        crate::locale::label("Compute devices"),
        util::list(&machine.entries_starting("sys/class/accel", "accel"), 8),
    );
    group
}

#[cfg(test)]
mod tests {
    use super::{cards, category};
    use crate::scratch::{value, Scratch};

    fn workstation(name: &str) -> Scratch {
        let scratch = Scratch::new(&format!("graphics-{name}"));
        scratch.write_under(
            "sys/class/drm/card0/device",
            &[
                ("uevent", "DRIVER=amdgpu\nPCI_SLOT_NAME=0000:c5:00.0\n"),
                ("vendor", "0x1002\n"),
                ("device", "0x1234\n"),
                ("class", "0x030000\n"),
                ("boot_vga", "1\n"),
                ("mem_info_vram_total", "17163091968\n"),
                ("mem_info_vram_used", "4290772992\n"),
                ("gpu_busy_percent", "37\n"),
                ("vbios_version", "113-EXT-01\n"),
                ("hwmon/hwmon5/temp1_input", "48750\n"),
                ("hwmon/hwmon5/fan1_input", "1200\n"),
                ("hwmon/hwmon5/power1_average", "65500000\n"),
            ],
        );
        // Including a second adapter with nothing at all to say beyond its identity.
        scratch.write_under(
            "sys/class/drm",
            &[
                ("card0-DP-1/status", "connected\n"),
                ("card0-HDMI-A-1/status", "disconnected\n"),
                ("card1/device/vendor", "0x8086\n"),
                ("card1/device/device", "0x4680\n"),
                ("version", "drm 1.1.0 20060810\n"),
            ],
        );
        scratch.directory("sys/class/drm/renderD128");
        scratch
    }

    #[test]
    fn the_cards_are_the_entries_that_are_not_connectors() {
        let scratch = workstation("cards");
        assert_eq!(cards(&scratch.machine()), vec!["card0", "card1"]);
    }

    #[test]
    fn an_adapter_is_named_for_its_vendor_and_says_what_its_driver_publishes() {
        let scratch = workstation("adapter");
        let category = category(&scratch.machine());
        assert_eq!(category.id, "graphics");
        assert_eq!(category.summary, "2 adapters");
        let card = &category.groups[0];
        assert_eq!(card.title, "AMD (ATI) display adapter");
        assert_eq!(card.note.as_deref(), Some("card0 \u{b7} 0000:c5:00.0"));
        assert_eq!(value(card, "Bus address"), "0000:c5:00.0");
        assert_eq!(value(card, "Class"), "VGA display controller (0x030000)");
        assert_eq!(value(card, "Kernel module"), "amdgpu");
        assert_eq!(value(card, "Primary adapter"), "Yes");
        assert_eq!(value(card, "Video memory"), "4.0 GiB of 16 GiB");
        assert_eq!(value(card, "Busy"), "37%");
        assert_eq!(value(card, "Temperature"), "48.8 \u{b0}C");
        assert_eq!(value(card, "Fan"), "1200 rpm");
        assert_eq!(value(card, "Power draw"), "65.50 W");
        assert_eq!(value(card, "Outputs"), "1 of 2 connected");
    }

    #[test]
    fn an_adapter_whose_driver_publishes_nothing_is_still_described() {
        let scratch = workstation("quiet");
        let category = category(&scratch.machine());
        let card = &category.groups[1];
        assert_eq!(card.title, "Intel display adapter");
        assert_eq!(value(card, "Device ID"), "8086:4680");
        assert!(
            !card.rows.iter().any(|row| row.label == "Video memory"),
            "a driver that publishes no video memory must not be given one"
        );
    }

    #[test]
    fn a_machine_with_one_card_is_summarised_by_that_card() {
        let scratch = Scratch::new("graphics-single");
        scratch.write_under(
            "sys/class/drm/card0/device",
            &[("vendor", "0x1002\n"), ("uevent", "DRIVER=amdgpu\n")],
        );
        let category = category(&scratch.machine());
        assert_eq!(category.summary, "AMD (ATI) \u{b7} amdgpu");
    }

    #[test]
    fn gpu_reads_power1_input_fallback_and_uses_real_temperature_labels() {
        let scratch = Scratch::new("graphics-rdna3-sensors");
        scratch.write_under(
            "sys/class/drm/card0/device",
            &[
                ("vendor", "0x1002\n"),
                ("device", "0x744c\n"),
                ("uevent", "DRIVER=amdgpu\n"),
                ("hwmon/hwmon4/temp1_input", "44000\n"),
                ("hwmon/hwmon4/temp1_label", "edge\n"),
                ("hwmon/hwmon4/temp2_input", "59000\n"),
                ("hwmon/hwmon4/temp2_label", "junction\n"),
                ("hwmon/hwmon4/temp3_input", "51000\n"),
                ("hwmon/hwmon4/temp3_label", "soc\n"),
                ("hwmon/hwmon4/power1_input", "42500000\n"),
            ],
        );
        let category = category(&scratch.machine());
        let card = &category.groups[0];
        assert_eq!(value(card, "Temperature"), "44.0 \u{b0}C");
        assert_eq!(value(card, "Junction temperature"), "59.0 \u{b0}C");
        assert_eq!(value(card, "soc"), "51.0 \u{b0}C");
        assert!(
            !card
                .rows
                .iter()
                .any(|row| row.label == "Memory temperature"),
            "non-memory sensor labels must not be renamed to Memory temperature"
        );
        assert_eq!(value(card, "Power draw"), "42.50 W");
    }

    #[test]
    fn a_machine_with_no_graphics_at_all_has_no_graphics_page() {
        let scratch = Scratch::new("graphics-none");
        let category = category(&scratch.machine());
        assert!(category.groups.is_empty());
    }
}
