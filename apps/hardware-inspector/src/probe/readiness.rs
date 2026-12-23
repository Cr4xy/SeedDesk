//! What this machine still needs before its hardware is fully used, and how to
//! get it.
//!
//! SeedDesk installs no driver or firmware package by itself: which NVIDIA
//! driver a card should run, or whether to add a third-party repository, is the
//! person's choice. So every finding here is a suggestion. It says what was
//! found, what each choice means, and the exact command for the distribution
//! this machine runs, which the person can copy into a terminal.
//!
//! Every check reads the machine through [`Machine`], like every other page,
//! so a laptop with a card nothing has claimed is a directory a test writes.

use crate::machine::Machine;
use crate::probe::util::PciIdentity;
use crate::probe::{graphics, pci, system};
use crate::report::{Category, Group, Tone};
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;

pub const FINDING: WidgetSource = widget_source!(Definition);
pub const FIX: WidgetSource = widget_source!(Definition);

const NVIDIA: u32 = 0x10de;
const INTEL: u32 = 0x8086;

/// NVIDIA's device numbers grew with each generation. Turing (GeForce 16 and
/// RTX 20) starts here, and it is the first generation NVIDIA's open kernel
/// modules support.
const NVIDIA_TURING: u32 = 0x1e00;
/// Maxwell (GeForce 750 and 900), Pascal (GeForce 10) and Volta start here.
/// The current NVIDIA driver no longer supports them; its 580 branch does.
const NVIDIA_MAXWELL: u32 = 0x1340;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    /// Ubuntu and the distributions built on it, Linux Mint among them.
    Ubuntu,
    Arch,
    Fedora,
    /// A distribution these suggestions have no commands for. Its findings
    /// name the packages the three known families use instead.
    Other,
}

impl Family {
    pub fn of(machine: &Machine) -> Self {
        let named = |name: &str| match name {
            "ubuntu" | "linuxmint" => Some(Self::Ubuntu),
            "arch" => Some(Self::Arch),
            "fedora" => Some(Self::Fedora),
            _ => None,
        };
        if let Some(family) = system::os_release(machine, "ID").and_then(|id| named(&id)) {
            return family;
        }
        system::os_release(machine, "ID_LIKE")
            .and_then(|like| like.split_whitespace().find_map(named))
            .unwrap_or(Self::Other)
    }
}

#[derive(Clone, Copy, Debug)]
struct Package {
    ubuntu: &'static str,
    arch: &'static str,
    fedora: &'static str,
}

impl Package {
    fn name(self, family: Family) -> Option<&'static str> {
        match family {
            Family::Ubuntu => Some(self.ubuntu),
            Family::Arch => Some(self.arch),
            Family::Fedora => Some(self.fedora),
            Family::Other => None,
        }
    }

    fn install(self, group: &mut Group, family: Family) {
        match self.name(family) {
            Some(name) => group.row(crate::locale::label("Install"), install(family, name)),
            None => group.row(
                crate::locale::label("Package names"),
                format!(
                    "Ubuntu: {} \u{b7} Arch: {} \u{b7} Fedora: {}",
                    self.ubuntu, self.arch, self.fedora
                ),
            ),
        }
    }
}

fn install(family: Family, packages: &str) -> String {
    match family {
        Family::Ubuntu => format!("sudo apt install {packages}"),
        Family::Arch => format!("sudo pacman -S {packages}"),
        Family::Fedora => format!("sudo dnf install {packages}"),
        Family::Other => packages.to_owned(),
    }
}

/// The command that adds RPM Fusion, the repository Fedora's NVIDIA driver and
/// some video drivers come from.
const RPM_FUSION: &str = "sudo dnf install https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-$(rpm -E %fedora).noarch.rpm https://mirrors.rpmfusion.org/nonfree/fedora/rpmfusion-nonfree-release-$(rpm -E %fedora).noarch.rpm";

const FWUPD: Package = Package {
    ubuntu: "fwupd",
    arch: "fwupd",
    fedora: "fwupd",
};
const SOUND_OPEN_FIRMWARE: Package = Package {
    ubuntu: "firmware-sof-signed",
    arch: "sof-firmware",
    fedora: "alsa-sof-firmware",
};
const VULKAN_INTEL: Package = Package {
    ubuntu: "mesa-vulkan-drivers",
    arch: "vulkan-intel",
    fedora: "mesa-vulkan-drivers",
};
const VULKAN_AMD: Package = Package {
    ubuntu: "mesa-vulkan-drivers",
    arch: "vulkan-radeon",
    fedora: "mesa-vulkan-drivers",
};
const VULKAN_NOUVEAU: Package = Package {
    ubuntu: "mesa-vulkan-drivers",
    arch: "vulkan-nouveau",
    fedora: "mesa-vulkan-drivers",
};
const VIDEO_INTEL: Package = Package {
    ubuntu: "intel-media-va-driver",
    arch: "intel-media-driver",
    fedora: "libva-intel-media-driver",
};
const VIDEO_AMD: Package = Package {
    ubuntu: "mesa-va-drivers",
    arch: "mesa",
    fedora: "mesa-va-drivers",
};

