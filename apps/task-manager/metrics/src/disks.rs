//! The machine's physical disks, and how long everything waited on them.
//!
//! Two questions, from two kernel files, answered side by side on the
//! Performance page because together they explain a machine that stops for
//! seconds while its processors and memory look healthy:
//!
//! - **Which disk is busy.** `/proc/diskstats` counts, for every block device,
//!   the milliseconds it has had at least one request in flight — `io_ticks`,
//!   its tenth statistic — and the 512-byte sectors it has read and written.
//!   Like a processor load, a busy share is the change in that count across
//!   one interval divided by the interval's length. It is what `iostat` calls
//!   utilization: a disk that is busy all of a second had something waiting on
//!   it all of that second, however fast it was answering.
//! - **Whether the machine is waiting.** `/proc/pressure/io` states, for the
//!   whole machine, the share of recent time in which *every* task that wanted
//!   to run was stuck waiting for I/O. Its `full avg10` figure is that share
//!   over the last ten seconds. Linux publishes it for the machine and for
//!   control groups, never for one device, so it is the machine's figure and
//!   never a property of whichever disk is being drawn. A kernel booted without
//!   pressure accounting refuses to read the file at all, and that is reported
//!   as not available rather than as no waiting.
//!
//! **Which devices count as disks.** A physical disk is a whole block device
//! with hardware behind it: `nvme0n1`, `sda`, `mmcblk0`, `vda`. Partitions are
//! left out because they are already counted in their disk — only whole disks
//! stand in `/sys/block`. Device-mapper and LUKS mappings, software RAID,
//! loop, ram, zram, and network block devices are left out because their I/O
//! lands on a physical disk that is already counted, and none of them has a
//! `device` link to hardware. A device with no medium in it — an empty card
//! reader or optical drive — reports a size of zero and is not a disk either.
//!
//! **What a disk is called.** Disks are numbered in the kernel's own order of
//! their names, compared as a person would compare them (`nvme2n1` before
//! `nvme10n1`, and every NVMe drive before `sda`), so "Disk 2" is the same
//! disk everywhere on the page, including the SSD lifetime table, and stays
//! the same disk from one reading to the next. Only the kernel name and the
//! model the drive reports are kept; no path, serial, or identity beyond those.

use std::cmp::Ordering;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::files::Files;
use crate::history::Sample;

/// More disks than any desktop has. A bound on the measurement document and
/// on a sysfs tree something else built, not a size anything real reaches.
pub const MAX_DISKS: usize = 32;
/// The longest kernel device name kept. Real ones are a handful of bytes.
pub const MAX_DISK_NAME_BYTES: usize = 32;
const MAX_MODEL_BYTES: usize = 80;
/// The most lines of `/proc/diskstats` read: every partition and mapping has
/// a line too, and a stop keeps a damaged file from being read forever.
const MAX_DISKSTATS_LINES: usize = 4096;
/// Every size and sector count the block layer states is in these.
const SECTOR_BYTES: u64 = 512;

/// How far back "Most busy" looks: sixty one-second readings.
pub const BUSIEST_WINDOW: usize = 60;
/// Hysteresis margin (3 seconds = 5 percentage points avg busy over the minute, in 10,000ths of a
/// second) before switching "Most busy", preventing flicker when disks alternate or idle.
pub const BUSIEST_MARGIN: i64 = 3 * BUSY_SCALE;
/// Fixed-point scale (10,000ths) matching history precision so sliding-window sums over a minute
/// leave no rounding drift and equally busy disks tie exactly.
const BUSY_SCALE: i64 = 10_000;

/// One physical disk: what it is, and what it did since the previous reading.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Disk {
    /// The kernel's own name for the whole device, such as `nvme0n1`. A name,
    /// never a path.
    pub name: String,
    pub model: Option<String>,
    /// The device's size in bytes.
    pub size: u64,
    pub rotational: Option<bool>,
    /// The share of the interval the disk had any request in flight. Nothing
    /// for its first reading, or when its counters went backwards.
    pub busy: Option<f64>,
    pub read_per_second: Option<u64>,
    pub written_per_second: Option<u64>,
}

