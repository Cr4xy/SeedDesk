//! The drives: what they are, how big, how they are attached, what is on them,
//! and what has been read off them since the machine started.

use seeddesk_app_drawing::widget_source;
use seeddesk_app_services::regional;
use std::collections::BTreeMap;

use seeddesk_app_services::files::format_size;

use crate::format;
use crate::machine::Machine;
use crate::probe::util::{self, SECTOR_BYTES};
use crate::report::{Category, Group, Tone};
use seeddesk_app_drawing::widget::WidgetSource;

pub const DRIVE: WidgetSource = widget_source!(Definition);
pub const VIRTUAL: WidgetSource = widget_source!(Definition);
pub const FILESYSTEMS: WidgetSource = widget_source!(Definition);

pub fn category(machine: &Machine) -> Category {
    let mut category = Category::new("storage", crate::locale::label("Storage"));
    let drives = drives(machine);
    let mounts = mounts(machine);
    for name in &drives {
        category.add(drive(machine, name, &mounts));
    }
    category.add(virtual_devices(machine, &mounts));
    category.add(filesystems(&mounts));
    category.set_summary(summary(machine, &drives));
    category
}

fn summary(machine: &Machine, drives: &[String]) -> crate::locale::Label {
    if drives.is_empty() {
        return crate::locale::label("Storage");
    }
    let total: u64 = drives
        .iter()
        .filter_map(|name| capacity(machine, name))
        .sum();
    if total > 0 {
        crate::locale::label_plural(
            "summary.drives.capacity",
            drives.len() as u64,
            &[("capacity", &format_size(total))],
        )
    } else {
        crate::locale::label_plural("summary.drives", drives.len() as u64, &[])
    }
}

/// Filters /sys/block to physical drives, excluding virtual devices (loop, dm-*, md*, zram*) which
/// are counted separately instead of shown as drive panels.
pub fn drives(machine: &Machine) -> Vec<String> {
    machine
        .entries("sys/block")
        .into_iter()
        .filter(|name| !is_virtual(name))
        .collect()
}

