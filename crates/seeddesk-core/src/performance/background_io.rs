//! What background work wrote to the drives, minute by minute.
//!
//! Every job the scheduler starts here runs in a child cgroup of its own,
//! `job-<slot>`, below the background group the controller delegates
//! (`seeddesk-background-work.service`), labelled with the job's id and kind
//! as user extended attributes ([`BACKGROUND_JOB_ID_XATTR`],
//! [`BACKGROUND_JOB_KIND_XATTR`]; the scheduler's job group writes them).
//! Where the controller also delegates the `io` controller, each such cgroup
//! counts what its processes read and wrote on every drive, whoever issued
//! the I/O inside it.
//!
//! A job's cgroup is removed the moment the job ends, so a minute's sample
//! would miss every job shorter than a minute. [`BackgroundIoSampler::tick`]
//! therefore reads every job cgroup once a second, on the snapshot worker and
//! never on the desktop thread, and charges each its growth since the last
//! reading; a cgroup that appeared since then is charged everything it
//! counted. What a job wrote in its last second, and what the kernel wrote
//! back for it after its cgroup was gone, still reaches the background
//! group's own hierarchical counters, so the report states the difference
//! between the group's total and the sum over its jobs as unattributed
//! rather than letting it vanish.
//!
//! A VM run is one QEMU process inside a job cgroup labelled `vm`: its own
//! `/proc/<pid>/io` says what the guest made the host write, apart from the
//! harness around it. The system drives are the physical disks under the root
//! filesystem, through any device-mapper layers, and their flush count is the
//! one number here no cgroup can give.
//!
//! Content-free like the rest of the record: job ids and kinds exactly as
//! the pool validated them, kernel disk names, and counters — never a path,
//! a command line or a process name beyond recognising QEMU. Observation
//! only: nothing reads it to decide anything, and a counter the kernel did
//! not offer is absent, never zero.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};

