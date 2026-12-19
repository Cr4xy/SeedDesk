//! The kernel this machine is running, what was asked of it at boot, and the
//! modules it has loaded to reach the hardware.

use crate::format;
use crate::machine::Machine;
use crate::probe::util;
use crate::report::{Category, Group};
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;

pub const IDENTITY: WidgetSource = widget_source!(Definition);
pub const MODULES: WidgetSource = widget_source!(Definition);
pub const LIMITS: WidgetSource = widget_source!(Definition);
pub const DRIVERS: WidgetSource = widget_source!(Definition);

const MOST_MODULES: usize = 12;

pub fn category(machine: &Machine) -> Category {
    let mut category = Category::new("kernel", crate::locale::label("Kernel"));
    category.add(identity(machine));
    category.add(modules(machine));
    category.add(limits(machine));
    category.add(drivers(machine));
    category.set_summary(machine.line("proc/sys/kernel/osrelease").map_or_else(
        || crate::locale::label("Kernel"),
        |release| format!("Linux {release}").into(),
    ));
    category
}

pub fn identity(machine: &Machine) -> Group {
    let mut group = Group::new(crate::locale::label("Kernel"), IDENTITY);
    group.maybe(
        crate::locale::label("Release"),
        machine.line("proc/sys/kernel/osrelease"),
    );
    group.optional(
        crate::locale::label("Type"),
        machine.line("proc/sys/kernel/ostype"),
    );
    group.optional(
        crate::locale::label("Build"),
        machine.line("proc/sys/kernel/version"),
    );
    group.optional(
        crate::locale::label("Version line"),
        machine.line("proc/version"),
    );
    group.optional(
        crate::locale::label("Boot arguments"),
        machine.line("proc/cmdline"),
    );
    group.optional(
        crate::locale::label("Tainted"),
        machine.number("proc/sys/kernel/tainted").map(|taint| {
            if taint == 0 {
                crate::locale::label("No")
            } else {
                crate::locale::label_message_raw(
                    "Yes, flags {flags}",
                    &[("flags", &format!("0x{taint:x}"))],
                    format!("Yes, flags 0x{taint:x}"),
                )
            }
        }),
    );
    group.optional(
        crate::locale::label("Security modules"),
        machine
            .line("sys/kernel/security/lsm")
            .map(|list| list.split(',').collect::<Vec<_>>().join(", ")),
    );
    group
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Module {
    pub name: String,
    pub bytes: u64,
    pub used_by: u64,
}

/// Parses /proc/modules lines (name, byte size, refcount, dependents, state, load address).
pub fn loaded(machine: &Machine) -> Vec<Module> {
    parse_modules(machine.text("proc/modules").unwrap_or_default().as_str())
}

fn parse_modules(text: &str) -> Vec<Module> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let [name, bytes, used_by, ..] = fields.as_slice() else {
                return None;
            };
            Some(Module {
                name: (*name).to_owned(),
                bytes: bytes.parse().unwrap_or(0),
                used_by: used_by.parse().unwrap_or(0),
            })
        })
        .collect()
}

pub fn modules(machine: &Machine) -> Group {
    let mut group = Group::new(crate::locale::label("Loaded modules"), MODULES);
    let mut modules = loaded(machine);
    if modules.is_empty() {
        return group;
    }
    group.row(crate::locale::label("Loaded"), modules.len().to_string());
    let total: u64 = modules.iter().map(|module| module.bytes).sum();
    group.row(crate::locale::label("Memory taken"), format::bytes(total));
    // Sort by size descending so large graphics and filesystem driver stacks surface first.
    modules.sort_by_key(|module| std::cmp::Reverse(module.bytes));
    let biggest: Vec<String> = modules
        .iter()
        .take(MOST_MODULES)
        .map(|module| format!("{} ({})", module.name, format::bytes(module.bytes)))
        .collect();
    group.maybe(
        crate::locale::label("Largest"),
        util::list(&biggest, MOST_MODULES),
    );
    let unused = modules.iter().filter(|module| module.used_by == 0).count();
    group.row(
        crate::locale::label("Used by nothing else"),
        unused.to_string(),
    );
    group
}

pub fn limits(machine: &Machine) -> Group {
    let mut group = Group::new(crate::locale::label("Limits"), LIMITS);
    group.optional(
        crate::locale::label("Highest process number"),
        machine
            .number("proc/sys/kernel/pid_max")
            .map(format::thousands),
    );
    group.optional(
        crate::locale::label("Most threads"),
        machine
            .number("proc/sys/kernel/threads-max")
            .map(format::thousands),
    );
    group.optional(
        crate::locale::label("Most open files"),
        machine
            .number("proc/sys/fs/file-max")
            .map(format::thousands),
    );
    group.optional(
        crate::locale::label("Open files now"),
        machine.line("proc/sys/fs/file-nr").map(|line| {
            line.split_whitespace()
                .next()
                .and_then(|open| open.parse::<u64>().ok())
                .map_or_else(|| line.clone(), format::thousands)
        }),
    );
    group.optional(
        crate::locale::label("Most watched files"),
        machine
            .number("proc/sys/fs/inotify/max_user_watches")
            .map(format::thousands),
    );
    group.optional(
        crate::locale::label("Most memory maps"),
        machine
            .number("proc/sys/vm/max_map_count")
            .map(format::thousands),
    );
    group
}

