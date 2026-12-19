//! The machine, as a directory tree that can be read.
//!
//! Every reading this window shows comes out of `/proc` or `/sys`, and nothing
//! here reaches either of them by name. A [`Machine`] is told which directory
//! is the root of the machine it is describing, so the real one is `/` and a
//! test's is a directory of ordinary files it wrote itself. That is what makes
//! a hardware inspector testable at all: a laptop with a battery, a machine
//! with two graphics cards, and a disk whose model the kernel never filled in
//! are three trees on disk rather than three computers.
//!
//! Every read here answers `None` rather than an error. A kernel file that is
//! missing, unreadable, owned by root, or empty all mean the same thing to the
//! window — this machine does not say — and a hardware inspector that stopped
//! at the first unreadable file would describe nothing at all.

use std::fs::File;
use std::io::Read;
use std::path::PathBuf;

use seeddesk_app_ui::sort::natural_cmp;

/// Central read cap (512 KiB): generous enough for large files like /proc/modules (tens of KiB)
/// without letting huge procfs files like /proc/config.gz read unboundedly.
const MAX_FILE_BYTES: u64 = 512 * 1024;

/// Caps single-line reads at 8 KiB because some kernel files (e.g., sound codec descriptions) are
/// generated on read and tens of KiB long even when only the first line is needed.
const MAX_LINE_BYTES: u64 = 8 * 1024;

/// Caps directory listings at 4096 entries (above any real PCI/USB tree) to keep malformed or
/// synthetic kernel trees from growing the UI without limit.
const MAX_ENTRIES: usize = 4096;

#[derive(Clone, Debug)]
pub struct Machine {
    root: PathBuf,
}