/// The user extended attribute naming a job cgroup's job; SDScheduler does not write it.
pub const BACKGROUND_JOB_ID_XATTR: &str = "user.seeddesk.job";
/// The user extended attribute naming a job cgroup's kind; SDScheduler does not write it.
pub const BACKGROUND_JOB_KIND_XATTR: &str = "user.seeddesk.kind";
/// How often the worker reads the job cgroups between snapshots.
pub const BACKGROUND_IO_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const JOB_CGROUP_PREFIX: &str = "job-";
pub const UNLABELLED_JOB: &str = "unlabelled";
/// The kind whose cgroups are searched for QEMU processes.
const VM_KIND: &str = "vm";
/// What `/proc/<pid>/comm` starts with for a QEMU system emulator.
const QEMU_COMMAND_PREFIX: &str = "qemu-system-";
const MAX_LABEL_BYTES: usize = 96;
const MAX_JOBS: usize = 128;
const MAX_VM_RUNS: usize = 64;
const MAX_SYSTEM_DRIVES: usize = 8;
const MAX_DEVICE_DEPTH: usize = 8;
const SECTOR_BYTES: u64 = 512;
/// Block drivers that only pass I/O on to another device, whose counters
/// would count the same bytes twice.
const STACKED_BLOCK_DRIVERS: [&str; 5] = ["device-mapper", "md", "mdp", "loop", "zram"];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundIoReport {
    /// The whole background group, every job and everything else in it,
    /// from its own hierarchical counters. Absent where they cannot be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupIoReport>,
    /// Each job id's cgroups, summed: several gates may run the same job.
    #[serde(default)]
    pub jobs: BTreeMap<String, JobIoReport>,
    /// Job ids past what one snapshot keeps; their bytes are unattributed.
    #[serde(default)]
    pub jobs_dropped: usize,
    /// What the group wrote that no job cgroup was seen to write: work
    /// outside job cgroups, a job's last second, and write-back after a
    /// job's cgroup was gone. Absent without the group's own counters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattributed_written_bytes: Option<u64>,
    /// Each QEMU process that wrote this interval, largest first.
    #[serde(default)]
    pub vm_runs: Vec<VmRunIoReport>,
    #[serde(default)]
    pub vm_runs_dropped: usize,
    /// The physical drives under the root filesystem.
    #[serde(default)]
    pub system_drives: Vec<SystemDriveReport>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupIoReport {
    pub read_bytes: u64,
    pub written_bytes: u64,
    pub read_operations: u64,
    pub write_operations: u64,
    /// How long some, or all, of the group's tasks stalled on I/O.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_some_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_full_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobIoReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// How many of its cgroups were seen this interval.
    pub runs: usize,
    pub read_bytes: u64,
    pub written_bytes: u64,
    pub read_operations: u64,
    pub write_operations: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VmRunIoReport {
    /// The job whose cgroup the QEMU process runs in.
    pub job: String,
    /// What the guest made the host read and write, from the QEMU process's
    /// own I/O accounting (`read_bytes`, and `write_bytes` less
    /// `cancelled_write_bytes`).
    pub read_bytes: u64,
    pub written_bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemDriveReport {
    /// The kernel's name for the disk, such as `nvme1n1`.
    pub device: String,
    pub written_bytes: u64,
    pub write_operations: u64,
    pub flush_operations: u64,
    pub flush_ms: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct IoCounters {
    read_bytes: u64,
    written_bytes: u64,
    read_operations: u64,
    write_operations: u64,
}

impl IoCounters {
    fn since(self, earlier: Self) -> Self {
        Self {
            read_bytes: self.read_bytes.saturating_sub(earlier.read_bytes),
            written_bytes: self.written_bytes.saturating_sub(earlier.written_bytes),
            read_operations: self.read_operations.saturating_sub(earlier.read_operations),
            write_operations: self
                .write_operations
                .saturating_sub(earlier.write_operations),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DiskCounters {
    written_sectors: u64,
    write_operations: u64,
    flush_operations: u64,
    flush_ms: u64,
}

struct TrackedGroup {
    job: String,
    kind: Option<String>,
    last: IoCounters,
}

struct TrackedVm {
    read: u64,
    written: u64,
}

#[derive(Default)]
struct JobAccumulator {
    kind: Option<String>,
    groups: BTreeSet<(String, u64)>,
    counters: IoCounters,
}

pub struct BackgroundIoSampler {
    group: PathBuf,
    proc_root: PathBuf,
    sys_root: PathBuf,
    stacked: BTreeSet<u32>,
    groups: BTreeMap<(String, u64), TrackedGroup>,
    vms: BTreeMap<(i32, u64), TrackedVm>,
    jobs: BTreeMap<String, JobAccumulator>,
    vm_interval: BTreeMap<(i32, u64), (String, u64, u64)>,
    group_baseline: Option<(IoCounters, Option<u64>, Option<u64>)>,
    drives: Vec<String>,
    drive_baseline: BTreeMap<String, DiskCounters>,
}

impl BackgroundIoSampler {
    #[must_use]
    pub fn new() -> Self {
        Self::with_roots(
            crate::resource_control::background_work_control_group(),
            PathBuf::from("/proc"),
            PathBuf::from("/sys"),
            system_drives(Path::new("/"), Path::new("/proc"), Path::new("/sys")),
        )
    }

    fn with_roots(
        group: PathBuf,
        proc_root: PathBuf,
        sys_root: PathBuf,
        drives: Vec<String>,
    ) -> Self {
        let stacked = stacked_block_majors(&proc_root);
        let mut sampler = Self {
            group,
            proc_root,
            sys_root,
            stacked,
            groups: BTreeMap::new(),
            vms: BTreeMap::new(),
            jobs: BTreeMap::new(),
            vm_interval: BTreeMap::new(),
            group_baseline: None,
            drives,
            drive_baseline: BTreeMap::new(),
        };
        // The first reading is the baseline: what came before this sampler
        // is not charged to its first interval.
        sampler.read_groups(false);
        sampler.read_vms(false);
        sampler.group_baseline = sampler.read_group_totals();
        sampler.drive_baseline = sampler.read_drives();
        sampler
    }

    /// Read every job cgroup and QEMU process once, charging each what it did
    /// since the last reading.
    pub fn tick(&mut self) {
        self.read_groups(true);
        self.read_vms(true);
    }

    /// The interval since the previous report, and start the next one.
    pub fn report(&mut self) -> BackgroundIoReport {
        self.tick();
        let mut report = BackgroundIoReport::default();
        let totals = self.read_group_totals();
        let mut attributed = 0u64;
        for (job, accumulated) in std::mem::take(&mut self.jobs) {
            attributed = attributed.saturating_add(accumulated.counters.written_bytes);
            if report.jobs.len() >= MAX_JOBS {
                report.jobs_dropped += 1;
                continue;
            }
            report.jobs.insert(
                job,
                JobIoReport {
                    kind: accumulated.kind,
                    runs: accumulated.groups.len(),
                    read_bytes: accumulated.counters.read_bytes,
                    written_bytes: accumulated.counters.written_bytes,
                    read_operations: accumulated.counters.read_operations,
                    write_operations: accumulated.counters.write_operations,
                },
            );
        }
        if let (Some((now, some_now, full_now)), Some((then, some_then, full_then))) =
            (totals, self.group_baseline)
        {
            let delta = now.since(then);
            let stall = |now: Option<u64>, then: Option<u64>| {
                now.zip(then)
                    .map(|(now, then)| now.saturating_sub(then) / 1000)
            };
            report.unattributed_written_bytes =
                Some(delta.written_bytes.saturating_sub(attributed));
            report.group = Some(GroupIoReport {
                read_bytes: delta.read_bytes,
                written_bytes: delta.written_bytes,
                read_operations: delta.read_operations,
                write_operations: delta.write_operations,
                io_some_ms: stall(some_now, some_then),
                io_full_ms: stall(full_now, full_then),
            });
        }
        if totals.is_some() {
            self.group_baseline = totals;
        }
        let mut runs = std::mem::take(&mut self.vm_interval)
            .into_values()
            .filter(|(_, read, written)| *read > 0 || *written > 0)
            .map(|(job, read_bytes, written_bytes)| VmRunIoReport {
                job,
                read_bytes,
                written_bytes,
            })
            .collect::<Vec<_>>();
        runs.sort_by_key(|run| std::cmp::Reverse(run.written_bytes));
        report.vm_runs_dropped = runs.len().saturating_sub(MAX_VM_RUNS);
        runs.truncate(MAX_VM_RUNS);
        report.vm_runs = runs;
        let drives = self.read_drives();
        for (device, now) in &drives {
            if let Some(then) = self.drive_baseline.get(device) {
                report.system_drives.push(SystemDriveReport {
                    device: device.clone(),
                    written_bytes: now
                        .written_sectors
                        .saturating_sub(then.written_sectors)
                        .saturating_mul(SECTOR_BYTES),
                    write_operations: now.write_operations.saturating_sub(then.write_operations),
                    flush_operations: now.flush_operations.saturating_sub(then.flush_operations),
                    flush_ms: now.flush_ms.saturating_sub(then.flush_ms),
                });
            }
        }
        self.drive_baseline = drives;
        report
    }

    fn job_groups(&self) -> Vec<(String, u64, PathBuf)> {
        let Ok(entries) = fs::read_dir(&self.group) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_str()?.to_owned();
                let suffix = name.strip_prefix(JOB_CGROUP_PREFIX)?;
                if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
                    return None;
                }
                let metadata = fs::symlink_metadata(entry.path()).ok()?;
                metadata
                    .is_dir()
                    .then(|| (name, metadata.ino(), entry.path()))
            })
            .collect()
    }

    fn read_groups(&mut self, charge: bool) {
        let mut seen = BTreeMap::new();
        for (name, inode, path) in self.job_groups() {
            let Some(counters) = fs::read_to_string(path.join("io.stat"))
                .ok()
                .and_then(|text| parse_io_stat(&text, &self.stacked))
            else {
                continue;
            };
            let key = (name, inode);
            let (job, kind, earlier) = match self.groups.remove(&key) {
                Some(tracked) => (tracked.job, tracked.kind, tracked.last),
                None => {
                    let job = read_label(&path, BACKGROUND_JOB_ID_XATTR)
                        .unwrap_or_else(|| UNLABELLED_JOB.to_owned());
                    let kind = read_label(&path, BACKGROUND_JOB_KIND_XATTR);
                    // Born since the last reading: everything it counted
                    // happened since then. The first reading charges nothing.
                    let earlier = if charge {
                        IoCounters::default()
                    } else {
                        counters
                    };
                    (job, kind, earlier)
                }
            };
            if charge {
                let accumulated = self.jobs.entry(job.clone()).or_default();
                accumulated.kind = accumulated.kind.take().or_else(|| kind.clone());
                accumulated.groups.insert(key.clone());
                let delta = counters.since(earlier);
                let sum = &mut accumulated.counters;
                sum.read_bytes = sum.read_bytes.saturating_add(delta.read_bytes);
                sum.written_bytes = sum.written_bytes.saturating_add(delta.written_bytes);
                sum.read_operations = sum.read_operations.saturating_add(delta.read_operations);
                sum.write_operations = sum.write_operations.saturating_add(delta.write_operations);
            }
            seen.insert(
                key,
                TrackedGroup {
                    job,
                    kind,
                    last: counters,
                },
            );
        }
        self.groups = seen;
    }

    fn read_vms(&mut self, charge: bool) {
        let mut seen = BTreeMap::new();
        let vm_groups = self
            .groups
            .iter()
            .filter(|(_, tracked)| tracked.kind.as_deref() == Some(VM_KIND))
            .map(|((name, _), tracked)| (self.group.join(name), tracked.job.clone()))
            .collect::<Vec<_>>();
        for (path, job) in vm_groups {
            let Ok(members) = fs::read_to_string(path.join("cgroup.procs")) else {
                continue;
            };
            for pid in members
                .lines()
                .filter_map(|line| line.trim().parse::<i32>().ok())
            {
                let process = self.proc_root.join(pid.to_string());
                let is_qemu = fs::read_to_string(process.join("comm"))
                    .is_ok_and(|command| command.starts_with(QEMU_COMMAND_PREFIX));
                if !is_qemu {
                    continue;
                }
                let Some(start) = fs::read_to_string(process.join("stat"))
                    .ok()
                    .and_then(|contents| super::parse_process_stat(pid, &contents))
                    .map(|stat| stat.start_ticks)
                else {
                    continue;
                };
                let Some((read, written)) = process_io_counters(&self.proc_root, pid, start) else {
                    continue;
                };
                let key = (pid, start);
                let (earlier_read, earlier_written) = match self.vms.remove(&key) {
                    Some(tracked) => (tracked.read, tracked.written),
                    None if charge => (0, 0),
                    None => (read, written),
                };
                if charge {
                    let entry = self
                        .vm_interval
                        .entry(key)
                        .or_insert_with(|| (job.clone(), 0, 0));
                    entry.1 = entry.1.saturating_add(read.saturating_sub(earlier_read));
                    entry.2 = entry
                        .2
                        .saturating_add(written.saturating_sub(earlier_written));
                }
                seen.insert(key, TrackedVm { read, written });
            }
        }
        self.vms = seen;
    }

    fn read_group_totals(&self) -> Option<(IoCounters, Option<u64>, Option<u64>)> {
        let counters = fs::read_to_string(self.group.join("io.stat"))
            .ok()
            .and_then(|text| parse_io_stat(&text, &self.stacked))?;
        let (some, full) = fs::read_to_string(self.group.join("io.pressure"))
            .ok()
            .map_or((None, None), |text| parse_pressure_totals(&text));
        Some((counters, some, full))
    }

    fn read_drives(&self) -> BTreeMap<String, DiskCounters> {
        self.drives
            .iter()
            .filter_map(|device| {
                let text =
                    fs::read_to_string(self.sys_root.join("block").join(device).join("stat"))
                        .ok()?;
                Some((device.clone(), parse_disk_stat(&text)?))
            })
            .collect()
    }
}

impl Default for BackgroundIoSampler {
    fn default() -> Self {
        Self::new()
    }
}

/// A job id or kind as the pool writes it: lowercase words joined by `-`.
fn valid_label(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_LABEL_BYTES
        && text.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn read_label(path: &Path, attribute: &str) -> Option<String> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let name = CString::new(attribute).ok()?;
    let mut buffer = [0u8; MAX_LABEL_BYTES + 1];
    // SAFETY: both strings are NUL-terminated and the buffer's length is the
    // one passed; the kernel writes at most that many bytes.
    let length = unsafe {
        libc::getxattr(
            path.as_ptr(),
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    let length = usize::try_from(length).ok()?;
    let text = std::str::from_utf8(buffer.get(..length)?).ok()?;
    valid_label(text).then(|| text.to_owned())
}

fn stacked_block_majors(proc_root: &Path) -> BTreeSet<u32> {
    let Ok(text) = fs::read_to_string(proc_root.join("devices")) else {
        return BTreeSet::new();
    };
    text.lines()
        .skip_while(|line| !line.starts_with("Block devices:"))
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let major = fields.next()?.parse::<u32>().ok()?;
            let driver = fields.next()?;
            (fields.next().is_none() && STACKED_BLOCK_DRIVERS.contains(&driver)).then_some(major)
        })
        .collect()
}

/// A cgroup's `io.stat`, summed over its physical drives; None when a line
/// is not understood, rather than a wrong sum. An empty file is zeros.
fn parse_io_stat(text: &str, stacked: &BTreeSet<u32>) -> Option<IoCounters> {
    let mut counters = IoCounters::default();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(device) = fields.next() else {
            continue;
        };
        let (major, minor) = device.split_once(':')?;
        let major = major.parse::<u32>().ok()?;
        minor.parse::<u32>().ok()?;
        if stacked.contains(&major) {
            continue;
        }
        for field in fields {
            let Some((name, value)) = field.split_once('=') else {
                continue;
            };
            let Ok(value) = value.parse::<u64>() else {
                continue;
            };
            let slot = match name {
                "rbytes" => &mut counters.read_bytes,
                "wbytes" => &mut counters.written_bytes,
                "rios" => &mut counters.read_operations,
                "wios" => &mut counters.write_operations,
                _ => continue,
            };
            *slot = slot.saturating_add(value);
        }
    }
    Some(counters)
}

/// The `some` and `full` totals of a pressure file, in microseconds.
fn parse_pressure_totals(text: &str) -> (Option<u64>, Option<u64>) {
    let total = |kind: &str| {
        text.lines()
            .find(|line| line.split_whitespace().next() == Some(kind))
            .and_then(|line| {
                line.split_whitespace()
                    .find_map(|field| field.strip_prefix("total="))
            })
            .and_then(|value| value.parse().ok())
    };
    (total("some"), total("full"))
}

fn process_io_counters(proc_root: &Path, pid: i32, start: u64) -> Option<(u64, u64)> {
    // Scratch proc trees are deterministic fixture inputs, never a production
    // fallback. The release sampler always uses the fixed privileged service.
    #[cfg(test)]
    if proc_root != Path::new("/proc") {
        return fs::read_to_string(proc_root.join(pid.to_string()).join("io"))
            .ok()
            .and_then(|text| parse_process_io(&text));
    }
    let _ = proc_root;
    let handle = crate::process_priority::open_pidfd(u32::try_from(pid).ok()?).ok()?;
    crate::privileged_service::process_io_for(&handle, start).ok()
}

/// `read_bytes`, and `write_bytes` less `cancelled_write_bytes`, of
/// `/proc/<pid>/io`.
#[cfg(test)]
fn parse_process_io(text: &str) -> Option<(u64, u64)> {
    let value = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|value| value.trim().parse::<u64>().ok())
    };
    let read = value("read_bytes")?;
    let written = value("write_bytes")?;
    let cancelled = value("cancelled_write_bytes").unwrap_or(0);
    Some((read, written.saturating_sub(cancelled)))
}

/// `/sys/block/<disk>/stat`: writes are fields 5 and 7, flushes 16 and 17.
fn parse_disk_stat(text: &str) -> Option<DiskCounters> {
    let fields = text
        .split_whitespace()
        .map(|field| field.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    Some(DiskCounters {
        write_operations: *fields.get(4)?,
        written_sectors: *fields.get(6)?,
        flush_operations: *fields.get(15)?,
        flush_ms: *fields.get(16)?,
    })
}

/// The physical disks under the filesystem mounted at `mount_point`,
/// through any device-mapper or other stacked layers; empty when they cannot
/// be named.
fn system_drives(mount_point: &Path, proc_root: &Path, sys_root: &Path) -> Vec<String> {
    let Some((major, minor)) = mounted_device(mount_point, proc_root) else {
        return Vec::new();
    };
    let Ok(start) = fs::canonicalize(sys_root.join(format!("dev/block/{major}:{minor}"))) else {
        return Vec::new();
    };
    let mut disks = BTreeSet::new();
    collect_disks(&start, sys_root, 0, &mut disks);
    disks.into_iter().take(MAX_SYSTEM_DRIVES).collect()
}

fn collect_disks(device: &Path, sys_root: &Path, depth: usize, disks: &mut BTreeSet<String>) {
    if depth > MAX_DEVICE_DEPTH {
        return;
    }
    let slaves = fs::read_dir(device.join("slaves"))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if !slaves.is_empty() {
        for slave in slaves {
            if let Ok(path) = fs::canonicalize(sys_root.join("class/block").join(&slave)) {
                collect_disks(&path, sys_root, depth + 1, disks);
            }
        }
        return;
    }
    let disk = if device.join("partition").is_file() {
        device.parent()
    } else {
        Some(device)
    };
    if let Some(name) = disk
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .filter(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
    {
        disks.insert(name.to_owned());
    }
}

/// The block device the filesystem at `mount_point` is mounted from: its
/// source in the mount table where that names a device node, else the
/// filesystem's own device number.
fn mounted_device(mount_point: &Path, proc_root: &Path) -> Option<(u32, u32)> {
    let wanted = mount_point.to_str()?;
    let source = fs::read_to_string(proc_root.join("self/mountinfo"))
        .ok()
        .and_then(|table| {
            table.lines().rev().find_map(|line| {
                let (before, after) = line.split_once(" - ")?;
                (before.split_whitespace().nth(4)? == wanted)
                    .then(|| after.split_whitespace().nth(1).map(str::to_owned))?
            })
        });
    let device = source
        .filter(|source| source.starts_with("/dev/"))
        .and_then(|source| fs::metadata(source).ok())
        .filter(|metadata| metadata.rdev() != 0)
        .map(|metadata| metadata.rdev())
        .or_else(|| {
            fs::metadata(mount_point)
                .ok()
                .map(|metadata| metadata.dev())
        })?;
    Some((libc::major(device), libc::minor(device)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stacked() -> BTreeSet<u32> {
        [252].into_iter().collect()
    }

    #[test]
    fn io_stat_counts_physical_drives_once_and_refuses_what_it_cannot_read() {
        let text = "259:0 rbytes=100 wbytes=4096 rios=1 wios=2 dbytes=0 dios=0\n\
                    252:0 rbytes=100 wbytes=4096 rios=1 wios=2 dbytes=0 dios=0\n\
                    8:0 rbytes=1 wbytes=10 rios=1 wios=1\n";
        assert_eq!(
            parse_io_stat(text, &stacked()),
            Some(IoCounters {
                read_bytes: 101,
                written_bytes: 4106,
                read_operations: 2,
                write_operations: 3,
            })
        );
        assert_eq!(parse_io_stat("", &stacked()), Some(IoCounters::default()));
        assert_eq!(parse_io_stat("nonsense wbytes=1\n", &stacked()), None);
    }

    #[test]
    fn the_counters_of_other_files_are_read_by_their_documented_fields() {
        assert_eq!(
            parse_pressure_totals(
                "some avg10=0.00 avg60=0.00 avg300=0.00 total=12000\n\
                 full avg10=0.00 avg60=0.00 avg300=0.00 total=3000\n"
            ),
            (Some(12_000), Some(3_000))
        );
        assert_eq!(
            parse_process_io(
                "rchar: 1\nwchar: 2\nsyscr: 3\nsyscw: 4\nread_bytes: 4096\n\
                 write_bytes: 8192\ncancelled_write_bytes: 4096\n"
            ),
            Some((4096, 4096))
        );
        let disk = parse_disk_stat("  10 0 80 5  20 0 160 7  0 12 12  0 0 0 0  3 9\n").unwrap();
        assert_eq!(
            disk,
            DiskCounters {
                written_sectors: 160,
                write_operations: 20,
                flush_operations: 3,
                flush_ms: 9,
            }
        );
        assert!(valid_label("vm-full-session-chain"));
        for refused in ["", "Job", "a--b", "-a", "a/b", "../x"] {
            assert!(!valid_label(refused), "{refused:?}");
        }
    }

    struct Tree {
        _directory: tempfile::TempDir,
        group: PathBuf,
        proc_root: PathBuf,
        sys_root: PathBuf,
    }

    impl Tree {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let group = directory.path().join("group");
            let proc_root = directory.path().join("proc");
            let sys_root = directory.path().join("sys");
            fs::create_dir_all(&group).unwrap();
            fs::create_dir_all(&proc_root).unwrap();
            fs::create_dir_all(sys_root.join("block/nvme1n1")).unwrap();
            seeddesk_atomic_file::write(
                proc_root.join("devices"),
                "Character devices:\n  1 mem\n\nBlock devices:\n259 blkext\n252 device-mapper\n",
            )
            .unwrap();
            Self {
                _directory: directory,
                group,
                proc_root,
                sys_root,
            }
        }

        fn group_writes(&self, written: u64) {
            seeddesk_atomic_file::write(
                self.group.join("io.stat"),
                format!("259:0 rbytes=0 wbytes={written} rios=0 wios=1\n252:0 wbytes={written}\n"),
            )
            .unwrap();
            seeddesk_atomic_file::write(
                self.group.join("io.pressure"),
                "some avg10=0 avg60=0 avg300=0 total=5000\nfull avg10=0 avg60=0 avg300=0 total=1000\n",
            )
            .unwrap();
        }

        fn job(&self, slot: u32, job: Option<&str>, kind: &str, written: u64) -> PathBuf {
            let path = self.group.join(format!("job-{slot}"));
            fs::create_dir_all(&path).unwrap();
            seeddesk_atomic_file::write(
                path.join("io.stat"),
                format!("259:0 rbytes=0 wbytes={written} rios=0 wios=1\n"),
            )
            .unwrap();
            if let Some(job) = job {
                label(&path, BACKGROUND_JOB_ID_XATTR, job);
            }
            label(&path, BACKGROUND_JOB_KIND_XATTR, kind);
            path
        }

        fn disk(&self, sectors: u64, flushes: u64) {
            seeddesk_atomic_file::write(
                self.sys_root.join("block/nvme1n1/stat"),
                format!("0 0 0 0 5 0 {sectors} 0 0 0 0 0 0 0 0 {flushes} 4\n"),
            )
            .unwrap();
        }

        fn sampler(&self) -> BackgroundIoSampler {
            BackgroundIoSampler::with_roots(
                self.group.clone(),
                self.proc_root.clone(),
                self.sys_root.clone(),
                vec!["nvme1n1".to_owned()],
            )
        }
    }

    /// A temporary directory whose filesystem refuses user attributes leaves
    /// the job unlabelled, which the sampler reports as such.
    fn label(path: &Path, name: &str, value: &str) {
        let path = CString::new(path.as_os_str().as_bytes()).unwrap();
        let name = CString::new(name).unwrap();
        // SAFETY: NUL-terminated strings and a buffer of the length passed.
        unsafe {
            libc::setxattr(
                path.as_ptr(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            );
        }
    }

    fn labels_supported(path: &Path) -> bool {
        read_label(path, BACKGROUND_JOB_KIND_XATTR).is_some()
    }

    #[test]
    fn a_job_that_lived_between_two_snapshots_is_charged_and_the_rest_is_unattributed() {
        let tree = Tree::new();
        tree.group_writes(1_000);
        tree.disk(100, 10);
        let old = tree.job(0, Some("build-runtime"), "build", 500);
        let mut sampler = tree.sampler();
        let labelled = labels_supported(&old);

        // The job running at the baseline is charged only its growth; a job
        // born and gone between two snapshots is charged everything it
        // counted, because a tick saw it.
        tree.job(0, Some("build-runtime"), "build", 800);
        let short = tree.job(1, Some("tests-root"), "tests", 300);
        sampler.tick();
        fs::remove_file(short.join("io.stat")).unwrap();
        fs::remove_dir(&short).unwrap();
        tree.group_writes(3_000);
        tree.disk(300, 13);
        let report = sampler.report();

        let names = |name: &'static str| if labelled { name } else { UNLABELLED_JOB };
        if labelled {
            assert_eq!(report.jobs[names("build-runtime")].written_bytes, 300);
            assert_eq!(report.jobs[names("tests-root")].written_bytes, 300);
            assert_eq!(report.jobs["tests-root"].kind.as_deref(), Some("tests"));
        } else {
            assert_eq!(report.jobs[UNLABELLED_JOB].written_bytes, 600);
        }
        let group = report.group.unwrap();
        assert_eq!(group.written_bytes, 2_000);
        assert_eq!(report.unattributed_written_bytes, Some(1_400));
        assert_eq!(
            report.system_drives,
            vec![SystemDriveReport {
                device: "nvme1n1".to_owned(),
                written_bytes: 200 * 512,
                write_operations: 0,
                flush_operations: 3,
                flush_ms: 0,
            }]
        );

        // The next interval starts from here: nothing is charged twice.
        let report = sampler.report();
        assert!(report.jobs.values().all(|job| job.written_bytes == 0));
        assert_eq!(report.group.unwrap().written_bytes, 0);
    }

    #[test]
    fn unreadable_counters_stay_absent() {
        let tree = Tree::new();
        let mut sampler = tree.sampler();
        let report = sampler.report();
        assert_eq!(report.group, None);
        assert_eq!(report.unattributed_written_bytes, None);
        assert!(report.jobs.is_empty() && report.system_drives.is_empty());
        let encoded = serde_json::to_value(&report).unwrap();
        assert!(encoded.get("group").is_none());
        assert!(encoded.get("unattributed_written_bytes").is_none());
    }

    #[test]
    fn a_vm_run_is_a_qemu_process_in_a_vm_job_and_is_charged_its_own_io() {
        let tree = Tree::new();
        let group = tree.job(2, Some("vm-full-idle-lock"), "vm", 0);
        assert!(
            labels_supported(&group),
            "the fixture filesystem must support user attributes"
        );
        seeddesk_atomic_file::write(group.join("cgroup.procs"), "4242\n4243\n").unwrap();
        let process = |pid: u32, command: &str, start: u64, written: u64| {
            let directory = tree.proc_root.join(pid.to_string());
            fs::create_dir_all(&directory).unwrap();
            seeddesk_atomic_file::write(directory.join("comm"), format!("{command}\n")).unwrap();
            let mut stat = format!("{pid} ({command}) S");
            for field in 4..=21 {
                stat.push_str(&format!(" {}", if field == 4 { 1 } else { 0 }));
            }
            stat.push_str(&format!(" {start} 0 0\n"));
            seeddesk_atomic_file::write(directory.join("stat"), stat).unwrap();
            seeddesk_atomic_file::write(
                directory.join("io"),
                format!("read_bytes: 10\nwrite_bytes: {written}\ncancelled_write_bytes: 0\n"),
            )
            .unwrap();
        };
        process(4242, "qemu-system-x86", 77, 1_000);
        process(4243, "python3", 78, 5_000);
        let mut sampler = tree.sampler();
        process(4242, "qemu-system-x86", 77, 4_000);
        let report = sampler.report();
        assert_eq!(
            report.vm_runs,
            vec![VmRunIoReport {
                job: "vm-full-idle-lock".to_owned(),
                read_bytes: 0,
                written_bytes: 3_000,
            }]
        );
    }
}
