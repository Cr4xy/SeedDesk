//! What this machine is: the operating system on it, the firmware under it, and
//! the box the firmware says it is in.

use crate::format;
use crate::ids;
use crate::machine::Machine;
use crate::probe::cpu::CpuInfo;
use crate::report::{Category, Group};
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;

pub const OPERATING_SYSTEM: WidgetSource = widget_source!(Definition);
pub const FIRMWARE: WidgetSource = widget_source!(Definition);
pub const MODEL: WidgetSource = widget_source!(Definition);
pub const VIRTUALISATION: WidgetSource = widget_source!(Definition);

pub fn category(machine: &Machine, cpu: &CpuInfo) -> Category {
    let mut category = Category::new("system", crate::locale::label("System"));
    category.add(operating_system(machine));
    category.add(model(machine));
    category.add(firmware(machine));
    category.add(virtualisation(machine, cpu));
    category.set_summary(summary(machine));
    category
}

fn summary(machine: &Machine) -> crate::locale::Label {
    match (product_name(machine), distribution(machine)) {
        (Some(product), _) => product.into(),
        (None, Some(distribution)) => distribution.into(),
        (None, None) => crate::locale::label("This machine"),
    }
}

pub fn operating_system(machine: &Machine) -> Group {
    let mut group = Group::new(crate::locale::label("Operating system"), OPERATING_SYSTEM);
    group.maybe(crate::locale::label("Distribution"), distribution(machine));
    group.optional(
        crate::locale::label("Version"),
        os_release(machine, "VERSION"),
    );
    group.optional(
        crate::locale::label("Identifier"),
        os_release(machine, "ID"),
    );
    group.maybe(
        crate::locale::label("Kernel"),
        machine.line("proc/sys/kernel/osrelease"),
    );
    group.optional(
        crate::locale::label("Kernel build"),
        machine.line("proc/sys/kernel/version"),
    );
    group.row(crate::locale::label("Architecture"), std::env::consts::ARCH);
    group.maybe(
        crate::locale::label("Host name"),
        machine.line("proc/sys/kernel/hostname"),
    );
    group.maybe(
        crate::locale::label("Domain name"),
        machine
            .line("proc/sys/kernel/domainname")
            .filter(|name| name != "(none)"),
    );
    group.maybe(
        crate::locale::label("Uptime"),
        uptime(machine).map(format::duration),
    );
    group.optional(
        crate::locale::label("Boot identifier"),
        machine.line("proc/sys/kernel/random/boot_id"),
    );
    group
}

pub fn model(machine: &Machine) -> Group {
    let mut group = Group::new(crate::locale::label("Model"), MODEL);
    group.maybe(
        crate::locale::label("Manufacturer"),
        dmi(machine, "sys_vendor"),
    );
    group.maybe(crate::locale::label("Product"), product_name(machine));
    group.optional(
        crate::locale::label("Product version"),
        dmi(machine, "product_version"),
    );
    group.optional(
        crate::locale::label("Product family"),
        dmi(machine, "product_family"),
    );
    group.optional(
        crate::locale::label("Product SKU"),
        dmi(machine, "product_sku"),
    );
    group.optional(
        crate::locale::label("Chassis"),
        machine
            .number("sys/class/dmi/id/chassis_type")
            .map(|kind| match ids::chassis(kind) {
                Some(name) => name.to_owned(),
                None => format!("Type {kind}"),
            }),
    );
    group.maybe(
        crate::locale::label("Board manufacturer"),
        dmi(machine, "board_vendor"),
    );
    group.maybe(crate::locale::label("Board"), dmi(machine, "board_name"));
    group.optional(
        crate::locale::label("Board version"),
        dmi(machine, "board_version"),
    );
    group
}

pub fn firmware(machine: &Machine) -> Group {
    let mut group = Group::new(crate::locale::label("Firmware"), FIRMWARE);
    group.maybe(
        crate::locale::label("Interface"),
        firmware_interface(machine),
    );
    group.maybe(crate::locale::label("Vendor"), dmi(machine, "bios_vendor"));
    group.maybe(
        crate::locale::label("Version"),
        dmi(machine, "bios_version"),
    );
    group.maybe(crate::locale::label("Date"), dmi(machine, "bios_date"));
    group.optional(
        crate::locale::label("Release"),
        dmi(machine, "bios_release"),
    );
    group.optional(
        crate::locale::label("Device tree model"),
        machine.line("sys/firmware/devicetree/base/model"),
    );
    group
}

pub fn virtualisation(machine: &Machine, cpu: &CpuInfo) -> Group {
    let mut group = Group::new(crate::locale::label("Virtualisation"), VIRTUALISATION);
    match hypervisor(machine, cpu) {
        Some(name) => {
            group.row(crate::locale::label("Running under"), name);
            group.optional(
                crate::locale::label("Hypervisor type"),
                machine.line("sys/hypervisor/type"),
            );
            group.optional(
                crate::locale::label("Hypervisor version"),
                hypervisor_version(machine),
            );
        }
        None => group.row(
            crate::locale::label("Running under"),
            "No hypervisor detected",
        ),
    }
    group
}