impl Disk {
    #[must_use]
    pub fn plausible(&self) -> bool {
        valid_name(&self.name)
            && self.model.as_ref().is_none_or(|model| {
                !model.is_empty()
                    && model.trim() == model
                    && model.len() <= MAX_MODEL_BYTES
                    && !model.chars().any(char::is_control)
            })
            && self
                .busy
                .is_none_or(|busy| busy.is_finite() && (0.0..=1.0).contains(&busy))
    }

    #[must_use]
    pub fn description(&self) -> &str {
        self.model.as_deref().unwrap_or(&self.name)
    }

    #[must_use]
    pub fn kind(&self) -> Option<&'static str> {
        match self.rotational? {
            true => Some("hard disk"),
            false if self.name.starts_with("nvme") => Some("NVMe SSD"),
            false => Some("SSD"),
        }
    }
}

/// The counters one line of `/proc/diskstats` carries that this page uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskCounters {
    pub sectors_read: u64,
    pub sectors_written: u64,
    /// Milliseconds the device has had at least one request in flight.
    pub io_ticks: u64,
}

/// Parses /proc/diskstats by kernel name using stats fields 3, 7, and 10 (sectors read, sectors
/// written, I/O ms) after "major minor name". Drops short lines or unshown devices instead of
/// guessing.
#[must_use]
pub fn parse_diskstats(text: &str) -> HashMap<String, DiskCounters> {
    let mut counters = HashMap::new();
    for line in text.lines().take(MAX_DISKSTATS_LINES) {
        let fields = line.split_ascii_whitespace().collect::<Vec<_>>();
        let Some(name) = fields.get(2) else {
            continue;
        };
        if !valid_name(name) {
            continue;
        }
        let number = |index: usize| fields.get(index)?.parse::<u64>().ok();
        let (Some(sectors_read), Some(sectors_written), Some(io_ticks)) =
            (number(5), number(9), number(12))
        else {
            continue;
        };
        counters.insert(
            (*name).to_owned(),
            DiskCounters {
                sectors_read,
                sectors_written,
                io_ticks,
            },
        );
    }
    counters
}

/// The machine's `full avg10` I/O pressure as a share, or nothing when the
/// text states none. Pressure is published as a percentage with two decimals;
/// a value outside what a percentage can be is not believed.
#[must_use]
pub fn parse_io_pressure(text: &str) -> Option<f64> {
    let line = text
        .lines()
        .find(|line| line.split_ascii_whitespace().next() == Some("full"))?;
    let percent = line
        .split_ascii_whitespace()
        .find_map(|field| field.strip_prefix("avg10="))?
        .parse::<f64>()
        .ok()?;
    (percent.is_finite() && (0.0..=100.0).contains(&percent)).then_some(percent / 100.0)
}

/// Whether a kernel device name is one this page keeps: short, and made only
/// of the characters kernel disk names use. Anything else is left out rather
/// than carried into a document or a history line.
#[must_use]
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_DISK_NAME_BYTES
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

/// Kernel names compared as a person reads them: runs of digits by their
/// value, so `nvme2n1` comes before `nvme10n1`.
#[must_use]
pub fn natural_order(left: &str, right: &str) -> Ordering {
    let mut left = left.as_bytes();
    let mut right = right.as_bytes();
    loop {
        match (left.first(), right.first()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(a), Some(b)) if a.is_ascii_digit() && b.is_ascii_digit() => {
                let left_digits = left.iter().take_while(|byte| byte.is_ascii_digit()).count();
                let right_digits = right
                    .iter()
                    .take_while(|byte| byte.is_ascii_digit())
                    .count();
                let trim = |digits: &[u8]| {
                    let zeros = digits.iter().take_while(|byte| **byte == b'0').count();
                    digits[zeros..].to_vec()
                };
                let (a_value, b_value) = (trim(&left[..left_digits]), trim(&right[..right_digits]));
                let order = a_value
                    .len()
                    .cmp(&b_value.len())
                    .then_with(|| a_value.cmp(&b_value))
                    .then_with(|| left_digits.cmp(&right_digits));
                if order != Ordering::Equal {
                    return order;
                }
                left = &left[left_digits..];
                right = &right[right_digits..];
            }
            (Some(a), Some(b)) => {
                if a != b {
                    return a.cmp(b);
                }
                left = &left[1..];
                right = &right[1..];
            }
        }
    }
}