impl Machine {
    pub fn new() -> Self {
        Self::at("/")
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// One absolute path inside this machine. `relative` is written without a
    /// leading slash, exactly as the kernel path reads after it.
    pub fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    /// Whether the machine has this path at all, without following a link.
    pub fn exists(&self, relative: &str) -> bool {
        self.path(relative).symlink_metadata().is_ok()
    }

    fn head(&self, relative: &str, limit: u64) -> Option<Vec<u8>> {
        let file = File::open(self.path(relative)).ok()?;
        let mut bytes = Vec::new();
        file.take(limit).read_to_end(&mut bytes).ok()?;
        (!bytes.is_empty()).then_some(bytes)
    }

    /// Reads raw bytes without lossy UTF-8 conversion, required for binary sysfs files such as DRM
    /// connector EDID blocks.
    pub fn raw(&self, relative: &str) -> Option<Vec<u8>> {
        self.head(relative, MAX_FILE_BYTES)
    }

    pub fn text(&self, relative: &str) -> Option<String> {
        let bytes = self.raw(relative)?;
        let text = String::from_utf8_lossy(&bytes).trim_end().to_owned();
        (!text.is_empty()).then_some(text)
    }

    /// Reads and trims only the first line; multi-line sysfs attributes (such as connector modes or
    /// CPU governors) intentionally use Self::text.
    pub fn line(&self, relative: &str) -> Option<String> {
        let bytes = self.head(relative, MAX_LINE_BYTES)?;
        let text = String::from_utf8_lossy(&bytes);
        let line = text.lines().next()?.trim().to_owned();
        (!line.is_empty()).then_some(line)
    }

    pub fn number(&self, relative: &str) -> Option<u64> {
        self.line(relative)?.parse().ok()
    }

    /// One file that holds a decimal number which may be negative. A link speed
    /// of `-1` is how the kernel says an interface has no link, so the sign
    /// carries meaning and must survive the read.
    pub fn signed(&self, relative: &str) -> Option<i64> {
        self.line(relative)?.parse().ok()
    }

    pub fn hex(&self, relative: &str) -> Option<u32> {
        let line = self.line(relative)?;
        let digits = line.strip_prefix("0x").unwrap_or(&line);
        u32::from_str_radix(digits, 16).ok()
    }

    pub fn flag(&self, relative: &str) -> Option<bool> {
        match self.line(relative)?.as_str() {
            "0" => Some(false),
            "1" => Some(true),
            _ => None,
        }
    }

    /// Lists directory entries in natural order, returning empty when missing or unreadable because
    /// absent hardware omits sysfs directories (e.g., /sys/class/power_supply on desktops).
    pub fn entries(&self, relative: &str) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.path(relative)) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .flatten()
            .take(MAX_ENTRIES)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        // Uses natural sort so sysfs numbered entries (e.g., cpu9 before cpu10) stay in numeric
        // order.
        names.sort_by(|left, right| natural_cmp(left, right));
        names
    }

    pub fn entries_starting(&self, relative: &str, prefix: &str) -> Vec<String> {
        self.entries(relative)
            .into_iter()
            .filter(|name| name.starts_with(prefix))
            .collect()
    }

    /// Returns the final component of a symlink target, used by sysfs for names like driver links
    /// (e.g., .../drivers/amdgpu).
    pub fn link_name(&self, relative: &str) -> Option<String> {
        let target = std::fs::read_link(self.path(relative)).ok()?;
        let name = target.file_name()?.to_str()?.to_owned();
        (!name.is_empty()).then_some(name)
    }

    /// Returns the full symlink target path, needed when sysfs encodes bus topology in the path
    /// (e.g., distinguishing ATA vs USB behind /sys/block/sda).
    pub fn link_target(&self, relative: &str) -> Option<String> {
        let target = std::fs::read_link(self.path(relative)).ok()?;
        let target = target.to_str()?.to_owned();
        (!target.is_empty()).then_some(target)
    }

    pub fn uevent(&self, relative: &str) -> Vec<(String, String)> {
        self.text(relative)
            .into_iter()
            .flat_map(|text| {
                text.lines()
                    .filter_map(|line| {
                        let (key, value) = line.split_once('=')?;
                        Some((key.trim().to_owned(), value.trim().to_owned()))
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    pub fn uevent_value(&self, relative: &str, key: &str) -> Option<String> {
        self.uevent(relative)
            .into_iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }
}

impl Default for Machine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::Machine;
    use crate::scratch::Scratch;

    fn machine(scratch: &Scratch) -> Machine {
        Machine::at(scratch.path())
    }

    #[test]
    fn a_reading_is_the_text_of_a_file_without_its_newline() {
        let scratch = Scratch::new("machine-text");
        scratch.write("sys/class/dmi/id/product_name", "EX-1234\n");
        let machine = machine(&scratch);
        assert_eq!(
            machine.text("sys/class/dmi/id/product_name").as_deref(),
            Some("EX-1234")
        );
        assert_eq!(
            machine.line("sys/class/dmi/id/product_name").as_deref(),
            Some("EX-1234")
        );
    }

    #[test]
    fn a_file_that_is_not_there_says_nothing_rather_than_failing() {
        let scratch = Scratch::new("machine-absent");
        let machine = machine(&scratch);
        assert_eq!(machine.text("sys/class/dmi/id/board_name"), None);
        assert_eq!(machine.number("sys/block/sda/size"), None);
        assert_eq!(machine.hex("sys/bus/pci/devices/x/vendor"), None);
        assert_eq!(machine.flag("sys/block/sda/removable"), None);
        assert_eq!(machine.link_name("sys/block/sda/device/driver"), None);
        assert!(machine.entries("sys/class/power_supply").is_empty());
        assert!(!machine.exists("proc/cpuinfo"));
    }

    #[test]
    fn an_empty_file_is_a_machine_that_did_not_answer() {
        let scratch = Scratch::new("machine-empty");
        scratch.write("sys/class/net/eth0/speed", "");
        scratch.write("sys/class/net/eth0/duplex", "\n");
        let machine = machine(&scratch);
        assert_eq!(machine.text("sys/class/net/eth0/speed"), None);
        assert_eq!(machine.line("sys/class/net/eth0/duplex"), None);
        assert!(machine.exists("sys/class/net/eth0/speed"));
    }

    #[test]
    fn numbers_are_read_in_the_shapes_the_kernel_writes_them() {
        let scratch = Scratch::new("machine-numbers");
        scratch.write("sys/block/nvme0n1/size", "3907029168\n");
        scratch.write("sys/class/net/eth0/speed", "-1\n");
        scratch.write("sys/bus/pci/devices/dev/vendor", "0x1002\n");
        scratch.write("sys/bus/pci/devices/dev/class", "030000\n");
        scratch.write("sys/block/nvme0n1/removable", "0\n");
        scratch.write("sys/block/nvme0n1/queue/rotational", "1\n");
        scratch.write("sys/block/nvme0n1/queue/nomerges", "2\n");
        let machine = machine(&scratch);
        assert_eq!(
            machine.number("sys/block/nvme0n1/size"),
            Some(3_907_029_168)
        );
        assert_eq!(
            machine.number("sys/class/net/eth0/speed"),
            None,
            "an unsigned read must not turn a missing link into a speed"
        );
        assert_eq!(machine.signed("sys/class/net/eth0/speed"), Some(-1));
        assert_eq!(machine.hex("sys/bus/pci/devices/dev/vendor"), Some(0x1002));
        assert_eq!(
            machine.hex("sys/bus/pci/devices/dev/class"),
            Some(0x0003_0000),
            "the kernel writes a class without the 0x"
        );
        assert_eq!(machine.flag("sys/block/nvme0n1/removable"), Some(false));
        assert_eq!(
            machine.flag("sys/block/nvme0n1/queue/rotational"),
            Some(true)
        );
        assert_eq!(
            machine.flag("sys/block/nvme0n1/queue/nomerges"),
            None,
            "a file that is not a flag is not read as one"
        );
    }

    #[test]
    fn a_directory_reads_in_the_order_a_person_counts_in() {
        let scratch = Scratch::new("machine-order");
        for name in ["cpu0", "cpu1", "cpu10", "cpu2", "cpu11", "microcode"] {
            scratch.write(&format!("sys/devices/system/cpu/{name}/keep"), "1\n");
        }
        let machine = machine(&scratch);
        assert_eq!(
            machine.entries("sys/devices/system/cpu"),
            vec!["cpu0", "cpu1", "cpu2", "cpu10", "cpu11", "microcode"],
        );
        assert_eq!(
            machine.entries_starting("sys/devices/system/cpu", "cpu"),
            vec!["cpu0", "cpu1", "cpu2", "cpu10", "cpu11"],
        );
    }

    #[test]
    fn a_uevent_is_read_as_the_pairs_it_is_written_in() {
        let scratch = Scratch::new("machine-uevent");
        scratch.write(
            "sys/class/drm/card0/device/uevent",
            "DRIVER=amdgpu\nPCI_ID=1002:1234\nPCI_SLOT_NAME=0000:c5:00.0\n\nrubbish\n",
        );
        let machine = machine(&scratch);
        let pairs = machine.uevent("sys/class/drm/card0/device/uevent");
        assert_eq!(pairs.len(), 3, "a line with no = is not a pair");
        assert_eq!(
            machine
                .uevent_value("sys/class/drm/card0/device/uevent", "DRIVER")
                .as_deref(),
            Some("amdgpu")
        );
        assert_eq!(
            machine.uevent_value("sys/class/drm/card0/device/uevent", "MODALIAS"),
            None
        );
    }

    #[test]
    fn one_line_is_read_without_reading_the_whole_file_behind_it() {
        let scratch = Scratch::new("machine-line");
        let long = format!("Codec: Nvidia GPU\n{}\n", "x".repeat(64 * 1024));
        scratch.write("proc/asound/card0/codec#0", &long);
        let machine = machine(&scratch);
        assert_eq!(
            machine.line("proc/asound/card0/codec#0").as_deref(),
            Some("Codec: Nvidia GPU")
        );
        assert!(
            machine
                .text("proc/asound/card0/codec#0")
                .expect("the file")
                .len()
                > 32 * 1024,
            "the whole file is still there when the whole file is asked for"
        );
    }

    #[test]
    fn a_link_says_where_it_lands_as_well_as_what_it_lands_on() {
        let scratch = Scratch::new("machine-target");
        scratch.write("sys/devices/pci0000:00/ata3/block/sda/size", "1\n");
        scratch.link("sys/block/sda", "../devices/pci0000:00/ata3/block/sda");
        let machine = machine(&scratch);
        assert_eq!(
            machine.link_target("sys/block/sda").as_deref(),
            Some("../devices/pci0000:00/ata3/block/sda")
        );
        assert_eq!(machine.link_name("sys/block/sda").as_deref(), Some("sda"));
        assert_eq!(
            machine.number("sys/block/sda/size"),
            Some(1),
            "and reading through it reaches what it points at"
        );
        assert_eq!(machine.link_target("sys/block/sdb"), None);
    }

    #[test]
    fn a_binary_file_is_read_as_the_bytes_it_holds() {
        let scratch = Scratch::new("machine-raw");
        scratch.write_bytes("sys/class/drm/card0-DP-1/edid", &[0, 255, 255, 0, 0x80]);
        let machine = machine(&scratch);
        assert_eq!(
            machine.raw("sys/class/drm/card0-DP-1/edid"),
            Some(vec![0, 255, 255, 0, 0x80])
        );
        assert_eq!(machine.raw("sys/class/drm/card0-DP-1/missing"), None);
    }

    #[test]
    fn a_driver_is_the_last_part_of_where_its_link_lands() {
        let scratch = Scratch::new("machine-link");
        scratch.write("sys/bus/pci/drivers/amdgpu/keep", "1\n");
        scratch.link(
            "sys/class/drm/card0/device/driver",
            "../../../bus/pci/drivers/amdgpu",
        );
        let machine = machine(&scratch);
        assert_eq!(
            machine
                .link_name("sys/class/drm/card0/device/driver")
                .as_deref(),
            Some("amdgpu")
        );
    }
}