/// Checks Xen sysfs, DMI, and CPU flag since paravirtualised guests can omit the hypervisor flag.
pub fn hypervisor(machine: &Machine, cpu: &CpuInfo) -> Option<String> {
    if let Some(kind) = machine.line("sys/hypervisor/type") {
        return Some(kind);
    }
    let vendor = dmi(machine, "sys_vendor").unwrap_or_default();
    let product = dmi(machine, "product_name").unwrap_or_default();
    let named = [
        ("QEMU", "QEMU"),
        ("KVM", "KVM"),
        ("VirtualBox", "Oracle VirtualBox"),
        ("VMware", "VMware"),
        ("Hyper-V", "Microsoft Hyper-V"),
        ("Virtual Machine", "Microsoft Hyper-V"),
        ("Bochs", "Bochs"),
        ("Parallels", "Parallels"),
        ("Xen", "Xen"),
        ("Apple Virtualization", "Apple Virtualization"),
    ]
    .into_iter()
    .find(|(needle, _)| {
        crate::report::contains_ignoring_case(&vendor, needle)
            || crate::report::contains_ignoring_case(&product, needle)
    });
    if let Some((_, name)) = named {
        return Some(name.to_owned());
    }
    // The flag alone cannot name the hypervisor, but it is proof there is one.
    super::cpu::flags(cpu)
        .iter()
        .any(|flag| flag == "hypervisor")
        .then(|| "An unnamed hypervisor".to_owned())
}

/// Absent /sys/firmware/efi indicates Legacy BIOS only when /sys/firmware exists; without
/// /sys/firmware nothing can be concluded (return None).
fn firmware_interface(machine: &Machine) -> Option<String> {
    if machine.exists("sys/firmware/efi") {
        return Some("UEFI".to_owned());
    }
    let observable = machine.exists("sys/firmware") || dmi(machine, "bios_vendor").is_some();
    observable.then(|| "Legacy BIOS".to_owned())
}

fn hypervisor_version(machine: &Machine) -> Option<String> {
    let major = machine.number("sys/hypervisor/version/major")?;
    let minor = machine.number("sys/hypervisor/version/minor")?;
    Some(format!("{major}.{minor}"))
}

/// Reads a sysfs DMI field; root-only fields (serials, UUIDs) are intentionally never requested
/// with privilege because they identify the machine rather than describe hardware.
pub fn dmi(machine: &Machine, field: &str) -> Option<String> {
    let value = machine.line(&format!("sys/class/dmi/id/{field}"))?;
    let tidied = format::tidy(&value)?;
    // Firmware is full of placeholders, and repeating them is worse than saying
    // the machine did not answer.
    let empty = [
        "to be filled by o.e.m.",
        "to be filled by oem",
        "system manufacturer",
        "system product name",
        "system version",
        "default string",
        "not specified",
        "not applicable",
        "unknown",
        "none",
        "o.e.m.",
        "n/a",
        "x.x.",
    ];
    (!empty.contains(&tidied.to_lowercase().as_str())).then_some(tidied)
}

fn product_name(machine: &Machine) -> Option<String> {
    dmi(machine, "product_name")
}

pub fn os_release(machine: &Machine, field: &str) -> Option<String> {
    let text = machine
        .text("etc/os-release")
        .or_else(|| machine.text("usr/lib/os-release"))?;
    let prefix = format!("{field}=");
    let line = text.lines().find(|line| line.starts_with(&prefix))?;
    let value = line[prefix.len()..].trim();
    let value = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(value);
    format::tidy(value)
}

fn distribution(machine: &Machine) -> Option<String> {
    os_release(machine, "PRETTY_NAME").or_else(|| os_release(machine, "NAME"))
}

pub fn uptime(machine: &Machine) -> Option<u64> {
    let text = machine.line("proc/uptime")?;
    let seconds = text.split_whitespace().next()?;
    seconds.parse::<f64>().ok().map(|seconds| seconds as u64)
}

#[cfg(test)]
mod tests {
    use super::{category, dmi, hypervisor, os_release, uptime};
    use crate::probe::cpu::CpuInfo;
    use crate::report::ABSENT;
    use crate::scratch::{group, value, Scratch};