/// What sysfs says about one whole disk, before any counter is read.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Identity {
    name: String,
    model: Option<String>,
    size: u64,
    rotational: Option<bool>,
}

/// Names that are never a physical disk, whatever a sysfs tree says about
/// them. Each of these is virtual, and a real kernel gives none of them a
/// `device` link; this is a second line for a tree that does.
const VIRTUAL_PREFIXES: [&str; 6] = ["loop", "ram", "zram", "dm-", "md", "nbd"];

/// The whole disks under `sys_root/block` that have hardware behind them, in
/// the order they are numbered.
fn physical_disks(files: &Files, sys_root: &Path) -> Vec<Identity> {
    let Some(entries) = files.entries(&sys_root.join("block")) else {
        return Vec::new();
    };
    let mut disks = entries
        .into_iter()
        .filter(|name| valid_name(name))
        .filter(|name| {
            !VIRTUAL_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
        })
        .filter_map(|name| identity(files, &sys_root.join("block").join(&name), name))
        .collect::<Vec<_>>();
    disks.sort_by(|left, right| natural_order(&left.name, &right.name));
    disks.truncate(MAX_DISKS);
    disks
}

fn identity(files: &Files, device: &Path, name: String) -> Option<Identity> {
    // Hardware behind it. Every virtual block device lacks this link.
    if !files.exists(&device.join("device")) {
        return None;
    }
    // A path to an NVMe namespace that multipathing hides behind another.
    if read_trimmed(files, &device.join("hidden")).is_some_and(|hidden| hidden == "1") {
        return None;
    }
    let sectors = read_trimmed(files, &device.join("size"))?
        .parse::<u64>()
        .ok()?;
    if sectors == 0 {
        return None;
    }
    let model = read_trimmed(files, &device.join("device/model"))
        .or_else(|| read_trimmed(files, &device.join("device/name")))
        .and_then(|model| clean_model(&model));
    let rotational = match read_trimmed(files, &device.join("queue/rotational")).as_deref() {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    };
    Some(Identity {
        name,
        model,
        size: sectors.saturating_mul(SECTOR_BYTES),
        rotational,
    })
}

fn read_trimmed(files: &Files, path: &Path) -> Option<String> {
    let text = files.read_to_string(path)?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// A model a drive reported, made into one bounded line, or nothing when it
/// reported nothing a person could read.
fn clean_model(model: &str) -> Option<String> {
    let clean = model
        .chars()
        .filter(|character| !character.is_control())
        .collect::<String>();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return None;
    }
    if clean.len() <= MAX_MODEL_BYTES {
        return Some(clean);
    }
    let mut end = MAX_MODEL_BYTES.saturating_sub('…'.len_utf8());
    while end > 0 && !clean.is_char_boundary(end) {
        end -= 1;
    }
    Some(format!("{}…", &clean[..end]))
}

/// The disks, read again once a second by the background measurement.
#[derive(Default)]
pub struct DiskMonitor {
    previous: Option<(Instant, HashMap<String, DiskCounters>)>,
}

impl DiskMonitor {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns every physical disk and its activity since the previous reading. Newly appeared
    /// disks have unknown activity, vanished ones are omitted, and backwards counters (device
    /// replaced under same name) yield None.
    #[cfg(test)]
    pub fn refresh(&mut self, proc_root: &Path, sys_root: &Path, now: Instant) -> Vec<Disk> {
        self.refresh_from(&Files::Disk, proc_root, sys_root, now)
    }

