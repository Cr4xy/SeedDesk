//! Memory: how much of it there is, what has it, and how it is laid out.

use seeddesk_app_drawing::widget_source;
use std::collections::BTreeMap;

use crate::format;
use crate::machine::Machine;
use crate::report::{Category, Group};
use seeddesk_app_drawing::widget::WidgetSource;

pub const PHYSICAL: WidgetSource = widget_source!(Definition);
pub const SWAP: WidgetSource = widget_source!(Definition);
pub const KERNEL: WidgetSource = widget_source!(Definition);
pub const HUGE_PAGES: WidgetSource = widget_source!(Definition);
pub const LAYOUT: WidgetSource = widget_source!(Definition);

pub fn category(machine: &Machine) -> Category {
    let info = MemInfo::read(machine);
    let mut category = Category::new("memory", crate::locale::label("Memory"));
    category.add(physical(&info));
    category.add(swap(machine, &info));
    category.add(kernel(&info));
    category.add(huge_pages(machine, &info));
    category.add(layout(machine));
    category.set_summary(summary(&info));
    category
}

fn summary(info: &MemInfo) -> crate::locale::Label {
    match info.bytes("MemTotal") {
        Some(total) => match info.bytes("MemAvailable") {
            Some(available) => crate::locale::label_message_raw(
                "{total} · {used} in use",
                &[
                    ("total", &(format::bytes(total)).to_string()),
                    (
                        "used",
                        &(format::bytes(total.saturating_sub(available))).to_string(),
                    ),
                ],
                format!(
                    "{total} · {used} in use",
                    total = format::bytes(total),
                    used = format::bytes(total.saturating_sub(available))
                ),
            ),
            None => format::bytes(total).into(),
        },
        None => crate::locale::label("Memory"),
    }
}

/// Parses /proc/meminfo; entries labeled "kB" are actually kibibytes (1024 B) and are converted to
/// bytes once here.
#[derive(Clone, Debug, Default)]
pub struct MemInfo {
    fields: BTreeMap<String, (u64, bool)>,
    order: Vec<String>,
}

impl MemInfo {
    pub fn read(machine: &Machine) -> Self {
        Self::parse(machine.text("proc/meminfo").unwrap_or_default().as_str())
    }

    pub fn parse(text: &str) -> Self {
        let mut fields = BTreeMap::new();
        let mut order = Vec::new();
        for line in text.lines() {
            let Some((name, rest)) = line.split_once(':') else {
                continue;
            };
            let rest = rest.trim();
            let mut parts = rest.split_whitespace();
            let Some(value) = parts.next().and_then(|value| value.parse::<u64>().ok()) else {
                continue;
            };
            let kibibytes = parts
                .next()
                .is_some_and(|unit| unit.eq_ignore_ascii_case("kB"));
            let name = name.trim().to_owned();
            if fields.insert(name.clone(), (value, kibibytes)).is_none() {
                order.push(name);
            }
        }
        Self { fields, order }
    }

    pub fn bytes(&self, name: &str) -> Option<u64> {
        let (value, kibibytes) = *self.fields.get(name)?;
        Some(if kibibytes {
            value.saturating_mul(1024)
        } else {
            value
        })
    }

    pub fn count(&self, name: &str) -> Option<u64> {
        let (value, kibibytes) = *self.fields.get(name)?;
        (!kibibytes).then_some(value)
    }

    pub fn all(&self) -> impl Iterator<Item = (&str, u64, bool)> {
        self.order.iter().filter_map(move |name| {
            let (value, kibibytes) = *self.fields.get(name)?;
            Some((name.as_str(), value, kibibytes))
        })
    }
}