const VULKAN_DIRECTORIES: [&str; 2] = ["usr/share/vulkan/icd.d", "etc/vulkan/icd.d"];

pub fn category(machine: &Machine, fixes: Option<&std::path::Path>) -> Category {
    let mut category = Category::new("readiness", crate::locale::label("Drivers and firmware"));
    let family = Family::of(machine);
    let devices: Vec<Device> = pci::functions(machine)
        .iter()
        .map(|address| Device::read(machine, address))
        .collect();

    for device in devices.iter().filter(|device| device.is_display()) {
        category.add(graphics_driver(machine, device, family));
        if let Some(group) = vulkan(machine, device, family) {
            category.add(group);
        }
    }
    if let Some(group) = video_acceleration(machine, &devices, family) {
        category.add(group);
    }
    if let Some(group) = sound_firmware(machine, &devices, family) {
        category.add(group);
    }
    category.add(firmware_updates(machine, family));
    for device in devices.iter().filter(|device| device.needs_driver()) {
        category.add(unclaimed(device));
    }
    if let Some(directory) = fixes {
        hardware_fixes(&mut category, machine, directory);
    }

    let suggestions = category
        .groups
        .iter()
        .filter(|group| group.rows.iter().any(|row| row.tone == Tone::Bad))
        .count();
    category.set_summary(match suggestions {
        0 => crate::locale::label("Nothing missing"),
        count => crate::locale::label_plural(
            "{count} things to look at",
            count as u64,
            &[("count", &count.to_string())],
        ),
    });
    category
}

struct Device {
    address: String,
    identity: PciIdentity,
    driver: Option<String>,
}

impl Device {
    fn read(machine: &Machine, address: &str) -> Self {
        Self {
            address: address.to_owned(),
            identity: PciIdentity::read(machine, &format!("sys/bus/pci/devices/{address}")),
            driver: pci::driver(machine, address),
        }
    }

    fn class(&self) -> u32 {
        self.identity.class.unwrap_or(0) >> 8
    }

    fn vendor(&self) -> u32 {
        self.identity.vendor.unwrap_or(0)
    }

    fn is_display(&self) -> bool {
        self.class() >> 8 == 0x03
    }

    fn is_audio(&self) -> bool {
        matches!(self.class(), 0x0401 | 0x0403)
    }

    /// True for unclaimed storage, network, Wi-Fi, audio, or USB devices. Excludes bridges,
    /// sensors, and chipset devices (often intentionally unclaimed) and graphics adapters (reported
    /// separately).
    fn needs_driver(&self) -> bool {
        self.driver.is_none()
            && (matches!(self.class() >> 8, 0x01 | 0x02 | 0x0d)
                || self.is_audio()
                || self.class() == 0x0c03)
    }

    fn name(&self) -> String {
        let kind = crate::ids::pci_class(self.identity.class.unwrap_or(0));
        match self.identity.vendor.and_then(crate::ids::pci_vendor) {
            Some(vendor) => format!("{vendor} {kind}"),
            None => kind,
        }
    }
}

fn graphics_driver(machine: &Machine, device: &Device, family: Family) -> Group {
    let mut group = Group::new(crate::locale::label("Graphics driver"), FINDING)
        .noted(adapter_note(machine, device));
    match device.driver.as_deref() {
        Some("nvidia") => group.toned(
            crate::locale::label("Status"),
            crate::locale::label_message("In use: {driver}", &[("driver", "nvidia")]),
            Tone::Good,
        ),
        Some("nouveau") => {
            group.toned(
                crate::locale::label("Status"),
                crate::locale::label("In use: nouveau, the open-source driver"),
                Tone::Normal,
            );
            nvidia_choices(machine, &mut group, device, family);
        }
        Some(driver) => group.toned(
            crate::locale::label("Status"),
            crate::locale::label_message("In use: {driver}", &[("driver", driver)]),
            Tone::Good,
        ),
        None => {
            group.toned(
                crate::locale::label("Status"),
                crate::locale::label("No driver is using this adapter"),
                Tone::Bad,
            );
            if device.vendor() == NVIDIA {
                nvidia_choices(machine, &mut group, device, family);
            } else {
                group.row(
                    crate::locale::label("What to do"),
                    crate::locale::label(
                        "Update the system: newer kernels support newer graphics adapters",
                    ),
                );
            }
        }
    }
    group
}

fn adapter_note(machine: &Machine, device: &Device) -> String {
    let card = graphics::cards(machine).into_iter().find(|card| {
        crate::probe::util::pci_address(machine, &format!("sys/class/drm/{card}/device"), "")
            == device.address
    });
    match card {
        Some(card) => format!(
            "{} \u{b7} {}",
            graphics::adapter_name(machine, &card),
            device.address
        ),
        None => format!("{} \u{b7} {}", device.name(), device.address),
    }
}