    /// The same reading, of whichever machine's files `files` holds.
    pub fn refresh_from(
        &mut self,
        files: &Files,
        proc_root: &Path,
        sys_root: &Path,
        now: Instant,
    ) -> Vec<Disk> {
        let counters = files
            .read_to_string(&proc_root.join("diskstats"))
            .map(|text| parse_diskstats(&text))
            .unwrap_or_default();
        let elapsed = self
            .previous
            .as_ref()
            .map(|(earlier, _)| now.saturating_duration_since(*earlier));
        let disks = physical_disks(files, sys_root)
            .into_iter()
            .map(|identity| {
                let current = counters.get(&identity.name).copied();
                let earlier = self
                    .previous
                    .as_ref()
                    .and_then(|(_, previous)| previous.get(&identity.name).copied());
                let (busy, read_per_second, written_per_second) = match (current, earlier, elapsed)
                {
                    (Some(current), Some(earlier), Some(elapsed)) => {
                        activity(current, earlier, elapsed)
                    }
                    _ => (None, None, None),
                };
                Disk {
                    name: identity.name,
                    model: identity.model,
                    size: identity.size,
                    rotational: identity.rotational,
                    busy,
                    read_per_second,
                    written_per_second,
                }
            })
            .collect();
        self.previous = Some((now, counters));
        disks
    }
}

fn activity(
    current: DiskCounters,
    earlier: DiskCounters,
    elapsed: Duration,
) -> (Option<f64>, Option<u64>, Option<u64>) {
    let milliseconds = elapsed.as_secs_f64() * 1000.0;
    let busy = current
        .io_ticks
        .checked_sub(earlier.io_ticks)
        .filter(|_| milliseconds > 0.0)
        // A tick counted a moment before the interval's edge can make a disk
        // look fractionally more than fully busy; it was fully busy.
        .map(|ticks| (ticks as f64 / milliseconds).clamp(0.0, 1.0));
    let rate = |current: u64, earlier: u64| {
        current
            .checked_sub(earlier)
            .and_then(|sectors| crate::system::per_second(sectors * SECTOR_BYTES, elapsed))
    };
    (
        busy,
        rate(current.sectors_read, earlier.sectors_read),
        rate(current.sectors_written, earlier.sectors_written),
    )
}

/// One disk's activity in one retained history sample.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiskSample {
    pub name: String,
    pub busy: Option<f64>,
    pub read: Option<u64>,
    pub written: Option<u64>,
}

impl From<&Disk> for DiskSample {
    fn from(disk: &Disk) -> Self {
        Self {
            name: disk.name.clone(),
            busy: disk.busy,
            read: disk.read_per_second,
            written: disk.written_per_second,
        }
    }
}

/// Returns the index in disks for "Most busy" by walking retained history forward and switching
/// only when another disk leads by >BUSIEST_MARGIN over BUSIEST_WINDOW (ties at start favor lower
/// index; absent disks excluded). Being purely a function of history ensures a newly opened window
/// matches one open all day.
#[must_use]
pub fn busiest<'a>(disks: &[Disk], history: impl IntoIterator<Item = &'a Sample>) -> Option<usize> {
    if disks.is_empty() {
        return None;
    }
    let index = disks
        .iter()
        .enumerate()
        .map(|(index, disk)| (disk.name.as_str(), index))
        .collect::<HashMap<_, _>>();
    let mut sums = vec![0_i64; disks.len()];
    let mut window: VecDeque<Vec<(usize, i64)>> = VecDeque::with_capacity(BUSIEST_WINDOW + 1);
    let mut current: Option<usize> = None;
    for sample in history {
        let row = sample
            .disks
            .iter()
            .filter_map(|disk| {
                let busy = disk.busy?;
                let position = *index.get(disk.name.as_str())?;
                Some((
                    position,
                    (busy.clamp(0.0, 1.0) * BUSY_SCALE as f64).round() as i64,
                ))
            })
            .collect::<Vec<_>>();
        for (position, busy) in &row {
            sums[*position] += busy;
        }
        window.push_back(row);
        if window.len() > BUSIEST_WINDOW {
            for (position, busy) in window.pop_front().unwrap_or_default() {
                sums[position] -= busy;
            }
        }
        // The busiest, with the lower-numbered disk winning a tie.
        let best = (0..sums.len())
            .max_by(|left, right| sums[*left].cmp(&sums[*right]).then(right.cmp(left)))
            .unwrap_or(0);
        current = match current {
            Some(drawn) if sums[best] <= sums[drawn] + BUSIEST_MARGIN => Some(drawn),
            _ => Some(best),
        };
    }
    current.or(Some(0))
}