pub fn physical(info: &MemInfo) -> Group {
    let mut group = Group::new(crate::locale::label("Physical memory"), PHYSICAL);
    let total = info.bytes("MemTotal");
    group.maybe(crate::locale::label("Usable RAM"), total.map(format::bytes));
    if let (Some(total), Some(available)) = (total, info.bytes("MemAvailable")) {
        let used = total.saturating_sub(available);
        let fraction = used as f64 / total.max(1) as f64;
        group.bar(
            crate::locale::label("In use"),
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
            fraction,
        );
        group.row(
            crate::locale::label("Available to a program"),
            format::bytes(available),
        );
    }
    for (label, name) in [
        ("Free", "MemFree"),
        ("Buffers", "Buffers"),
        ("Page cache", "Cached"),
        ("Shared", "Shmem"),
        ("Active", "Active"),
        ("Inactive", "Inactive"),
        ("Anonymous pages", "AnonPages"),
        ("Mapped", "Mapped"),
        ("Dirty", "Dirty"),
        ("Writeback", "Writeback"),
    ] {
        group.optional(
            crate::locale::label(label),
            info.bytes(name).map(format::bytes),
        );
    }
    group
}

pub fn swap(machine: &Machine, info: &MemInfo) -> Group {
    let mut group = Group::new(crate::locale::label("Swap"), SWAP);
    let total = info.bytes("SwapTotal");
    if let (Some(total), Some(free)) = (total, info.bytes("SwapFree")) {
        group.row(crate::locale::label("Total"), format::bytes(total));
        if total > 0 {
            let used = total.saturating_sub(free);
            group.bar(
                crate::locale::label("In use"),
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
            );
        } else {
            group.row(
                crate::locale::label("In use"),
                crate::locale::label("This machine has no swap"),
            );
        }
    } else {
        group.maybe(crate::locale::label("Total"), total.map(format::bytes));
    }
    group.optional(
        crate::locale::label("Cached"),
        info.bytes("SwapCached").map(format::bytes),
    );
    group.optional(
        crate::locale::label("Swappiness"),
        machine.line("proc/sys/vm/swappiness"),
    );
    // `/proc/swaps` is a table with one header line, then one line for each
    // area: its name, its kind, its size and how much of it is used, both in
    // kibibytes.
    if let Some(text) = machine.text("proc/swaps") {
        for line in text.lines().skip(1) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let [name, kind, size, used, ..] = fields.as_slice() else {
                continue;
            };
            let size = size.parse::<u64>().unwrap_or(0).saturating_mul(1024);
            let used = used.parse::<u64>().unwrap_or(0).saturating_mul(1024);
            group.row(
                (*name).to_string(),
                format!(
                    "{kind}, {} of {} in use",
                    format::bytes(used),
                    format::bytes(size)
                ),
            );
        }
    }
    group
}

pub fn kernel(info: &MemInfo) -> Group {
    let mut group = Group::new(crate::locale::label("Kernel memory"), KERNEL);
    for (label, name) in [
        ("Slab", "Slab"),
        ("Slab, reclaimable", "SReclaimable"),
        ("Slab, unreclaimable", "SUnreclaim"),
        ("Kernel stacks", "KernelStack"),
        ("Page tables", "PageTables"),
        ("Committed", "Committed_AS"),
        ("Commit limit", "CommitLimit"),
        ("Vmalloc total", "VmallocTotal"),
        ("Vmalloc used", "VmallocUsed"),
        ("Per-CPU", "Percpu"),
        ("Bounce buffers", "Bounce"),
        ("Hardware corrupted", "HardwareCorrupted"),
    ] {
        group.optional(
            crate::locale::label(label),
            info.bytes(name).map(format::bytes),
        );
    }
    group
}

