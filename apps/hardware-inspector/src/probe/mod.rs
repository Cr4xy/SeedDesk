//! Probes read through Machine (not /proc or /sys directly) so tests can use synthetic file trees.
//! Missing, root-only, or driver-specific sysfs fields are never errors; empty pages are omitted
//! from the sidebar.

pub mod cpu;
pub mod displays;
pub mod edid;
pub mod graphics;
pub mod input;
pub mod kernel;
pub mod memory;
pub mod network;
pub mod overview;
pub mod pci;
pub mod power;
pub mod readiness;
pub mod sensors;
pub mod sound;
pub mod storage;
pub mod system;
pub mod usb;
pub mod util;

use crate::machine::Machine;
use crate::probe::cpu::CpuInfo;
use crate::report::Report;

/// Where the person's hardware fixes are read: their own configuration for
/// the machine this program runs on, and none for a test's machine, so no
/// test reads the account it runs as.
fn fixes_directory() -> Option<std::path::PathBuf> {
    if cfg!(test) {
        None
    } else {
        crate::fixes::directory()
    }
}

/// Builds the full hardware report; probe call order defines the UI sidebar order (identity, then
/// components, then peripherals).
pub fn report(machine: &Machine) -> Report {
    // `/proc/cpuinfo` is a hundred kilobytes on a machine with many threads and
    // three different pages want it, so it is read once here and handed on.
    let cpu_info = CpuInfo::read(machine);
    let mut report = Report::default();
    // What the machine still needs comes first after the overview: it is the
    // one page that asks the person to do something.
    report.add(readiness::category(machine, fixes_directory().as_deref()));
    report.add(system::category(machine, &cpu_info));
    report.add(cpu::category(machine, &cpu_info));
    report.add(memory::category(machine));
    report.add(graphics::category(machine));
    report.add(displays::category(machine));
    report.add(storage::category(machine));
    report.add(network::category(machine));
    report.add(sound::category(machine));
    report.add(input::category(machine));
    report.add(usb::category(machine));
    report.add(pci::category(machine));
    report.add(power::category(machine));
    report.add(sensors::category(machine));
    report.add(kernel::category(machine));
    // The overview is the pages above gathered into one, so it is built after
    // them and put where a person starts rather than where it was made.
    let overview = overview::category(machine, &cpu_info, &report);
    if !overview.groups.is_empty() {
        report.categories.insert(0, overview);
    }
    report
}

#[cfg(test)]
mod tests {
    use super::report;
    use crate::machine::Machine;
    use crate::scratch::Scratch;

    #[test]
    fn a_machine_that_says_nothing_has_no_hardware_pages_at_all() {
        let scratch = Scratch::new("probe-silent");
        let report = report(&Machine::at(scratch.path()));
        let shown: Vec<&str> = report
            .categories
            .iter()
            .map(|category| category.id)
            .collect();
        for absent in [
            "processor",
            "memory",
            "graphics",
            "displays",
            "storage",
            "network",
            "sound",
            "input",
            "usb",
            "pci",
            "power",
            "sensors",
            "kernel",
        ] {
            assert!(
                !shown.contains(&absent),
                "a tree with no {absent} produced a {absent} page: {shown:?}"
            );
        }
        for category in &report.categories {
            assert!(
                category.groups.iter().any(crate::report::Group::answered),
                "{} is a page of nothing but gaps",
                category.id
            );
        }
    }

    #[test]
    fn the_real_machine_this_is_running_on_can_be_described() {
        // Smoke-tests real /proc and /sys without asserting machine-specific values so it passes
        // across laptops, VMs, and build hosts.
        let report = report(&Machine::new());
        assert!(
            !report.categories.is_empty(),
            "this machine described itself as nothing at all"
        );
        for category in &report.categories {
            assert!(!category.title.is_empty());
            assert!(!category.groups.is_empty(), "{} is empty", category.id);
            for group in &category.groups {
                assert!(
                    !group.title.is_empty(),
                    "{} has an unnamed group",
                    category.id
                );
                assert!(!group.rows.is_empty());
                for row in &group.rows {
                    assert!(!row.label.is_empty());
                    assert!(!row.value.is_empty());
                    assert!(
                        !row.value.contains('\n'),
                        "{}/{} runs over more than one line",
                        group.title,
                        row.label
                    );
                }
            }
        }
    }
}