#[cfg(test)]
mod tests {
    use super::{
        busiest, natural_order, parse_diskstats, parse_io_pressure, valid_name, Disk, DiskCounters,
        DiskMonitor, DiskSample, BUSIEST_WINDOW,
    };
    use crate::history::Sample;
    use seeddesk_app_storage::test_support::Directory;
    use std::cmp::Ordering;
    use std::fs;
    use std::time::{Duration, Instant};

    /// The diskstats line of one device, with only the counters this page
    /// reads filled in.
    fn line(major: u32, minor: u32, name: &str, read: u64, written: u64, ticks: u64) -> String {
        format!(
            "{major:4} {minor:7} {name} 10 0 {read} 5 20 0 {written} 9 0 {ticks} 30 0 0 0 0 0 0\n"
        )
    }

    fn disk(scratch: &Directory, name: &str, model: Option<&str>, sectors: u64, rotational: u8) {
        let base = format!("sys/block/{name}");
        fs::create_dir_all(scratch.join(format!("{base}/device"))).expect("a device link");
        scratch.write(format!("{base}/size"), format!("{sectors}\n"));
        scratch.write(
            format!("{base}/queue/rotational"),
            format!("{rotational}\n"),
        );
        if let Some(model) = model {
            scratch.write(format!("{base}/device/model"), format!("{model}\n"));
        }
    }

    fn virtual_device(scratch: &Directory, name: &str) {
        let base = format!("sys/block/{name}");
        scratch.write(format!("{base}/size"), "2048\n");
        scratch.write(format!("{base}/queue/rotational"), "0\n");
    }

    fn sample(disks: &[(&str, f64)]) -> Sample {
        Sample {
            disks: disks
                .iter()
                .map(|(name, busy)| DiskSample {
                    name: (*name).to_owned(),
                    busy: Some(*busy),
                    ..DiskSample::default()
                })
                .collect(),
            ..Sample::default()
        }
    }

    fn named(names: &[&str]) -> Vec<Disk> {
        names
            .iter()
            .map(|name| Disk {
                name: (*name).to_owned(),
                ..Disk::default()
            })
            .collect()
    }

    #[test]
    fn diskstats_lines_give_sectors_and_busy_milliseconds_by_device() {
        let text = format!(
            "{}{}{}   8       1 sda1 1 2 3\n not a line\n",
            line(259, 0, "nvme0n1", 100, 200, 300),
            line(8, 0, "sda", 7, 8, 9),
            line(252, 0, "dm-0", 1, 1, 1),
        );
        let counters = parse_diskstats(&text);
        assert_eq!(
            counters.get("nvme0n1"),
            Some(&DiskCounters {
                sectors_read: 100,
                sectors_written: 200,
                io_ticks: 300,
            })
        );
        assert_eq!(counters.get("sda").map(|disk| disk.io_ticks), Some(9));
        assert!(
            counters.contains_key("dm-0"),
            "the parser keeps every device"
        );
        assert!(
            !counters.contains_key("sda1"),
            "a line too short to carry the counters is left out"
        );
        // The real line of an idle partition on this kind of machine.
        let real = parse_diskstats(
            " 259       4 nvme1n1 107163686 29833304 15221884672 2386392489 339450830 \
             105683441 50994732698 2442305096 0 95622167 591525233 79 0 3853768 149 \
             18029898 57794793\n",
        );
        assert_eq!(
            real.get("nvme1n1"),
            Some(&DiskCounters {
                sectors_read: 15_221_884_672,
                sectors_written: 50_994_732_698,
                io_ticks: 95_622_167,
            })
        );
    }