pub fn huge_pages(machine: &Machine, info: &MemInfo) -> Group {
    let mut group = Group::new(crate::locale::label("Huge pages"), HUGE_PAGES);
    group.optional(
        crate::locale::label("Page size"),
        info.bytes("Hugepagesize").map(format::bytes),
    );
    for (label, name) in [
        ("Total", "HugePages_Total"),
        ("Free", "HugePages_Free"),
        ("Reserved", "HugePages_Rsvd"),
        ("Surplus", "HugePages_Surp"),
    ] {
        group.optional(
            crate::locale::label(label),
            info.count(name).map(format::thousands),
        );
    }
    group.optional(
        crate::locale::label("Anonymous huge pages"),
        info.bytes("AnonHugePages").map(format::bytes),
    );
    group.optional(
        crate::locale::label("Transparent huge pages"),
        machine
            .line("sys/kernel/mm/transparent_hugepage/enabled")
            .and_then(|line| selected_option(&line)),
    );
    group
}

pub fn layout(machine: &Machine) -> Group {
    let mut group = Group::new(crate::locale::label("Layout"), LAYOUT);
    group.optional(
        crate::locale::label("Hot-plug block size"),
        machine
            .line("sys/devices/system/memory/block_size_bytes")
            .and_then(|hex| u64::from_str_radix(&hex, 16).ok())
            .map(format::bytes),
    );
    for node in machine.entries_starting("sys/devices/system/node", "node") {
        let info = MemInfo::parse(
            machine
                .text(&format!("sys/devices/system/node/{node}/meminfo"))
                .unwrap_or_default()
                .as_str(),
        );
        // NUMA node meminfo prefixes fields with the node number (e.g. "Node 0 MemTotal").
        let total = node_amount(&info, "MemTotal");
        let free = node_amount(&info, "MemFree");
        match (total, free) {
            (Some(total), Some(free)) => group.row(
                node.clone(),
                format!(
                    "{} installed, {} free",
                    format::bytes(total),
                    format::bytes(free)
                ),
            ),
            (Some(total), None) => group.row(node.clone(), format::bytes(total)),
            _ => {}
        }
        group.optional(
            crate::locale::label_message_raw(
                "{node} distances",
                &[("node", &(node).to_string())],
                format!("{node} distances"),
            ),
            machine.line(&format!("sys/devices/system/node/{node}/distance")),
        );
    }
    group
}

/// One field of a node's own `meminfo`, whose names carry the node number.
fn node_amount(info: &MemInfo, field: &str) -> Option<u64> {
    info.all()
        .find(|(name, _, _)| name.ends_with(field))
        .map(|(_, value, kibibytes)| {
            if kibibytes {
                value.saturating_mul(1024)
            } else {
                value
            }
        })
}