/// The drivers an NVIDIA card can run instead of nouveau, for its generation
/// and this distribution. Choosing one is the person's decision, so every
/// choice is listed with what it means.
fn nvidia_choices(machine: &Machine, group: &mut Group, device: &Device, family: Family) {
    let id = device.identity.device.unwrap_or(0);
    let generation = if id >= NVIDIA_TURING {
        crate::locale::label("GeForce 16, RTX 20 or newer")
    } else if id >= NVIDIA_MAXWELL {
        crate::locale::label("GeForce 750 to GeForce 10 (Maxwell, Pascal or Volta)")
    } else {
        crate::locale::label("GeForce 700 or older")
    };
    group.row(crate::locale::label("Generation"), generation);
    group.row(
        crate::locale::label("Keep nouveau"),
        crate::locale::label("Nothing to install. Fully open source, but slower on most cards"),
    );
    match family {
        Family::Ubuntu => {
            group.row(
                crate::locale::label("See the drivers offered"),
                "sudo ubuntu-drivers list",
            );
            if id >= NVIDIA_TURING {
                group.row(
                    crate::locale::label("NVIDIA's open kernel modules"),
                    "sudo apt install nvidia-driver-<version>-open",
                );
            }
            if id >= NVIDIA_MAXWELL {
                group.row(
                    crate::locale::label("NVIDIA's closed driver"),
                    "sudo ubuntu-drivers install nvidia:<version>",
                );
            }
        }
        Family::Arch if id >= NVIDIA_TURING => {
            let release = machine.line("proc/sys/kernel/osrelease");
            match ArchKernel::of(release.as_deref()) {
                ArchKernel::Standard => group.row(
                    crate::locale::label("NVIDIA's open kernel modules"),
                    "sudo pacman -S nvidia-open",
                ),
                ArchKernel::Lts => group.row(
                    crate::locale::label("NVIDIA's open kernel modules"),
                    "sudo pacman -S nvidia-open-lts",
                ),
                ArchKernel::Other(headers) => group.row(
                    crate::locale::label("NVIDIA's open kernel modules, built for your kernel"),
                    format!("sudo pacman -S nvidia-open-dkms {headers}"),
                ),
            }
        }
        Family::Arch if id >= NVIDIA_MAXWELL => {
            group.row(
                crate::locale::label("NVIDIA's closed 580 driver, from the AUR"),
                "nvidia-580xx-dkms",
            );
        }
        Family::Fedora if id >= NVIDIA_MAXWELL => {
            group.row(crate::locale::label("First add RPM Fusion"), RPM_FUSION);
            if id >= NVIDIA_TURING {
                group.row(
                    crate::locale::label("NVIDIA's driver, with its open kernel modules"),
                    "sudo dnf install akmod-nvidia",
                );
            } else {
                group.row(
                    crate::locale::label("NVIDIA's closed 580 driver"),
                    "sudo dnf install xorg-x11-drv-nvidia-580xx akmod-nvidia-580xx",
                );
            }
        }
        _ => {}
    }
    if id < NVIDIA_MAXWELL {
        group.row(
            crate::locale::label("NVIDIA's driver"),
            crate::locale::label(
                "Only NVIDIA's discontinued driver branches support this card; nouveau is the maintained choice",
            ),
        );
    }
}

/// Which of Arch's kernels is running. Arch's prebuilt NVIDIA modules match
/// only the kernel package they were built for, so any other kernel needs the
/// modules built on the computer, against that kernel's headers.
#[derive(Debug, PartialEq, Eq)]
enum ArchKernel {
    /// `linux`, which `nvidia-open` is built for. An unreadable release is
    /// taken to be this one, as it is the kernel Arch installs.
    Standard,
    /// `linux-lts`, which `nvidia-open-lts` is built for.
    Lts,
    /// Any other kernel, with the headers package to install beside
    /// `nvidia-open-dkms`.
    Other(String),
}