    #[test]
    fn io_pressure_is_the_full_line_ten_second_average_or_nothing() {
        let text = "some avg10=1.21 avg60=1.95 avg300=5.10 total=12620347100\n\
                    full avg10=33.47 avg60=0.98 avg300=3.28 total=8763286420\n";
        let pressure = parse_io_pressure(text).expect("a full line");
        assert!((pressure - 0.3347).abs() < 1e-9);
        assert_eq!(
            parse_io_pressure("full avg10=0.00 avg60=0.00 avg300=0.00 total=0\n"),
            Some(0.0),
            "a machine that waited on nothing states zero"
        );
        assert_eq!(
            parse_io_pressure("some avg10=1.21 avg60=1.95 avg300=5.10 total=1\n"),
            None,
            "the some line is not the full line"
        );
        assert_eq!(parse_io_pressure(""), None);
        assert_eq!(parse_io_pressure("full avg10=250.00\n"), None);
        assert_eq!(parse_io_pressure("full avg10=NaN\n"), None);
        assert_eq!(parse_io_pressure("full avg60=1.00\n"), None);
    }

    #[test]
    fn only_whole_disks_with_hardware_behind_them_are_physical_disks() {
        let scratch = Directory::new("physical-disks");
        disk(
            &scratch,
            "nvme10n1",
            Some("Acme SSD Rapid 9000 2TB   "),
            3_907_029_168,
            0,
        );
        disk(&scratch, "sda", Some("Acme Disk 4000HD"), 7_814_037_168, 1);
        disk(
            &scratch,
            "nvme2n1",
            Some("Example NVMe SSD 2TB"),
            3_907_029_168,
            0,
        );
        disk(&scratch, "mmcblk0", None, 0, 0);
        for name in ["dm-0", "dm-1", "loop0", "zram0", "ram0", "md0", "nbd0"] {
            virtual_device(&scratch, name);
        }
        // A virtual name the tree nonetheless gave a device link to.
        disk(&scratch, "loop7", None, 2048, 0);
        disk(&scratch, "nvme0c0n1", None, 2048, 0);
        scratch.write("sys/block/nvme0c0n1/hidden", "1\n");
        // Partitions live below their disk, never beside it.
        scratch.write("sys/block/sda/sda1/size", "2048\n");
        scratch.write(
            "diskstats",
            format!(
                "{}{}{}{}",
                line(259, 0, "nvme10n1", 0, 0, 0),
                line(259, 1, "nvme2n1", 0, 0, 0),
                line(8, 0, "sda", 0, 0, 0),
                line(8, 1, "sda1", 0, 0, 0),
            ),
        );
        let mut monitor = DiskMonitor::new();
        let disks = monitor.refresh(scratch.path.as_path(), &scratch.join("sys"), Instant::now());
        let names = disks
            .iter()
            .map(|disk| disk.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            ["nvme2n1", "nvme10n1", "sda"],
            "every NVMe drive in the order of its number, then the rest"
        );
        assert_eq!(disks[1].model.as_deref(), Some("Acme SSD Rapid 9000 2TB"));
        assert_eq!(disks[1].size, 3_907_029_168 * 512);
        assert_eq!(disks[2].rotational, Some(true));
        assert_eq!(disks[2].kind(), Some("hard disk"));
        assert_eq!(disks[0].kind(), Some("NVMe SSD"));
        assert!(disks.iter().all(Disk::plausible));
        assert!(
            disks.iter().all(|disk| disk.busy.is_none()),
            "a first reading has nothing to be a change from"
        );
    }