    fn desktop(name: &str) -> Scratch {
        let scratch = Scratch::new(&format!("system-{name}"));
        scratch.write_all(&[
            (
                "etc/os-release",
                "NAME=\"Linux Mint\"\nVERSION=\"22.3 (Zena)\"\nID=linuxmint\nPRETTY_NAME=\"Linux Mint 22.3\"\n",
            ),
            ("proc/sys/kernel/osrelease", "7.0.0-30-generic\n"),
            ("proc/sys/kernel/hostname", "workshop\n"),
            ("proc/sys/kernel/domainname", "(none)\n"),
            ("proc/uptime", "104857.42 3355443.11\n"),
            ("sys/class/dmi/id/sys_vendor", "Example Computers Co., Ltd.\n"),
            ("sys/class/dmi/id/product_name", "EX-1234\n"),
            ("sys/class/dmi/id/product_version", "1.0\n"),
            ("sys/class/dmi/id/board_vendor", "To Be Filled By O.E.M.\n"),
            ("sys/class/dmi/id/board_name", "Example Board X1 WIFI\n"),
            ("sys/class/dmi/id/chassis_type", "3\n"),
            ("sys/class/dmi/id/bios_vendor", "American Megatrends\n"),
            ("sys/class/dmi/id/bios_version", "1.C0\n"),
            ("sys/class/dmi/id/bios_date", "05/16/2025\n"),
        ]);
        scratch.directory("sys/firmware/efi");
        scratch
    }

    #[test]
    fn a_desktop_describes_itself_by_its_own_name() {
        let scratch = desktop("named");
        let machine = scratch.machine();
        let category = category(&machine, &CpuInfo::read(&machine));
        assert_eq!(category.id, "system");
        assert_eq!(category.summary, "EX-1234");
        let titles: Vec<&str> = category
            .groups
            .iter()
            .map(|group| group.title.as_str())
            .collect();
        assert_eq!(
            titles,
            vec!["Operating system", "Model", "Firmware", "Virtualisation"]
        );
    }

    #[test]
    fn the_firmwares_own_placeholders_are_not_repeated_as_answers() {
        let scratch = desktop("placeholders");
        let machine = scratch.machine();
        assert_eq!(
            dmi(&machine, "board_name").as_deref(),
            Some("Example Board X1 WIFI")
        );
        assert_eq!(
            dmi(&machine, "board_vendor"),
            None,
            "\"To Be Filled By O.E.M.\" is the firmware not answering"
        );
        let group = super::model(&machine);
        assert_eq!(value(&group, "Board manufacturer"), ABSENT);
    }

    #[test]
    fn the_operating_system_reads_out_of_os_release_and_the_kernel_out_of_proc() {
        let scratch = desktop("os");
        let machine = scratch.machine();
        let group = super::operating_system(&machine);
        assert_eq!(value(&group, "Distribution"), "Linux Mint 22.3");
        assert_eq!(value(&group, "Version"), "22.3 (Zena)");
        assert_eq!(value(&group, "Kernel"), "7.0.0-30-generic");
        assert_eq!(value(&group, "Host name"), "workshop");
        assert_eq!(value(&group, "Uptime"), "1 d 5 h 7 min");
        assert_eq!(
            value(&group, "Domain name"),
            ABSENT,
            "the kernel's own (none) is not a domain"
        );
        assert_eq!(os_release(&machine, "MISSING"), None);
        assert_eq!(uptime(&machine), Some(104_857));
    }

    #[test]
    fn a_machine_with_no_firmware_tables_still_says_what_it_can() {
        let scratch = Scratch::new("system-bare");
        scratch.write("proc/sys/kernel/osrelease", "7.0.0-30-generic\n");
        scratch.write("sys/class/dmi/id/bios_vendor", "American Megatrends\n");
        scratch.directory("sys/firmware");
        let machine = scratch.machine();
        let category = category(&machine, &CpuInfo::read(&machine));
        assert_eq!(category.summary, "This machine");
        assert_eq!(group(&category, "Firmware").rows[0].value, "Legacy BIOS");
    }

    #[test]
    fn a_guest_is_named_by_whichever_sign_the_hypervisor_left() {
        let read = |scratch: &Scratch| {
            let machine = scratch.machine();
            let cpu = CpuInfo::read(&machine);
            hypervisor(&machine, &cpu)
        };

        let named = Scratch::new("system-qemu");
        named.write("sys/class/dmi/id/sys_vendor", "QEMU\n");
        named.write(
            "sys/class/dmi/id/product_name",
            "Standard PC (Q35 + ICH9, 2009)\n",
        );
        assert_eq!(read(&named).as_deref(), Some("QEMU"));

        let xen = Scratch::new("system-xen");
        xen.write("sys/hypervisor/type", "xen\n");
        assert_eq!(read(&xen).as_deref(), Some("xen"));

        let flagged = Scratch::new("system-flag");
        flagged.write("proc/cpuinfo", "flags\t\t: fpu vme hypervisor\n");
        assert_eq!(read(&flagged).as_deref(), Some("An unnamed hypervisor"));

        let real = desktop("real");
        assert_eq!(read(&real), None);
    }
}