impl ArchKernel {
    /// Arch's kernel packages give a release ending in the package release
    /// number, followed by the kernel's flavour for every kernel but the
    /// standard one: `6.12.4-arch1-1`, `6.6.65-1-lts`, `6.12.4-zen1-1-zen`.
    fn of(release: Option<&str>) -> Self {
        let Some(release) = release else {
            return Self::Standard;
        };
        let parts: Vec<&str> = release.split('-').collect();
        let flavour = parts
            .iter()
            .rposition(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            .filter(|&number| number > 0)
            .map(|number| parts[number + 1..].join("-"));
        match flavour.as_deref() {
            Some("") => Self::Standard,
            Some("lts") => Self::Lts,
            Some(flavour @ ("zen" | "hardened" | "rt" | "rt-lts")) => {
                Self::Other(format!("linux-{flavour}-headers"))
            }
            _ => Self::Other("<kernel>-headers".to_owned()),
        }
    }
}

/// The Vulkan driver for one adapter, when its kernel driver is one Mesa's
/// Vulkan drivers work with. SeedDesk measures its graphics adapters through
/// Vulkan, so an adapter without one is one it cannot choose.
fn vulkan(machine: &Machine, device: &Device, family: Family) -> Option<Group> {
    let (package, prefixes): (Package, &[&str]) = match device.driver.as_deref()? {
        "i915" | "xe" => (VULKAN_INTEL, &["intel_icd.", "intel_hasvk_icd."]),
        "amdgpu" => (VULKAN_AMD, &["radeon_icd.", "amd_icd"]),
        "nouveau" => (VULKAN_NOUVEAU, &["nouveau_icd."]),
        _ => return None,
    };
    let installed = VULKAN_DIRECTORIES.iter().any(|directory| {
        machine
            .entries(directory)
            .iter()
            .any(|name| prefixes.iter().any(|prefix| name.starts_with(prefix)))
    });
    let mut group = Group::new(crate::locale::label("Vulkan driver"), FINDING)
        .noted(adapter_note(machine, device));
    if installed {
        group.toned(
            crate::locale::label("Status"),
            crate::locale::label("Installed"),
            Tone::Good,
        );
    } else {
        group.toned(
            crate::locale::label("Status"),
            crate::locale::label("Not installed"),
            Tone::Bad,
        );
        package.install(&mut group, family);
    }
    Some(group)
}

fn video_directories(machine: &Machine) -> Vec<String> {
    let mut directories: Vec<String> = machine
        .entries("usr/lib")
        .into_iter()
        .filter(|name| name.ends_with("-linux-gnu"))
        .map(|name| format!("usr/lib/{name}/dri"))
        .collect();
    directories.push("usr/lib64/dri".to_owned());
    directories.push("usr/lib/dri".to_owned());
    // RPM Fusion's Intel driver lives beside Fedora's own, under another name.
    directories.push("usr/lib64/dri-nonfree".to_owned());
    directories
}

fn video_acceleration(machine: &Machine, devices: &[Device], family: Family) -> Option<Group> {
    let intel = devices.iter().any(|device| {
        device.is_display() && matches!(device.driver.as_deref(), Some("i915" | "xe"))
    });
    let amd = devices
        .iter()
        .any(|device| device.is_display() && device.driver.as_deref() == Some("amdgpu"));
    if !intel && !amd {
        return None;
    }
    let present: Vec<String> = video_directories(machine)
        .iter()
        .flat_map(|directory| machine.entries(directory))
        .collect();
    let has = |names: &[&str]| names.iter().any(|name| present.iter().any(|p| p == name));
    let mut group = Group::new(crate::locale::label("Video acceleration"), FINDING);
    let mut missing = Vec::new();
    if intel && !has(&["iHD_drv_video.so", "i965_drv_video.so"]) {
        missing.push((VIDEO_INTEL, true));
    }
    if amd && !has(&["radeonsi_drv_video.so"]) {
        missing.push((VIDEO_AMD, false));
    }
    if missing.is_empty() {
        group.toned(
            crate::locale::label("Status"),
            crate::locale::label("Installed"),
            Tone::Good,
        );
        return Some(group);
    }
    group.toned(
        crate::locale::label("Status"),
        crate::locale::label("Videos are decoded by the processor, which uses more power"),
        Tone::Bad,
    );
    for (package, intel) in missing {
        package.install(&mut group, family);
        if intel {
            let (label, package) = match family {
                Family::Ubuntu => ("Intel graphics from 2013 or earlier", "i965-va-driver"),
                Family::Arch => ("Intel graphics from 2013 or earlier", "libva-intel-driver"),
                Family::Fedora => (
                    "Intel graphics from 2013 or earlier, from RPM Fusion",
                    "libva-intel-driver",
                ),
                Family::Other => continue,
            };
            group.row(crate::locale::label(label), install(family, package));
        }
    }
    Some(group)
}

/// Intel's newer laptops play sound through a signal processor that needs
/// firmware the kernel does not carry. Without it the machine has no sound.
fn sound_firmware(machine: &Machine, devices: &[Device], family: Family) -> Option<Group> {
    let needs = devices.iter().any(|device| {
        device.vendor() == INTEL
            && device.is_audio()
            && device
                .driver
                .as_deref()
                .is_some_and(|driver| driver.starts_with("sof") || driver.starts_with("snd_sof"))
    });
    if !needs {
        return None;
    }
    let installed = ["usr/lib/firmware/intel", "lib/firmware/intel"]
        .iter()
        .any(|directory| {
            machine
                .entries(directory)
                .iter()
                .any(|name| name.starts_with("sof"))
        });
    let mut group = Group::new(crate::locale::label("Intel audio firmware"), FINDING);
    if installed {
        group.toned(
            crate::locale::label("Status"),
            crate::locale::label("Installed"),
            Tone::Good,
        );
    } else {
        group.toned(
            crate::locale::label("Status"),
            crate::locale::label(
                "Not installed: the built-in speakers and microphones stay silent",
            ),
            Tone::Bad,
        );
        SOUND_OPEN_FIRMWARE.install(&mut group, family);
    }
    Some(group)
}

fn firmware_updates(machine: &Machine, family: Family) -> Group {
    let mut group = Group::new(crate::locale::label("Firmware updates"), FINDING);
    if machine.exists("usr/bin/fwupdmgr") {
        group.toned(
            crate::locale::label("Status"),
            crate::locale::label("fwupd is installed"),
            Tone::Good,
        );
        group.row(
            crate::locale::label("Check for updates"),
            crate::locale::label("Settings \u{2192} Firmware"),
        );
    } else {
        group.toned(
            crate::locale::label("Status"),
            crate::locale::label("fwupd is not installed"),
            Tone::Normal,
        );
        FWUPD.install(&mut group, family);
    }
    group
}

fn unclaimed(device: &Device) -> Group {
    let mut group = Group::new(crate::locale::label("Device without a driver"), FINDING)
        .noted(format!("{} \u{b7} {}", device.name(), device.address));
    group.toned(
        crate::locale::label("Status"),
        crate::locale::label("No driver is using this device"),
        Tone::Bad,
    );
    group.maybe(
        crate::locale::label("Device ID"),
        device.identity.pair_text(),
    );
    group.optional(
        crate::locale::label("Subsystem"),
        device.identity.subsystem_text(),
    );
    group.row(
        crate::locale::label("What to do"),
        crate::locale::label(
            "Search for the device ID with your distribution's name to find the package that supports it",
        ),
    );
    group
}

fn hardware_fixes(category: &mut Category, machine: &Machine, directory: &std::path::Path) {
    use crate::fixes::{self, Entry};
    let applied = fixes::applied(machine);
    for entry in fixes::read(directory) {
        let (name, fix, reason) = match entry {
            Entry::Valid(fix) => (fix.name.clone(), Some(fix), None),
            Entry::Invalid { name, reason } => (name, None, Some(reason)),
        };
        let mut group =
            Group::new(crate::locale::label("Hardware fix"), FIX).noted(format!("{name}.json"));
        match (fix, reason) {
            (Some(fix), _) => {
                group.row(crate::locale::label("Fix"), fix.title.clone());
                let current = std::fs::read(directory.join(format!("{name}.json")))
                    .ok()
                    .map(|bytes| {
                        use sha2::Digest;
                        sha2::Sha256::digest(bytes)
                            .iter()
                            .map(|byte| format!("{byte:02x}"))
                            .collect::<String>()
                    });
                let record = applied.get(&name);
                let (status, tone) = if !fixes::matches(&fix, machine) {
                    ("Not for this computer: setup leaves it out", Tone::Normal)
                } else if record.is_some_and(|record| !record.complete) {
                    // Setup records its intent before writing and marks it
                    // complete after the last file, so this one stopped
                    // partway and its files may be missing or partial.
                    (
                        "Setup did not finish: run sudo make run-fast again, then restart",
                        Tone::Bad,
                    )
                } else if record
                    .is_some_and(|record| current.as_deref() == Some(record.source_sha256.as_str()))
                {
                    ("Applied", Tone::Good)
                } else {
                    (
                        "Not applied yet: run sudo make run-fast, then restart",
                        Tone::Bad,
                    )
                };
                group.toned(
                    crate::locale::label("Status"),
                    crate::locale::label(status),
                    tone,
                );
                for action in &fix.actions {
                    group.row(crate::locale::label("Change"), fixes::describe(action));
                }
            }
            (None, reason) => {
                let reason = reason.unwrap_or_default();
                group.toned(
                    crate::locale::label("Status"),
                    crate::locale::label_message_raw(
                        "Not a valid fix: {reason}",
                        &[("reason", &reason)],
                        format!("Not a valid fix: {reason}"),
                    ),
                    Tone::Bad,
                )
            }
        }
        category.add(group);
    }
    // Fixes removed from the folder are taken back by the next setup.
    let removed: Vec<String> = applied
        .keys()
        .filter(|name| !directory.join(format!("{name}.json")).exists())
        .cloned()
        .collect();
    if !removed.is_empty() {
        let mut group = Group::new(crate::locale::label("Removed hardware fixes"), FIX);
        group.toned(
            crate::locale::label("Status"),
            crate::locale::label(
                "Still applied: run sudo make run-fast to take them back, then restart",
            ),
            Tone::Bad,
        );
        for name in removed {
            group.row(crate::locale::label("Fix"), name);
        }
        category.add(group);
    }
    let mut identity = Group::new(
        crate::locale::label("Identity a hardware fix can match"),
        FIX,
    )
    .noted(directory.display().to_string());
    for (field, value) in fixes::identity(machine) {
        group_identity(&mut identity, field, value);
    }
    category.add(identity);
}

fn group_identity(group: &mut Group, field: &str, value: String) {
    group.row(format!("dmi.{field}"), value);
}

#[cfg(test)]
mod tests {
    use super::{category as readiness, ArchKernel, Family};
    use crate::report::{Category, Group, Tone};
    use crate::scratch::{maybe_value as value, row, Scratch};