/// The chosen option out of a `sysfs` line that lists them all with the current
/// one in square brackets.
fn selected_option(line: &str) -> Option<String> {
    line.split_whitespace()
        .find_map(|word| word.strip_prefix('[')?.strip_suffix(']'))
        .map(str::to_owned)
        .or_else(|| Some(line.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::{category, selected_option, MemInfo};
    use crate::scratch::{value, Scratch};

    const MEMINFO: &str = "\
MemTotal:       65843212 kB
MemFree:         6522312 kB
MemAvailable:   32375480 kB
Buffers:         1281620 kB
Cached:         53076312 kB
SwapCached:            0 kB
SwapTotal:       8388604 kB
SwapFree:        8000000 kB
Dirty:              1024 kB
AnonPages:      28000000 kB
Slab:            4000000 kB
SReclaimable:    3000000 kB
KernelStack:       50000 kB
PageTables:       200000 kB
Committed_AS:   40000000 kB
CommitLimit:    41310210 kB
HugePages_Total:       0
HugePages_Free:        0
Hugepagesize:       2048 kB
";

    fn machine(name: &str) -> Scratch {
        let scratch = Scratch::new(&format!("memory-{name}"));
        scratch.write_all(&[
            ("proc/meminfo", MEMINFO),
            ("proc/sys/vm/swappiness", "60\n"),
            (
                "proc/swaps",
                "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n/swapfile\tfile\t\t8388604\t\t388604\t\t-2\n",
            ),
            (
                "sys/kernel/mm/transparent_hugepage/enabled",
                "always [madvise] never\n",
            ),
            ("sys/devices/system/memory/block_size_bytes", "8000000\n"),
            (
                "sys/devices/system/node/node0/meminfo",
                "Node 0 MemTotal:       65843212 kB\nNode 0 MemFree:         6522312 kB\n",
            ),
            ("sys/devices/system/node/node0/distance", "10\n"),
        ]);
        scratch
    }

    #[test]
    fn meminfo_reads_kibibytes_as_bytes_and_counts_as_counts() {
        let info = MemInfo::parse(MEMINFO);
        assert_eq!(info.bytes("MemTotal"), Some(65_843_212 * 1024));
        assert_eq!(info.bytes("HugePages_Total"), Some(0));
        assert_eq!(
            info.count("HugePages_Total"),
            Some(0),
            "a page count carries no unit"
        );
        assert_eq!(
            info.count("MemTotal"),
            None,
            "an amount of memory is not a count of anything"
        );
        assert_eq!(info.bytes("NotAField"), None);
        assert_eq!(info.all().count(), 19);
    }

    #[test]
    fn the_headline_figure_is_what_is_really_in_use() {
        let scratch = machine("headline");
        let category = category(&scratch.machine());
        assert_eq!(category.id, "memory");
        assert_eq!(category.summary, "63 GiB \u{b7} 32 GiB in use");
        let physical = &category.groups[0];
        assert_eq!(value(physical, "Usable RAM"), "63 GiB");
        assert_eq!(value(physical, "In use"), "32 GiB of 63 GiB");
        assert!(
            physical
                .rows
                .iter()
                .any(|row| row.label == "In use" && row.bar.is_some()),
            "the figure a person reads first has a bar behind it"
        );
        assert_eq!(value(physical, "Available to a program"), "31 GiB");
    }

    #[test]
    fn swap_is_read_in_total_and_area_by_area() {
        let scratch = machine("swap");
        let group = super::swap(&scratch.machine(), &MemInfo::parse(MEMINFO));
        assert_eq!(value(&group, "Total"), "8.0 GiB");
        assert_eq!(value(&group, "In use"), "379 MiB of 8.0 GiB");
        assert_eq!(value(&group, "Swappiness"), "60");
        assert_eq!(
            value(&group, "/swapfile"),
            "file, 379 MiB of 8.0 GiB in use"
        );
    }

    #[test]
    fn a_machine_with_no_swap_says_so_rather_than_dividing_by_nothing() {
        let scratch = Scratch::new("memory-noswap");
        scratch.write(
            "proc/meminfo",
            "MemTotal: 1024 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n",
        );
        let machine = scratch.machine();
        let group = super::swap(&machine, &MemInfo::read(&machine));
        assert_eq!(value(&group, "In use"), "This machine has no swap");
    }

    #[test]
    fn a_nodes_own_amounts_are_found_despite_the_node_number_in_their_names() {
        let scratch = machine("layout");
        let group = super::layout(&scratch.machine());
        assert_eq!(value(&group, "node0"), "63 GiB installed, 6.2 GiB free");
        assert_eq!(value(&group, "Hot-plug block size"), "128 MiB");
    }

    #[test]
    fn the_chosen_option_is_read_out_of_the_list_sysfs_writes() {
        assert_eq!(
            selected_option("always [madvise] never").as_deref(),
            Some("madvise")
        );
        assert_eq!(
            selected_option("[always] madvise never").as_deref(),
            Some("always")
        );
        assert_eq!(
            selected_option("nothing bracketed").as_deref(),
            Some("nothing bracketed"),
            "a line with no choice marked is still worth showing"
        );
    }

    #[test]
    fn a_machine_with_no_meminfo_has_no_memory_page() {
        let scratch = Scratch::new("memory-silent");
        let category = category(&scratch.machine());
        assert!(category.groups.is_empty());
    }
}