pub fn drivers(machine: &Machine) -> Group {
    let mut group = Group::new(crate::locale::label("Subsystems"), DRIVERS);
    let filesystems: Vec<String> = machine
        .text("proc/filesystems")
        .map(|text| {
            text.lines()
                .filter_map(|line| line.split_whitespace().last().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    if !filesystems.is_empty() {
        group.row(
            crate::locale::label("Filesystems supported"),
            filesystems.len().to_string(),
        );
        group.maybe(
            crate::locale::label("Filesystems"),
            util::list(&filesystems, 16),
        );
    }
    let buses = machine.entries("sys/bus");
    if !buses.is_empty() {
        group.row(crate::locale::label("Buses"), buses.len().to_string());
        group.maybe(crate::locale::label("Bus types"), util::list(&buses, 16));
    }
    let classes = machine.entries("sys/class");
    if !classes.is_empty() {
        group.row(
            crate::locale::label("Device classes"),
            classes.len().to_string(),
        );
    }
    group
}

#[cfg(test)]
mod tests {
    use super::{category, loaded, parse_modules};
    use crate::scratch::{value, Scratch};

    fn running(name: &str) -> Scratch {
        let scratch = Scratch::new(&format!("kernel-{name}"));
        scratch.write_all(&[
            ("proc/sys/kernel/osrelease", "7.0.0-30-generic\n"),
            ("proc/sys/kernel/ostype", "Linux\n"),
            ("proc/sys/kernel/tainted", "0\n"),
            (
                "proc/cmdline",
                "BOOT_IMAGE=/vmlinuz root=UUID=1234 ro quiet splash\n",
            ),
            (
                "proc/modules",
                "amdgpu 15532032 42 - Live 0x0000000000000000\n\
                 nvme 61440 5 - Live 0x0000000000000000\n\
                 kvm 1355776 0 - Live 0x0000000000000000\n",
            ),
            (
                "proc/filesystems",
                "nodev\tsysfs\nnodev\tproc\n\text4\n\txfs\n",
            ),
            ("proc/sys/kernel/pid_max", "4194304\n"),
            ("proc/sys/fs/file-nr", "12800\t0\t9223372036854775807\n"),
        ]);
        scratch.directories(&["sys/bus/pci", "sys/bus/usb", "sys/class/net"]);
        scratch
    }

    #[test]
    fn the_kernel_says_which_it_is_and_how_it_was_started() {
        let scratch = running("identity");
        let category = category(&scratch.machine());
        assert_eq!(category.id, "kernel");
        assert_eq!(category.summary, "Linux 7.0.0-30-generic");
        let identity = &category.groups[0];
        assert_eq!(value(identity, "Release"), "7.0.0-30-generic");
        assert_eq!(value(identity, "Tainted"), "No");
        assert!(value(identity, "Boot arguments").contains("root=UUID=1234"));
    }

    #[test]
    fn the_modules_are_counted_measured_and_the_biggest_named() {
        let scratch = running("modules");
        let machine = scratch.machine();
        assert_eq!(loaded(&machine).len(), 3);
        let group = super::modules(&machine);
        assert_eq!(value(&group, "Loaded"), "3");
        assert_eq!(value(&group, "Memory taken"), "16 MiB");
        assert_eq!(
            value(&group, "Largest"),
            "amdgpu (15 MiB), kvm (1.3 MiB), nvme (60 KiB)"
        );
        assert_eq!(value(&group, "Used by nothing else"), "1");
    }

    #[test]
    fn a_module_line_is_read_as_the_fields_it_holds() {
        let modules = parse_modules("amdgpu 15532032 42 - Live 0x0\nrubbish\n");
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].name, "amdgpu");
        assert_eq!(modules[0].bytes, 15_532_032);
        assert_eq!(modules[0].used_by, 42);
        assert!(parse_modules("").is_empty());
    }

    #[test]
    fn the_subsystems_are_counted_from_what_the_kernel_offers() {
        let scratch = running("subsystems");
        let group = super::drivers(&scratch.machine());
        assert_eq!(value(&group, "Filesystems supported"), "4");
        assert_eq!(value(&group, "Filesystems"), "sysfs, proc, ext4, xfs");
        assert_eq!(value(&group, "Buses"), "2");
        assert_eq!(value(&group, "Device classes"), "1");
    }

    #[test]
    fn the_limits_read_the_first_field_of_a_counter_that_has_three() {
        let scratch = running("limits");
        let group = super::limits(&scratch.machine());
        assert_eq!(value(&group, "Highest process number"), "4,194,304");
        assert_eq!(value(&group, "Open files now"), "12,800");
    }

    #[test]
    fn a_machine_with_no_proc_has_no_kernel_page() {
        let scratch = Scratch::new("kernel-none");
        let category = category(&scratch.machine());
        assert!(category.groups.is_empty());
    }
}