    #[test]
    fn two_readings_make_a_busy_share_and_transfer_rates_as_disks_come_and_go() {
        let scratch = Directory::new("disk-activity");
        disk(&scratch, "nvme0n1", Some("Fast"), 4096, 0);
        disk(&scratch, "sda", Some("Slow"), 4096, 1);
        scratch.write(
            "diskstats",
            format!(
                "{}{}",
                line(259, 0, "nvme0n1", 1000, 2000, 10_000),
                line(8, 0, "sda", 0, 0, 500),
            ),
        );
        let sys = scratch.join("sys");
        let mut monitor = DiskMonitor::new();
        let start = Instant::now();
        monitor.refresh(scratch.path.as_path(), &sys, start);

        // Two seconds later: the NVMe drive was busy for half of them, and
        // read one MiB and wrote four. The hard disk was busy for all of them
        // and a moment more, which is still all of them.
        disk(&scratch, "sdb", Some("Plugged in"), 4096, 1);
        scratch.write(
            "diskstats",
            format!(
                "{}{}{}",
                line(259, 0, "nvme0n1", 1000 + 2048, 2000 + 8192, 11_000),
                line(8, 0, "sda", 0, 0, 2510),
                line(8, 16, "sdb", 0, 0, 7),
            ),
        );
        let second = monitor.refresh(scratch.path.as_path(), &sys, start + Duration::from_secs(2));
        assert_eq!(second.len(), 3);
        assert_eq!(second[0].busy, Some(0.5));
        assert_eq!(second[0].read_per_second, Some(512 * 1024));
        assert_eq!(second[0].written_per_second, Some(2 * 1024 * 1024));
        assert_eq!(second[1].busy, Some(1.0));
        assert_eq!(second[2].name, "sdb");
        assert_eq!(
            second[2].busy, None,
            "a disk that just appeared has no earlier reading to compare"
        );

        // The plugged-in disk is taken away again, and the NVMe drive's
        // counters go backwards, which is a device replaced under one name.
        fs::remove_dir_all(scratch.join("sys/block/sdb")).expect("unplug");
        scratch.write(
            "diskstats",
            format!(
                "{}{}",
                line(259, 0, "nvme0n1", 5, 5, 5),
                line(8, 0, "sda", 0, 0, 2510),
            ),
        );
        let third = monitor.refresh(scratch.path.as_path(), &sys, start + Duration::from_secs(3));
        assert_eq!(
            third
                .iter()
                .map(|disk| disk.name.as_str())
                .collect::<Vec<_>>(),
            ["nvme0n1", "sda"]
        );
        assert_eq!(
            third[0].busy, None,
            "a counter that went backwards is not idle"
        );
        assert_eq!(third[0].read_per_second, None);
        assert_eq!(third[1].busy, Some(0.0));
    }

    #[test]
    fn a_machine_without_disk_files_has_no_disks_rather_than_idle_ones() {
        let scratch = Directory::new("no-disks");
        let mut monitor = DiskMonitor::new();
        assert!(monitor
            .refresh(scratch.path.as_path(), &scratch.join("sys"), Instant::now())
            .is_empty());
    }

    #[test]
    fn names_are_ordered_by_their_numbers_and_only_plain_names_are_kept() {
        assert_eq!(natural_order("nvme2n1", "nvme10n1"), Ordering::Less);
        assert_eq!(natural_order("nvme1n1", "nvme1n2"), Ordering::Less);
        assert_eq!(natural_order("nvme9n1", "sda"), Ordering::Less);
        assert_eq!(natural_order("sda", "sdb"), Ordering::Less);
        assert_eq!(natural_order("sdz", "sdaa"), Ordering::Greater);
        assert_eq!(natural_order("vda", "vda"), Ordering::Equal);
        assert!(valid_name("nvme0n1") && valid_name("mmcblk0"));
        assert!(!valid_name("") && !valid_name("../sda") && !valid_name("sd a"));
        assert!(!valid_name("a:b"), "a colon would split a history token");
        assert!(!valid_name(&"x".repeat(33)));
    }