fn is_virtual(name: &str) -> bool {
    ["loop", "ram", "dm-", "md", "zram", "nbd", "sr", "zd"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

pub fn capacity(machine: &Machine, name: &str) -> Option<u64> {
    machine
        .number(&format!("sys/block/{name}/size"))
        .map(|sectors| sectors.saturating_mul(SECTOR_BYTES))
}

fn transport(machine: &Machine, name: &str) -> Option<String> {
    let device = format!("sys/block/{name}/device");
    if let Some(kind) = machine.line(&format!("{device}/transport")) {
        return Some(match kind.as_str() {
            "pcie" => "NVMe over PCI Express".to_owned(),
            other => other.to_owned(),
        });
    }
    if name.starts_with("nvme") {
        return Some("NVMe".to_owned());
    }
    if name.starts_with("mmcblk") {
        return Some("SD or eMMC".to_owned());
    }
    if name.starts_with("vd") {
        return Some("virtio".to_owned());
    }
    // A SCSI disk names its own kind in the link its `device` symlink follows,
    // which is where a USB stick is told apart from a SATA disk.
    let target = machine
        .link_target(&format!("sys/block/{name}"))
        .unwrap_or_default();
    for (needle, name) in [
        ("usb", "USB"),
        ("ata", "SATA or PATA"),
        ("nvme", "NVMe"),
        ("virtio", "virtio"),
        ("mmc", "SD or eMMC"),
    ] {
        if crate::report::contains_ignoring_case(&target, needle) {
            return Some(name.to_owned());
        }
    }
    None
}

/// Returns a drive's display name cheaply for the overview without reading partitions, mounts, and
/// stats as drive() does.
pub fn drive_name(machine: &Machine, name: &str) -> String {
    machine
        .line(&format!("sys/block/{name}/device/model"))
        .and_then(|model| format::tidy(&model))
        .unwrap_or_else(|| format!("Drive {name}"))
}

pub fn drive(machine: &Machine, name: &str, mounts: &Mounts) -> Group {
    let block = format!("sys/block/{name}");
    let device = format!("{block}/device");
    let queue = format!("{block}/queue");
    let model = machine
        .line(&format!("{device}/model"))
        .and_then(|model| format::tidy(&model));
    let mut group = Group::new(drive_name(machine, name), DRIVE).noted(format!("/dev/{name}"));
    group.row(crate::locale::label("Device"), format!("/dev/{name}"));
    group.maybe(crate::locale::label("Model"), model);
    group.optional(
        crate::locale::label("Vendor"),
        machine
            .line(&format!("{device}/vendor"))
            .and_then(|vendor| format::tidy(&vendor)),
    );
    group.maybe(
        crate::locale::label("Serial"),
        machine
            .line(&format!("{device}/serial"))
            .and_then(|serial| format::tidy(&serial)),
    );
    group.optional(
        crate::locale::label("Firmware"),
        machine
            .line(&format!("{device}/firmware_rev"))
            .or_else(|| machine.line(&format!("{device}/rev")))
            .and_then(|revision| format::tidy(&revision)),
    );
    group.optional(
        crate::locale::label("World-wide name"),
        machine.line(&format!("{block}/wwid")),
    );
    group.maybe(
        crate::locale::label("Capacity"),
        capacity(machine, name).map(format::disk_capacity),
    );
    group.maybe(
        crate::locale::label("Attached by"),
        transport(machine, name),
    );
    group.maybe(
        crate::locale::label("Kind"),
        machine
            .flag(&format!("{queue}/rotational"))
            .map(|rotating| {
                if rotating {
                    "Rotating disk"
                } else {
                    "Solid state"
                }
                .to_owned()
            }),
    );
    group.optional(
        crate::locale::label("Removable"),
        machine
            .flag(&format!("{block}/removable"))
            .map(|removable| {
                if removable {
                    crate::locale::label("Yes")
                } else {
                    crate::locale::label("No")
                }
            }),
    );
    if machine.flag(&format!("{block}/ro")) == Some(true) {
        group.toned(
            crate::locale::label("Read-only"),
            crate::locale::label("Yes"),
            Tone::Bad,
        );
    }
    group.optional(
        crate::locale::label("Logical block size"),
        machine
            .number(&format!("{queue}/logical_block_size"))
            .map(|size| format!("{size} bytes", size = regional::integer(size))),
    );
    group.optional(
        crate::locale::label("Physical block size"),
        machine
            .number(&format!("{queue}/physical_block_size"))
            .map(|size| format!("{size} bytes", size = regional::integer(size))),
    );
    group.optional(
        crate::locale::label("Optimal transfer size"),
        machine
            .number(&format!("{queue}/optimal_io_size"))
            .filter(|size| *size > 0)
            .map(format::bytes),
    );
    group.optional(
        crate::locale::label("Scheduler"),
        machine
            .line(&format!("{queue}/scheduler"))
            .and_then(|line| selected(&line)),
    );
    group.optional(
        crate::locale::label("Queue depth"),
        machine
            .number(&format!("{block}/queue_depth"))
            .or_else(|| machine.number(&format!("{device}/queue_depth")))
            .map(|depth| depth.to_string()),
    );
    group.optional(
        crate::locale::label("Request allocation limit"),
        machine
            .number(&format!("{queue}/nr_requests"))
            .map(regional::integer),
    );
    group.optional(
        crate::locale::label("Read-ahead"),
        machine
            .number(&format!("{queue}/read_ahead_kb"))
            .map(|kb| format::bytes(kb.saturating_mul(1024))),
    );
    group.optional(
        crate::locale::label("Write cache"),
        machine.line(&format!("{queue}/write_cache")),
    );
    group.optional(
        crate::locale::label("Discard"),
        machine
            .number(&format!("{queue}/discard_max_bytes"))
            .map(|max| {
                if max == 0 {
                    "Not supported".to_owned()
                } else {
                    format!("Up to {} at a time", format::bytes(max))
                }
            }),
    );
    group.optional(
        crate::locale::label("Controller state"),
        machine.line(&format!("{device}/state")),
    );
    group.optional(
        crate::locale::label("NVMe queues"),
        machine
            .number(&format!("{device}/queue_count"))
            .map(regional::integer),
    );
    for sensors in util::hwmon_directories(machine, &device) {
        group.optional(
            crate::locale::label("Temperature"),
            machine
                .signed(&format!("{sensors}/temp1_input"))
                .map(format::millidegrees),
        );
    }

    if let Some(points) = mounts.get(name) {
        group.row(crate::locale::label("Mounted at"), describe_mounts(points));
    }
    let partitions = partitions(machine, name);
    if !partitions.is_empty() {
        group.row(
            crate::locale::label("Partitions"),
            partitions.len().to_string(),
        );
        for partition in &partitions {
            let size = capacity_of_partition(machine, name, partition)
                .map(format::disk_capacity)
                .unwrap_or_else(|| crate::report::ABSENT.to_owned());
            let mounted = match mounts.get(partition) {
                Some(points) => format!(", mounted at {}", describe_mounts(points)),
                None => String::new(),
            };
            group.row(format!("/dev/{partition}"), format!("{size}{mounted}"));
        }
    }

    // `stat` counts what has happened to the drive since the machine started:
    // completed reads, sectors read, completed writes, sectors written.
    if let Some(line) = machine.line(&format!("{block}/stat")) {
        let fields: Vec<u64> = line
            .split_whitespace()
            .filter_map(|value| value.parse().ok())
            .collect();
        if fields.len() >= 8 {
            group.row(
                crate::locale::label("Read since boot"),
                format!(
                    "{} in {} requests",
                    format::bytes(fields[2].saturating_mul(SECTOR_BYTES)),
                    format::thousands(fields[0])
                ),
            );
            group.row(
                crate::locale::label("Written since boot"),
                format!(
                    "{} in {} requests",
                    format::bytes(fields[6].saturating_mul(SECTOR_BYTES)),
                    format::thousands(fields[4])
                ),
            );
        }
    }
    group
}

/// The partitions of one drive, which `sysfs` puts inside the drive's own
/// directory under names beginning with the drive's.
pub fn partitions(machine: &Machine, drive: &str) -> Vec<String> {
    machine
        .entries(&format!("sys/block/{drive}"))
        .into_iter()
        .filter(|name| {
            name.starts_with(drive)
                && name != drive
                && machine.exists(&format!("sys/block/{drive}/{name}/partition"))
        })
        .collect()
}

fn capacity_of_partition(machine: &Machine, drive: &str, partition: &str) -> Option<u64> {
    machine
        .number(&format!("sys/block/{drive}/{partition}/size"))
        .map(|sectors| sectors.saturating_mul(SECTOR_BYTES))
}

/// Everything mounted, by the device name it was mounted from: the mount point,
/// the filesystem, and the options.
pub type Mounts = BTreeMap<String, Vec<(String, String, String)>>;

pub fn mounts(machine: &Machine) -> Mounts {
    let mut mounts = Mounts::new();
    let Some(text) = machine
        .text("proc/self/mounts")
        .or_else(|| machine.text("proc/mounts"))
    else {
        return mounts;
    };
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [source, point, kind, options, ..] = fields.as_slice() else {
            continue;
        };
        let Some(device) = source.strip_prefix("/dev/") else {
            continue;
        };
        // A mount table escapes spaces, tabs, newlines, and backslashes in octal (\040, \011,
        // \012, \134); decode in one pass so an escaped backslash before digits stays literal.
        let point = unescape_mount_path(point);
        mounts.entry(device.to_owned()).or_default().push((
            point,
            (*kind).to_owned(),
            (*options).to_owned(),
        ));
    }
    mounts
}

fn unescape_mount_path(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(slash) = rest.find('\\') {
        out.push_str(&rest[..slash]);
        let after = &rest[slash + 1..];
        let decoded = match after.get(..3) {
            Some("040") => Some(' '),
            Some("011") => Some('\t'),
            Some("012") => Some('\n'),
            Some("134") => Some('\\'),
            _ => None,
        };
        if let Some(character) = decoded {
            out.push(character);
            rest = &after[3..];
        } else {
            out.push('\\');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

pub fn virtual_devices(machine: &Machine, mounts: &Mounts) -> Group {
    let mut group = Group::new(crate::locale::label("Virtual block devices"), VIRTUAL);
    let mut kinds: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for name in machine.entries("sys/block") {
        let kind = if name.starts_with("loop") {
            "Loop devices"
        } else if name.starts_with("dm-") {
            "Device-mapper targets"
        } else if name.starts_with("md") {
            "Software RAID arrays"
        } else if name.starts_with("zram") {
            "Compressed memory devices"
        } else if name.starts_with("sr") {
            "Optical drives"
        } else if name.starts_with("ram") {
            "RAM disks"
        } else {
            continue;
        };
        kinds.entry(kind).or_default().push(name);
    }
    for (kind, names) in kinds {
        // A loop device that nothing is mounted from is one of the dozens the
        // system keeps ready, and saying so is the point of counting them.
        let used = names
            .iter()
            .filter(|name| {
                mounts.contains_key(*name)
                    || machine
                        .number(&format!("sys/block/{name}/size"))
                        .unwrap_or(0)
                        > 0
            })
            .count();
        group.row(
            kind,
            if used == names.len() {
                regional::integer(names.len())
            } else {
                format!(
                    "{} ({} in use)",
                    regional::integer(names.len()),
                    regional::integer(used)
                )
            },
        );
    }
    group
}

fn describe_mounts(points: &[(String, String, String)]) -> String {
    points
        .iter()
        .map(|(point, kind, _)| format!("{point} ({kind})"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn filesystems(mounts: &Mounts) -> Group {
    let mut group = Group::new(crate::locale::label("Mounted filesystems"), FILESYSTEMS);
    let mut listed: Vec<(String, String)> = mounts
        .iter()
        .flat_map(|(device, points)| {
            points.iter().map(move |(point, kind, options)| {
                let writable = if options.split(',').any(|option| option == "ro") {
                    ", read-only"
                } else {
                    ""
                };
                (point.clone(), format!("/dev/{device}, {kind}{writable}"))
            })
        })
        .collect();
    listed.sort();
    for (point, description) in listed {
        group.row(point, description);
    }
    group
}

/// The chosen option out of a `sysfs` line that lists them all with the current
/// one in square brackets, as a request queue's scheduler is written.
fn selected(line: &str) -> Option<String> {
    line.split_whitespace()
        .find_map(|word| word.strip_prefix('[')?.strip_suffix(']'))
        .map(str::to_owned)
        .or_else(|| Some(line.to_owned()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn nested_device_mount_sources_keep_their_namespace_and_every_mount() {
        let scratch = Scratch::new("nested-mounts");
        scratch.write("proc/self/mounts", "/dev/mapper/cryptroot / ext4 rw 0 0\n/dev/mapper/cryptroot /second ext4 rw 0 0\n/dev/cryptroot /other xfs ro 0 0\n");
        let mounts = mounts(&scratch.machine());
        assert_eq!(mounts.len(), 2);
        assert_eq!(mounts["mapper/cryptroot"][0].0, "/");
        let group = super::filesystems(&mounts);
        assert_eq!(value(&group, "/"), "/dev/mapper/cryptroot, ext4");
        assert_eq!(value(&group, "/second"), "/dev/mapper/cryptroot, ext4");
        assert_eq!(value(&group, "/other"), "/dev/cryptroot, xfs, read-only");
    }

    use super::{category, drives, mounts, partitions, selected};
    use crate::scratch::{value, Scratch};

    fn workstation(name: &str) -> Scratch {
        let scratch = Scratch::new(&format!("storage-{name}"));
        scratch.write_under(
            "sys/block/nvme0n1",
            &[
                ("size", "3907029168\n"),
                ("removable", "0\n"),
                ("ro", "0\n"),
                ("wwid", "eui.0000000000000001\n"),
                (
                    "stat",
                    "  1000 20 320000 900 500 10 160000 400 0 900 1300\n",
                ),
                ("queue/rotational", "0\n"),
                ("queue/logical_block_size", "512\n"),
                ("queue/physical_block_size", "512\n"),
                ("queue/scheduler", "[none] mq-deadline\n"),
                ("queue/discard_max_bytes", "2199023255040\n"),
                ("queue/read_ahead_kb", "128\n"),
                ("device/model", "Acme SSD Rapid 9000 2TB                 \n"),
                ("device/serial", "TEST-NVME-0001     \n"),
                ("device/firmware_rev", "EX1234AB\n"),
                ("device/transport", "pcie\n"),
                ("device/state", "live\n"),
                ("device/hwmon2/temp1_input", "41850\n"),
                ("nvme0n1p1/partition", "1\n"),
                ("nvme0n1p1/size", "3905974272\n"),
            ],
        );

        // A rotating SATA disk with no partition table.
        // As on a real machine, where `/sys/block/sda` is a link into the
        // device tree and the path it lands in is what says how it is attached.
        let sda = "sys/devices/pci0000:00/0000:00:17.0/ata3/host2/target2:0:0/2:0:0:0/block/sda";
        scratch.write_under(
            sda,
            &[
                ("size", "7814037168\n"),
                ("queue/rotational", "1\n"),
                ("device/model", "Acme Disk 4000HD\n"),
                ("device/vendor", "ATA     \n"),
            ],
        );
        scratch.link(
            "sys/block/sda",
            "../devices/pci0000:00/0000:00:17.0/ata3/host2/target2:0:0/2:0:0:0/block/sda",
        );

        for index in 0..4 {
            scratch.write(&format!("sys/block/loop{index}/size"), "0\n");
        }
        scratch.write_all(&[
            ("sys/block/loop4/size", "204800\n"),
            ("sys/block/dm-0/size", "3905974272\n"),
            (
                "proc/self/mounts",
                "/dev/nvme0n1p1 / ext4 rw,relatime 0 0\n\
                 /dev/sda /mnt/my\\040archive xfs ro,relatime 0 0\n\
                 proc /proc proc rw 0 0\n",
            ),
        ]);
        scratch
    }

    #[test]
    fn the_drives_are_the_block_devices_that_are_really_drives() {
        let scratch = workstation("drives");
        assert_eq!(
            drives(&scratch.machine()),
            vec!["nvme0n1", "sda"],
            "a loop device is a mounted file, not a drive"
        );
    }

    #[test]
    fn a_drive_is_named_by_its_model_and_measured_both_ways() {
        let scratch = workstation("named");
        let category = category(&scratch.machine());
        assert_eq!(category.id, "storage");
        assert_eq!(category.summary, "2 drives \u{b7} 6.0 TB");
        let disk = &category.groups[0];
        assert_eq!(disk.title, "Acme SSD Rapid 9000 2TB");
        assert_eq!(disk.note.as_deref(), Some("/dev/nvme0n1"));
        assert_eq!(value(disk, "Serial"), "TEST-NVME-0001");
        assert_eq!(value(disk, "Firmware"), "EX1234AB");
        assert_eq!(value(disk, "Capacity"), "2.0 TB (1.8 TiB)");
        assert_eq!(value(disk, "Attached by"), "NVMe over PCI Express");
        assert_eq!(value(disk, "Kind"), "Solid state");
        assert_eq!(value(disk, "Scheduler"), "none");
        assert_eq!(value(disk, "Temperature"), "41.9 \u{b0}C");
        assert_eq!(value(disk, "Read since boot"), "156 MiB in 1,000 requests");
        assert_eq!(value(disk, "Written since boot"), "78 MiB in 500 requests");
    }

    #[test]
    fn a_partition_is_listed_with_its_size_and_where_it_is_mounted() {
        let scratch = workstation("partitions");
        let machine = scratch.machine();
        assert_eq!(partitions(&machine, "nvme0n1"), vec!["nvme0n1p1"]);
        let disk = super::drive(&machine, "nvme0n1", &mounts(&machine));
        assert_eq!(value(&disk, "Partitions"), "1");
        assert_eq!(
            value(&disk, "/dev/nvme0n1p1"),
            "2.0 TB (1.8 TiB), mounted at / (ext4)"
        );
    }

    #[test]
    fn a_whole_drive_mounted_without_a_partition_table_says_where_it_is() {
        let scratch = workstation("wholedisk");
        let machine = scratch.machine();
        let disk = super::drive(&machine, "sda", &mounts(&machine));
        assert_eq!(value(&disk, "Kind"), "Rotating disk");
        assert_eq!(value(&disk, "Vendor"), "ATA");
        assert_eq!(value(&disk, "Attached by"), "SATA or PATA");
        assert_eq!(
            value(&disk, "Mounted at"),
            "/mnt/my archive (xfs)",
            "a mount point with a space in it is an ordinary mount point"
        );
    }

    #[test]
    fn the_devices_that_are_not_drives_are_counted_rather_than_described() {
        let scratch = workstation("virtual");
        let machine = scratch.machine();
        let group = super::virtual_devices(&machine, &mounts(&machine));
        assert_eq!(value(&group, "Loop devices"), "5 (1 in use)");
        assert_eq!(value(&group, "Device-mapper targets"), "1");
    }

    #[test]
    fn the_mount_table_is_read_by_the_device_each_filesystem_came_from() {
        let scratch = workstation("mounts");
        let mounts = mounts(&scratch.machine());
        assert_eq!(
            mounts.len(),
            2,
            "a filesystem from no device is not a drive"
        );
        assert_eq!(mounts["nvme0n1p1"][0].0, "/");
        assert_eq!(mounts["sda"][0].1, "xfs");
        let group = super::filesystems(&mounts);
        assert_eq!(value(&group, "/"), "/dev/nvme0n1p1, ext4");
        assert_eq!(value(&group, "/mnt/my archive"), "/dev/sda, xfs, read-only");
    }

    #[test]
    fn drive_and_partition_rows_include_every_mount_point() {
        let scratch = workstation("all-mounts");
        scratch.write("proc/self/mounts", "/dev/sda /one xfs rw 0 0\n/dev/sda /two xfs rw 0 0\n/dev/nvme0n1p1 / ext4 rw 0 0\n/dev/nvme0n1p1 /second ext4 rw 0 0\n");
        let machine = scratch.machine();
        let mounts = mounts(&machine);
        assert_eq!(
            value(&super::drive(&machine, "sda", &mounts), "Mounted at"),
            "/one (xfs), /two (xfs)"
        );
        assert!(value(
            &super::drive(&machine, "nvme0n1", &mounts),
            "/dev/nvme0n1p1"
        )
        .ends_with("mounted at / (ext4), /second (ext4)"));
        assert_eq!(super::filesystems(&mounts).rows.len(), 4);
    }

    #[test]
    fn the_chosen_scheduler_is_read_out_of_the_list_of_them() {
        assert_eq!(selected("[none] mq-deadline").as_deref(), Some("none"));
        assert_eq!(
            selected("none [mq-deadline]").as_deref(),
            Some("mq-deadline")
        );
        assert_eq!(selected("none").as_deref(), Some("none"));
    }

    #[test]
    fn mount_table_unescapes_spaces_tabs_newlines_and_backslashes_in_one_pass() {
        assert_eq!(
            super::unescape_mount_path("/mnt/my\\040drive\\011tab\\134040\\012end"),
            "/mnt/my drive\ttab\\040\nend"
        );
    }

    #[test]
    fn a_machine_with_no_block_devices_has_no_storage_page() {
        let scratch = Scratch::new("storage-none");
        let category = category(&scratch.machine());
        assert!(category.groups.is_empty());
    }
}