    fn machine(name: &str, os: &str) -> Scratch {
        let scratch = Scratch::new(&format!("readiness-{name}"));
        scratch.write("etc/os-release", os);
        scratch
    }

    fn pci(scratch: &Scratch, address: &str, ids: (u32, u32), class: u32, driver: Option<&str>) {
        let base = format!("sys/bus/pci/devices/{address}");
        scratch.write(&format!("{base}/vendor"), &format!("0x{:04x}\n", ids.0));
        scratch.write(&format!("{base}/device"), &format!("0x{:04x}\n", ids.1));
        scratch.write(&format!("{base}/class"), &format!("0x{class:06x}\n"));
        if let Some(driver) = driver {
            scratch.link(
                &format!("{base}/driver"),
                &format!("../../../bus/pci/drivers/{driver}"),
            );
        }
    }

    fn groups<'a>(category: &'a Category, title: &str) -> Vec<&'a Group> {
        category
            .groups
            .iter()
            .filter(|group| group.title == title)
            .collect()
    }

    #[track_caller]
    fn status(group: &Group) -> (&str, Tone) {
        let row = row(group, "Status");
        (row.value.as_str(), row.tone)
    }

    const UBUNTU: &str = "NAME=\"Ubuntu\"\nID=ubuntu\nID_LIKE=debian\n";
    const MINT: &str = "NAME=\"Linux Mint\"\nID=linuxmint\nID_LIKE=\"ubuntu debian\"\n";
    const ARCH: &str = "NAME=\"Arch Linux\"\nID=arch\n";
    const FEDORA: &str = "NAME=\"Fedora Linux\"\nID=fedora\n";
    const POP: &str = "NAME=\"Pop!_OS\"\nID=pop\nID_LIKE=\"ubuntu debian\"\n";
    const GENTOO: &str = "NAME=Gentoo\nID=gentoo\n";

    #[test]
    fn the_distribution_decides_which_commands_are_written() {
        for (os, family) in [
            (UBUNTU, Family::Ubuntu),
            (MINT, Family::Ubuntu),
            (POP, Family::Ubuntu),
            (ARCH, Family::Arch),
            (FEDORA, Family::Fedora),
            (GENTOO, Family::Other),
        ] {
            let scratch = machine("family", os);
            assert_eq!(Family::of(&scratch.machine()), family, "{os}");
        }
    }

    #[test]
    fn an_nvidia_card_on_nouveau_is_offered_every_driver_and_given_none() {
        let scratch = machine("nouveau", ARCH);
        pci(
            &scratch,
            "0000:03:00.0",
            (0x10de, 0x2204),
            0x030000,
            Some("nouveau"),
        );
        let category = readiness(&scratch.machine(), None);
        let driver = groups(&category, "Graphics driver")[0];
        assert_eq!(
            status(driver),
            ("In use: nouveau, the open-source driver", Tone::Normal),
            "nouveau is a working choice, not a fault"
        );
        assert_eq!(
            value(driver, "Generation"),
            Some("GeForce 16, RTX 20 or newer")
        );
        assert!(value(driver, "Keep nouveau").is_some());
        assert_eq!(
            value(driver, "NVIDIA's open kernel modules"),
            Some("sudo pacman -S nvidia-open")
        );
    }

    #[test]
    fn arch_offers_the_open_modules_built_for_the_running_kernel() {
        const PREBUILT: &str = "NVIDIA's open kernel modules";
        const BUILT_HERE: &str = "NVIDIA's open kernel modules, built for your kernel";
        for (case, release, label, command) in [
            ("none", None, PREBUILT, "sudo pacman -S nvidia-open"),
            (
                "arch",
                Some("6.12.4-arch1-1"),
                PREBUILT,
                "sudo pacman -S nvidia-open",
            ),
            (
                "lts",
                Some("6.6.65-1-lts"),
                PREBUILT,
                "sudo pacman -S nvidia-open-lts",
            ),
            (
                "zen",
                Some("6.12.4-zen1-1-zen"),
                BUILT_HERE,
                "sudo pacman -S nvidia-open-dkms linux-zen-headers",
            ),
            (
                "hardened",
                Some("6.12.4-hardened1-1-hardened"),
                BUILT_HERE,
                "sudo pacman -S nvidia-open-dkms linux-hardened-headers",
            ),
            (
                "custom",
                Some("6.13.0-custom"),
                BUILT_HERE,
                "sudo pacman -S nvidia-open-dkms <kernel>-headers",
            ),
        ] {
            let scratch = machine(&format!("kernel-{case}"), ARCH);
            if let Some(release) = release {
                scratch.write("proc/sys/kernel/osrelease", &format!("{release}\n"));
            }
            pci(
                &scratch,
                "0000:03:00.0",
                (0x10de, 0x2204),
                0x030000,
                Some("nouveau"),
            );
            let category = readiness(&scratch.machine(), None);
            let driver = groups(&category, "Graphics driver")[0];
            assert_eq!(value(driver, label), Some(command), "{case}");
            let other = if label == PREBUILT {
                BUILT_HERE
            } else {
                PREBUILT
            };
            assert!(value(driver, other).is_none(), "{case}");
        }
    }

    #[test]
    fn arch_kernel_flavour_is_read_after_the_package_release() {
        assert_eq!(
            ArchKernel::of(Some("6.6.58-rt45-1-rt-lts")),
            ArchKernel::Other("linux-rt-lts-headers".into()),
            "the realtime LTS kernel is not linux-lts"
        );
        assert_eq!(
            ArchKernel::of(Some("6.12.1-rt7-1-rt")),
            ArchKernel::Other("linux-rt-headers".into())
        );
        assert_eq!(
            ArchKernel::of(Some("6.6.65-1-MANJARO")),
            ArchKernel::Other("<kernel>-headers".into()),
            "an unknown flavour's headers package is not guessed"
        );
    }

    #[test]
    fn an_older_nvidia_card_is_offered_only_the_drivers_that_still_support_it() {
        let scratch = machine("pascal", FEDORA);
        pci(
            &scratch,
            "0000:03:00.0",
            (0x10de, 0x1b80),
            0x030000,
            Some("nouveau"),
        );
        let category = readiness(&scratch.machine(), None);
        let driver = groups(&category, "Graphics driver")[0];
        assert!(value(driver, "NVIDIA's open kernel modules").is_none());
        assert!(value(driver, "NVIDIA's driver, with its open kernel modules").is_none());
        assert!(value(driver, "First add RPM Fusion")
            .is_some_and(|command| command.contains("rpmfusion-nonfree-release")));
        assert_eq!(
            value(driver, "NVIDIA's closed 580 driver"),
            Some("sudo dnf install xorg-x11-drv-nvidia-580xx akmod-nvidia-580xx")
        );

        let scratch = machine("kepler", UBUNTU);
        pci(
            &scratch,
            "0000:03:00.0",
            (0x10de, 0x1180),
            0x030000,
            Some("nouveau"),
        );
        let category = readiness(&scratch.machine(), None);
        let driver = groups(&category, "Graphics driver")[0];
        assert_eq!(value(driver, "Generation"), Some("GeForce 700 or older"));
        assert!(value(driver, "NVIDIA's closed driver").is_none());
        assert!(value(driver, "NVIDIA's driver").is_some());
    }

    #[test]
    fn a_working_driver_is_reported_as_ready_with_nothing_to_install() {
        let scratch = machine("amd", UBUNTU);
        pci(
            &scratch,
            "0000:c5:00.0",
            (0x1002, 0x1234),
            0x030000,
            Some("amdgpu"),
        );
        scratch.write("usr/share/vulkan/icd.d/radeon_icd.json", "{}");
        scratch.write("usr/lib/x86_64-linux-gnu/dri/radeonsi_drv_video.so", "");
        scratch.write("usr/bin/fwupdmgr", "");
        let category = readiness(&scratch.machine(), None);
        assert_eq!(
            status(groups(&category, "Graphics driver")[0]),
            ("In use: amdgpu", Tone::Good)
        );
        assert_eq!(
            status(groups(&category, "Vulkan driver")[0]),
            ("Installed", Tone::Good)
        );
        assert_eq!(
            status(groups(&category, "Video acceleration")[0]),
            ("Installed", Tone::Good)
        );
        assert_eq!(category.summary, "Nothing missing");
        assert!(
            category
                .groups
                .iter()
                .all(|group| value(group, "Install").is_none()),
            "a ready machine is asked to install nothing"
        );
    }

    #[test]
    fn missing_graphics_packages_are_suggested_for_this_distribution() {
        let scratch = machine("intel", FEDORA);
        pci(
            &scratch,
            "0000:00:02.0",
            (0x8086, 0x7d55),
            0x030000,
            Some("xe"),
        );
        let category = readiness(&scratch.machine(), None);
        let vulkan = groups(&category, "Vulkan driver")[0];
        assert_eq!(status(vulkan), ("Not installed", Tone::Bad));
        assert_eq!(
            value(vulkan, "Install"),
            Some("sudo dnf install mesa-vulkan-drivers")
        );
        let video = groups(&category, "Video acceleration")[0];
        assert_eq!(status(video).1, Tone::Bad);
        assert_eq!(
            value(video, "Install"),
            Some("sudo dnf install libva-intel-media-driver")
        );
        assert!(value(
            video,
            "Intel graphics from 2013 or earlier, from RPM Fusion"
        )
        .is_some_and(|command| command.contains("libva-intel-driver")));
        assert_eq!(category.summary, "2 things to look at");
    }

    #[test]
    fn a_distribution_without_commands_is_told_every_familys_package_name() {
        let scratch = machine("other", GENTOO);
        let category = readiness(&scratch.machine(), None);
        let updates = groups(&category, "Firmware updates")[0];
        assert_eq!(status(updates), ("fwupd is not installed", Tone::Normal));
        assert_eq!(
            value(updates, "Package names"),
            Some("Ubuntu: fwupd · Arch: fwupd · Fedora: fwupd")
        );
    }

    #[test]
    fn intel_sound_without_its_firmware_is_a_finding() {
        let scratch = machine("sof", UBUNTU);
        pci(
            &scratch,
            "0000:00:1f.3",
            (0x8086, 0x51c8),
            0x040100,
            Some("sof-audio-pci-intel-tgl"),
        );
        let silent = readiness(&scratch.machine(), None);
        let firmware = groups(&silent, "Intel audio firmware")[0];
        assert_eq!(status(firmware).1, Tone::Bad);
        assert_eq!(
            value(firmware, "Install"),
            Some("sudo apt install firmware-sof-signed")
        );

        scratch.directory("usr/lib/firmware/intel/sof-ipc4");
        let working = readiness(&scratch.machine(), None);
        assert_eq!(
            status(groups(&working, "Intel audio firmware")[0]),
            ("Installed", Tone::Good)
        );
    }

    #[test]
    fn only_devices_a_person_would_miss_are_reported_without_a_driver() {
        let scratch = machine("unclaimed", ARCH);
        // A Wi-Fi adapter nothing claimed, which is the one worth reporting.
        pci(&scratch, "0000:02:00.0", (0x14e4, 0x43a0), 0x028000, None);
        // A host bridge and a signal-processing controller are often left
        // unclaimed on purpose.
        pci(&scratch, "0000:00:00.0", (0x8086, 0x7d14), 0x060000, None);
        pci(&scratch, "0000:00:04.0", (0x8086, 0x7d03), 0x118000, None);
        let category = readiness(&scratch.machine(), None);
        let unclaimed = groups(&category, "Device without a driver");
        assert_eq!(unclaimed.len(), 1, "{unclaimed:?}");
        assert_eq!(value(unclaimed[0], "Device ID"), Some("14e4:43a0"));
        assert_eq!(status(unclaimed[0]).1, Tone::Bad);
    }

    #[test]
    fn hardware_fixes_say_whether_they_match_and_whether_setup_applied_them() {
        let scratch = machine("fixes", ARCH);
        scratch.write("sys/class/dmi/id/sys_vendor", "LENOVO\n");
        let fix = r#"{"version": 1, "title": "Bass speakers",
            "match": {"dmi": {"sys_vendor": "LENOVO"}},
            "actions": [{"kind": "block-module", "module": "clevo_xsm_wmi"}]}"#;
        scratch.write("fixes/bass.json", fix);
        scratch.write("fixes/other.json", &fix.replace("LENOVO", "ASUSTeK"));
        scratch.write("fixes/broken.json", "{");
        let directory = scratch.path().join("fixes");
        let page = readiness(&scratch.machine(), Some(&directory));
        let fixes = groups(&page, "Hardware fix");
        let status_of = |file: &str| {
            fixes
                .iter()
                .find(|group| group.note.as_deref() == Some(file))
                .map(|group| status(group))
                .unwrap_or_else(|| panic!("no panel for {file}"))
        };
        assert_eq!(
            status_of("bass.json").1,
            Tone::Bad,
            "matching, not yet applied"
        );
        assert_eq!(
            status_of("other.json").1,
            Tone::Normal,
            "for another computer"
        );
        assert!(status_of("broken.json").0.starts_with("Not a valid fix"));
        assert_eq!(
            value(
                groups(&page, "Identity a hardware fix can match")[0],
                "dmi.sys_vendor"
            ),
            Some("LENOVO")
        );

        use sha2::Digest;
        let sha: String = sha2::Sha256::digest(fix.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        scratch.write(
            "var/lib/seeddesk/hardware-fixes-v1.json",
            &format!(r#"{{"version": 1, "applied": {{"bass": {{"source_sha256": "{sha}", "state": "complete", "files": {{}}}}, "gone": {{"source_sha256": "00", "state": "complete", "files": {{}}}}}}}}"#),
        );
        let page = readiness(&scratch.machine(), Some(&directory));
        let bass = groups(&page, "Hardware fix")
            .into_iter()
            .find(|group| group.note.as_deref() == Some("bass.json"))
            .unwrap();
        assert_eq!(status(bass), ("Applied", Tone::Good));
        let removed = groups(&page, "Removed hardware fixes")[0];
        assert_eq!(value(removed, "Fix"), Some("gone"));

        // Setup records the same file as pending before writing it; a setup
        // that stopped there has not applied the fix, whatever the hash says.
        scratch.write(
            "var/lib/seeddesk/hardware-fixes-v1.json",
            &format!(r#"{{"version": 1, "applied": {{"bass": {{"source_sha256": "{sha}", "state": "pending", "files": {{}}}}}}}}"#),
        );
        let page = readiness(&scratch.machine(), Some(&directory));
        let bass = groups(&page, "Hardware fix")
            .into_iter()
            .find(|group| group.note.as_deref() == Some("bass.json"))
            .unwrap();
        assert_eq!(
            status(bass),
            (
                "Setup did not finish: run sudo make run-fast again, then restart",
                Tone::Bad
            )
        );
    }
}