    #[test]
    fn most_busy_is_the_disk_with_the_most_busy_time_over_the_last_minute() {
        let disks = named(&["nvme0n1", "nvme1n1", "sda"]);
        assert_eq!(busiest(&[], &[sample(&[("sda", 1.0)])]), None);
        assert_eq!(busiest(&disks, &[]), Some(0), "no history is Disk 1");

        let mut history = vec![sample(&[("nvme0n1", 0.1), ("nvme1n1", 0.0), ("sda", 1.0)]); 600];
        history.extend(vec![
            sample(&[
                ("nvme0n1", 0.1),
                ("nvme1n1", 0.9),
                ("sda", 0.0)
            ]);
            BUSIEST_WINDOW
        ]);
        assert_eq!(busiest(&disks, &history), Some(1));

        // A disk that is no longer present is never chosen, however busy.
        let without_second = named(&["nvme0n1", "sda"]);
        assert_eq!(busiest(&without_second, &history), Some(0));
    }

    #[test]
    fn most_busy_breaks_a_tie_by_disk_number_and_keeps_it_when_idle() {
        let disks = named(&["nvme0n1", "nvme1n1"]);
        let idle = vec![sample(&[("nvme0n1", 0.0), ("nvme1n1", 0.0)]); 200];
        assert_eq!(busiest(&disks, &idle), Some(0));
        let level = vec![sample(&[("nvme0n1", 0.5), ("nvme1n1", 0.5)]); 200];
        assert_eq!(busiest(&disks, &level), Some(0));

        // Once the second disk has been drawn, falling level with it — or
        // both going idle — does not move the graph back.
        let mut history = vec![sample(&[("nvme0n1", 0.0), ("nvme1n1", 1.0)]); 120];
        history.extend(vec![sample(&[("nvme0n1", 0.0), ("nvme1n1", 0.0)]); 600]);
        assert_eq!(busiest(&disks, &history), Some(1));
        history.extend(vec![sample(&[("nvme0n1", 0.4), ("nvme1n1", 0.4)]); 600]);
        assert_eq!(busiest(&disks, &history), Some(1));
    }

    #[test]
    fn most_busy_does_not_flicker_between_disks_taking_turns() {
        let disks = named(&["nvme0n1", "nvme1n1"]);
        // Each disk is fully busy for three seconds while the other rests,
        // turn and turn about. Every one-minute total is within the margin,
        // so every prefix of this history resolves to the same disk.
        let history = (0..900)
            .map(|second| {
                if (second / 3) % 2 == 0 {
                    sample(&[("nvme0n1", 1.0), ("nvme1n1", 0.0)])
                } else {
                    sample(&[("nvme0n1", 0.0), ("nvme1n1", 1.0)])
                }
            })
            .collect::<Vec<_>>();
        let answers = (1..=history.len())
            .map(|end| busiest(&disks, &history[..end]))
            .collect::<Vec<_>>();
        assert!(
            answers.iter().all(|answer| *answer == Some(0)),
            "the graph moved between two disks taking turns"
        );

        // A disk that pulls clearly ahead is followed, and within a minute.
        let mut history = history;
        let before = history.len();
        history.extend(vec![
            sample(&[("nvme0n1", 0.0), ("nvme1n1", 1.0)]);
            BUSIEST_WINDOW
        ]);
        let moved = (before..=history.len())
            .find(|end| busiest(&disks, &history[..*end]) == Some(1))
            .expect("the clearly busier disk is followed");
        assert!(moved - before <= BUSIEST_WINDOW);
    }

    #[test]
    fn implausible_disks_are_refused() {
        let good = Disk {
            name: "nvme0n1".to_owned(),
            model: Some("Acme SSD Rapid 9000 2TB".to_owned()),
            size: 1,
            rotational: Some(false),
            busy: Some(0.5),
            read_per_second: Some(1),
            written_per_second: Some(2),
        };
        assert!(good.plausible());
        for bad in [
            Disk {
                name: "/dev/sda".to_owned(),
                ..good.clone()
            },
            Disk {
                model: Some(" padded ".to_owned()),
                ..good.clone()
            },
            Disk {
                model: Some("line\nbreak".to_owned()),
                ..good.clone()
            },
            Disk {
                busy: Some(1.5),
                ..good.clone()
            },
            Disk {
                busy: Some(f64::NAN),
                ..good.clone()
            },
        ] {
            assert!(!bad.plausible(), "{bad:?} was believed");
        }
    }
}
