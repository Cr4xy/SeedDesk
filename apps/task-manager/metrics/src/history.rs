//! One reading of a machine as its history keeps it, and the log of them.
//!
//! A history is one line per second: the machine's graph figures, then the
//! bounded set of processes behind each graph. This machine's recorder
//! (Task Manager's `record` module) writes it, and so does the headless recorder SeedDesk
//! installs on another machine (`recorder/`), which builds on this module
//! and the monitors it reads. Both therefore keep exactly the same history,
//! and a window reads another machine's past with the same [`parse_sample`]
//! it reads this one's with.
//!
//! Nothing here reaches for anything but the kernel's files and the history's
//! own: no desktop, no session bus, no window toolkit. That is what lets the
//! recorder run on a server with none of them.

use std::collections::VecDeque;
use std::fs::{OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::disks::{self, DiskSample};
use crate::system::{
    Machine, Process, ProcessDisk, ProcessNetwork, ProcessReading, RecentNetworkProcess,
};

/// Sampling interval (1s): every metric is a delta from the previous reading, matching the interval
/// over which CPU load is read.
pub const INTERVAL: Duration = Duration::from_secs(1);

/// Retained samples per metric (~3 hours at 1 Hz), exceeding a multi-monitor window's pixel width
/// so the left end of a graph is not permanently blank.
pub const RETAINED_SAMPLES: usize = 10 * 1024;

/// How many contributors to one resource are retained with each graph sample.
pub const PROCESS_SAMPLE_LIMIT: usize = 10;

/// How long the log is allowed to grow before it is written out again from
/// what the recorder is holding. Twice what is kept, so compaction is a rare
/// event rather than a second job done every second.
pub const COMPACT_AT_LINES: usize = RETAINED_SAMPLES * 2;

/// A process name is enough to identify a culprit without retaining an
/// arbitrary-length string a process supplied.
pub const MAX_PROCESS_NAME_BYTES: usize = 64;
/// The union of seven top-ten lists can contain at most seventy different PIDs.
pub const MAX_RECORDED_PROCESSES: usize = PROCESS_SAMPLE_LIMIT * 7;
/// Far above a line this recorder can make, and a bound before JSON parsing.
pub const MAX_SAMPLE_BYTES: usize = 16 * 1024;
/// The most history ever read. This admits one maximum-sized line for every
/// line the recorder can append before compaction, while still bounding a file
/// something else left behind.
pub const MAX_HISTORY_BYTES: u64 = MAX_SAMPLE_BYTES as u64 * COMPACT_AT_LINES as u64;

/// One process retained as a contributor to a historical sample.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HistoricalProcess {
    pub pid: i32,
    pub name: String,
    pub cpu: Option<f64>,
    pub memory: u64,
    pub gpu: Option<f64>,
    pub vram: Option<u64>,
    pub received: Option<u64>,
    pub sent: Option<u64>,
    /// Storage read and written per second, across every disk, or nothing
    /// when the broker supplied no per-process storage counters.
    pub disk_read: Option<u64>,
    pub disk_written: Option<u64>,
    /// Seconds its threads together waited for storage in the second, or
    /// nothing while the kernel did not count waiting per process.
    pub disk_waited: Option<f64>,
}

/// The bounded process attribution retained beside one graph sample.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProcessHistory {
    pub total: u32,
    /// Processes with non-zero selected-GPU work or memory (None if adapter cannot attribute
    /// execution). GPU memory keeps whole-percent zero visible because it proves an active context
    /// on this adapter.
    pub gpu_total: Option<u32>,
    /// Number of processes with selected-GPU memory, or nothing when that
    /// adapter cannot attribute memory to processes.
    pub vram_total: Option<u32>,
    /// Number of workloads with non-zero attributed traffic, or nothing when
    /// the broker could not supply two counter snapshots for this sample.
    pub network_total: Option<u32>,
    /// Adapter traffic unmatched to a running or just-finished cgroup workload (protocol overhead,
    /// forwarded traffic, inaccessible cgroups, or accounting-map pressure). Both directions are
    /// present or both absent.
    pub network_unassigned_received: Option<u64>,
    pub network_unassigned_sent: Option<u64>,
    /// Number of processes that read or wrote storage, or nothing when no
    /// per-process storage counters bounded this sample.
    pub disk_total: Option<u32>,
    /// Number of processes that waited for storage, or nothing while the
    /// kernel did not count waiting per process.
    pub disk_wait_total: Option<u32>,
    pub processes: Vec<HistoricalProcess>,
}

impl ProcessHistory {
    pub fn plausible(&self) -> bool {
        self.processes.len() <= MAX_RECORDED_PROCESSES
            && usize::try_from(self.total).is_ok_and(|total| total >= self.processes.len())
            && self.gpu_total.is_none_or(|total| total <= self.total)
            && self.vram_total.is_none_or(|total| total <= self.total)
            && self.network_total.is_none_or(|total| total <= self.total)
            && (self.network_unassigned_received.is_some()
                == self.network_unassigned_sent.is_some())
            && (self.network_total.is_some() || self.network_unassigned_received.is_none())
            && self.disk_total.is_none_or(|total| total <= self.total)
            && self.disk_wait_total.is_none_or(|total| total <= self.total)
            && self.processes.iter().enumerate().all(|(index, process)| {
                process.pid > 0
                    && !process.name.is_empty()
                    && process.name.len() <= MAX_PROCESS_NAME_BYTES
                    && !process.name.chars().any(char::is_control)
                    && process
                        .cpu
                        .is_none_or(|load| load.is_finite() && (0.0..=1.0).contains(&load))
                    && process
                        .gpu
                        .is_none_or(|load| load.is_finite() && (0.0..=1.0).contains(&load))
                    && (self.gpu_total.is_some() == process.gpu.is_some())
                    && (self.vram_total.is_some() == process.vram.is_some())
                    && (process.received.is_some() == process.sent.is_some())
                    && (self.network_total.is_some() == process.received.is_some())
                    && (process.disk_read.is_some() == process.disk_written.is_some())
                    && (self.disk_total.is_some() == process.disk_read.is_some())
                    && (self.disk_wait_total.is_some() == process.disk_waited.is_some())
                    && process
                        .disk_waited
                        .is_none_or(|waited| waited.is_finite() && waited >= 0.0)
                    && !self.processes[..index]
                        .iter()
                        .any(|earlier| earlier.pid == process.pid)
            })
    }
}

/// The compact JSON shape appended to a history line. Short field names and
/// tuple entries keep nearly three hours of repeated process names inexpensive.
type StoredProcess = (
    i32,
    String,
    Option<f64>,
    u64,
    Option<f64>,
    Option<u64>,
    Option<u64>,
    Option<u64>,
    Option<u64>,
    Option<u64>,
    Option<f64>,
);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredProcessHistory {
    #[serde(rename = "n")]
    total: u32,
    #[serde(rename = "g")]
    gpu_total: Option<u32>,
    #[serde(rename = "v")]
    vram_total: Option<u32>,
    #[serde(rename = "w")]
    network_total: Option<u32>,
    #[serde(rename = "r")]
    network_unassigned_received: Option<u64>,
    #[serde(rename = "s")]
    network_unassigned_sent: Option<u64>,
    #[serde(rename = "d")]
    disk_total: Option<u32>,
    #[serde(rename = "t")]
    disk_wait_total: Option<u32>,
    #[serde(rename = "p")]
    processes: Vec<StoredProcess>,
}

impl From<&ProcessHistory> for StoredProcessHistory {
    fn from(history: &ProcessHistory) -> Self {
        Self {
            total: history.total,
            gpu_total: history.gpu_total,
            vram_total: history.vram_total,
            network_total: history.network_total,
            network_unassigned_received: history.network_unassigned_received,
            network_unassigned_sent: history.network_unassigned_sent,
            disk_total: history.disk_total,
            disk_wait_total: history.disk_wait_total,
            processes: history
                .processes
                .iter()
                .map(|process| {
                    (
                        process.pid,
                        process.name.clone(),
                        process.cpu,
                        process.memory,
                        process.gpu,
                        process.vram,
                        process.received,
                        process.sent,
                        process.disk_read,
                        process.disk_written,
                        process.disk_waited,
                    )
                })
                .collect(),
        }
    }
}

impl From<StoredProcessHistory> for ProcessHistory {
    fn from(stored: StoredProcessHistory) -> Self {
        Self {
            total: stored.total,
            gpu_total: stored.gpu_total,
            vram_total: stored.vram_total,
            network_total: stored.network_total,
            network_unassigned_received: stored.network_unassigned_received,
            network_unassigned_sent: stored.network_unassigned_sent,
            disk_total: stored.disk_total,
            disk_wait_total: stored.disk_wait_total,
            processes: stored
                .processes
                .into_iter()
                .map(
                    |(
                        pid,
                        name,
                        cpu,
                        memory,
                        gpu,
                        vram,
                        received,
                        sent,
                        disk_read,
                        disk_written,
                        disk_waited,
                    )| HistoricalProcess {
                        pid,
                        name,
                        cpu,
                        memory,
                        gpu,
                        vram,
                        received,
                        sent,
                        disk_read,
                        disk_written,
                        disk_waited,
                    },
                )
                .collect(),
        }
    }
}

/// One reading, as one line of the log.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sample {
    pub taken: u64,
    /// Nothing for the recorder's first reading, which has no earlier reading
    /// to be a change from.
    pub cpu: Option<f64>,
    pub memory: f64,
    /// The heuristically selected graphics adapter and its dedicated graphics
    /// memory, when that driver reported each counter.
    pub gpu: Option<f64>,
    pub vram: Option<f64>,
    /// Receive and send throughput in bytes per second. A direction is absent
    /// on the first reading or when its byte counter cannot be compared with
    /// the reading before it.
    pub received: Option<u64>,
    pub sent: Option<u64>,
    /// The machine's `full avg10` I/O pressure as a share, or nothing when
    /// the kernel did not report pressure.
    pub pressure: Option<f64>,
    /// Every physical disk present at this reading and what it did.
    pub disks: Vec<DiskSample>,
    /// Nothing for an attribution-free line written by an earlier version or
    /// for a damaged attribution suffix. The machine totals remain truthful
    /// even when the optional explanation cannot be read.
    pub processes: Option<ProcessHistory>,
}

/// A bounded, single-line display name for history. The live table keeps the
/// full display name; history needs only enough to recognize the culprit.
pub fn recorded_name(name: &str) -> String {
    let clean = name
        .chars()
        .map(|character| {
            if character.is_control() {
                '\u{fffd}'
            } else {
                character
            }
        })
        .collect::<String>();
    if clean.len() <= MAX_PROCESS_NAME_BYTES {
        return if clean.is_empty() {
            "Process".to_owned()
        } else {
            clean
        };
    }
    let mut end = MAX_PROCESS_NAME_BYTES.saturating_sub('…'.len_utf8());
    while end > 0 && !clean.is_char_boundary(end) {
        end -= 1;
    }
    let mut shortened = clean[..end].to_owned();
    shortened.push('…');
    shortened
}

/// Includes a process in GPU breakdown if execution > 0 or VRAM > 0 (positive VRAM proves a context
/// and keeps whole-percent zero visible); excludes all-zero rows so process accounting does not
/// list every process.
pub fn include_in_gpu_breakdown(gpu: Option<f64>, vram: Option<u64>) -> bool {
    gpu.is_some_and(|load| load > 0.0) || vram.is_some_and(|bytes| bytes > 0)
}

/// Keep exactly the union needed to answer each top-ten question later.
pub fn process_history(
    rows: &[ProcessReading],
    recent_network: &[RecentNetworkProcess],
    gpu_supported: bool,
    vram_supported: bool,
    network_recorded: bool,
    machine_network: Option<ProcessNetwork>,
) -> ProcessHistory {
    let recent_rows = recent_network
        .iter()
        .filter(|recent| {
            !rows.iter().any(|row| {
                row.process.pid == recent.pid && row.process.start_ticks == recent.start_ticks
            })
        })
        .map(|recent| ProcessReading {
            process: Process {
                pid: recent.pid,
                name: recent.name.clone(),
                start_ticks: recent.start_ticks,
                ..Process::default()
            },
            network: Some(recent.network),
            ..ProcessReading::default()
        })
        .collect::<Vec<_>>();
    let mut cpu = rows.iter().collect::<Vec<_>>();
    cpu.sort_by(|left, right| {
        let usage = match (left.load, right.load) {
            (Some(left), Some(right)) => right.total_cmp(&left),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        };
        usage.then_with(|| left.process.pid.cmp(&right.process.pid))
    });
    let mut memory = rows.iter().collect::<Vec<_>>();
    memory.sort_by(|left, right| {
        right
            .process
            .memory
            .cmp(&left.process.memory)
            .then_with(|| left.process.pid.cmp(&right.process.pid))
    });
    let mut gpu = rows
        .iter()
        .filter(|row| gpu_supported && include_in_gpu_breakdown(row.gpu, row.vram))
        .collect::<Vec<_>>();
    gpu.sort_by(|left, right| {
        right
            .gpu
            .unwrap_or(0.0)
            .total_cmp(&left.gpu.unwrap_or(0.0))
            .then_with(|| left.process.pid.cmp(&right.process.pid))
    });
    let mut vram = rows
        .iter()
        .filter(|row| vram_supported && row.vram.is_some_and(|bytes| bytes > 0))
        .collect::<Vec<_>>();
    vram.sort_by(|left, right| {
        right
            .vram
            .unwrap_or(0)
            .cmp(&left.vram.unwrap_or(0))
            .then_with(|| left.process.pid.cmp(&right.process.pid))
    });
    let mut network = rows
        .iter()
        .chain(recent_rows.iter())
        .filter(|row| {
            network_recorded
                && row
                    .network
                    .is_some_and(|network| network.total_per_second() > 0)
        })
        .collect::<Vec<_>>();
    network.sort_by(|left, right| {
        right
            .network
            .map(ProcessNetwork::total_per_second)
            .unwrap_or(0)
            .cmp(
                &left
                    .network
                    .map(ProcessNetwork::total_per_second)
                    .unwrap_or(0),
            )
            .then_with(|| left.process.pid.cmp(&right.process.pid))
    });
    let disk_recorded = rows.iter().any(|row| row.disk.is_some());
    let wait_recorded = rows
        .iter()
        .any(|row| row.disk.and_then(|disk| disk.waited).is_some());
    let mut disk = rows
        .iter()
        .filter(|row| row.disk.is_some_and(|disk| disk.total_per_second() > 0))
        .collect::<Vec<_>>();
    disk.sort_by(|left, right| {
        right
            .disk
            .map_or(0, ProcessDisk::total_per_second)
            .cmp(&left.disk.map_or(0, ProcessDisk::total_per_second))
            .then_with(|| left.process.pid.cmp(&right.process.pid))
    });
    let waited_of = |row: &ProcessReading| row.disk.and_then(|disk| disk.waited).unwrap_or(0.0);
    let mut waited = rows
        .iter()
        .filter(|row| waited_of(row) > 0.0)
        .collect::<Vec<_>>();
    waited.sort_by(|left, right| {
        waited_of(right)
            .total_cmp(&waited_of(left))
            .then_with(|| left.process.pid.cmp(&right.process.pid))
    });
    let disk_total = disk_recorded.then(|| u32::try_from(disk.len()).unwrap_or(u32::MAX));
    let disk_wait_total = wait_recorded.then(|| u32::try_from(waited.len()).unwrap_or(u32::MAX));
    let gpu_total = gpu_supported.then(|| u32::try_from(gpu.len()).unwrap_or(u32::MAX));
    let vram_total = vram_supported.then(|| u32::try_from(vram.len()).unwrap_or(u32::MAX));
    let network_total = network_recorded.then(|| u32::try_from(network.len()).unwrap_or(u32::MAX));
    let attributed = rows
        .iter()
        .chain(recent_rows.iter())
        .filter_map(|row| row.network)
        .fold(ProcessNetwork::default(), |total, network| ProcessNetwork {
            received_per_second: total
                .received_per_second
                .saturating_add(network.received_per_second),
            sent_per_second: total
                .sent_per_second
                .saturating_add(network.sent_per_second),
        });
    let network_unassigned = network_recorded
        .then_some(machine_network)
        .flatten()
        .map(|machine| ProcessNetwork {
            received_per_second: machine
                .received_per_second
                .saturating_sub(attributed.received_per_second),
            sent_per_second: machine
                .sent_per_second
                .saturating_sub(attributed.sent_per_second),
        });

    let mut selected = Vec::with_capacity(MAX_RECORDED_PROCESSES);
    for row in cpu
        .into_iter()
        .take(PROCESS_SAMPLE_LIMIT)
        .chain(memory.into_iter().take(PROCESS_SAMPLE_LIMIT))
        .chain(gpu.into_iter().take(PROCESS_SAMPLE_LIMIT))
        .chain(vram.into_iter().take(PROCESS_SAMPLE_LIMIT))
        .chain(network.into_iter().take(PROCESS_SAMPLE_LIMIT))
        .chain(disk.into_iter().take(PROCESS_SAMPLE_LIMIT))
        .chain(waited.into_iter().take(PROCESS_SAMPLE_LIMIT))
    {
        if selected
            .iter()
            .any(|selected: &&ProcessReading| selected.process.pid == row.process.pid)
        {
            continue;
        }
        selected.push(row);
    }
    ProcessHistory {
        total: u32::try_from(rows.len().saturating_add(recent_rows.len())).unwrap_or(u32::MAX),
        gpu_total,
        vram_total,
        network_total,
        network_unassigned_received: network_unassigned.map(|network| network.received_per_second),
        network_unassigned_sent: network_unassigned.map(|network| network.sent_per_second),
        disk_total,
        disk_wait_total,
        processes: selected
            .into_iter()
            .map(|row| HistoricalProcess {
                pid: row.process.pid,
                name: recorded_name(&row.process.name),
                cpu: row.load,
                memory: row.process.memory,
                gpu: gpu_supported.then(|| row.gpu.unwrap_or(0.0)),
                vram: vram_supported.then(|| row.vram.unwrap_or(0)),
                received: network_recorded
                    .then(|| row.network.unwrap_or_default().received_per_second),
                sent: network_recorded.then(|| row.network.unwrap_or_default().sent_per_second),
                disk_read: disk_recorded.then(|| row.disk.unwrap_or_default().read_per_second),
                disk_written: disk_recorded
                    .then(|| row.disk.unwrap_or_default().written_per_second),
                disk_waited: wait_recorded
                    .then(|| row.disk.and_then(|disk| disk.waited).unwrap_or(0.0)),
            })
            .collect(),
    }
}

/// Builds a Sample (Unix seconds taken, 0 if pre-epoch, is file evidence—graphs use line order).
/// Shared by the local recorder and Task Manager's remote (SSH) module so remote and local
/// histories match.
pub fn sample_of(
    machine: &Machine,
    processes: &[ProcessReading],
    recent_network: &[RecentNetworkProcess],
    network_recorded: bool,
    taken: u64,
) -> Sample {
    let machine_network = match (
        machine.network.received_per_second,
        machine.network.sent_per_second,
    ) {
        (Some(received_per_second), Some(sent_per_second)) => Some(ProcessNetwork {
            received_per_second,
            sent_per_second,
        }),
        _ => None,
    };
    Sample {
        taken,
        cpu: machine.cpu_load,
        memory: machine.memory.fraction(),
        gpu: machine.graphics.load,
        vram: (machine.graphics.memory.total > 0).then(|| machine.graphics.memory.fraction()),
        received: machine.network.received_per_second,
        sent: machine.network.sent_per_second,
        pressure: machine.io_pressure,
        disks: machine.disks.iter().map(DiskSample::from).collect(),
        processes: Some(process_history(
            processes,
            recent_network,
            machine.graphics.process_load,
            machine.graphics.process_memory,
            network_recorded,
            machine_network,
        )),
    }
}

pub fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Formats a log line as space-separated metrics ('-' for None, distinct from 0) + tab-separated
/// JSON attribution, ending with name:busy:read:written per disk (kernel disk names never contain
/// ':' or space).
pub fn write_sample(sample: &Sample) -> String {
    let mut line = sample.taken.to_string();
    line.push(' ');
    match sample.cpu {
        Some(load) => line.push_str(&format!("{load:.4}")),
        None => line.push('-'),
    }
    line.push_str(&format!(" {:.4}", sample.memory));
    for fraction in [sample.gpu, sample.vram] {
        line.push(' ');
        match fraction {
            Some(value) => line.push_str(&format!("{value:.4}")),
            None => line.push('-'),
        }
    }
    for rate in [sample.received, sample.sent] {
        line.push(' ');
        match rate {
            Some(value) => line.push_str(&value.to_string()),
            None => line.push('-'),
        }
    }
    line.push(' ');
    match sample.pressure {
        Some(value) => line.push_str(&format!("{value:.4}")),
        None => line.push('-'),
    }
    for disk in sample.disks.iter().take(disks::MAX_DISKS) {
        if !disks::valid_name(&disk.name) {
            continue;
        }
        line.push(' ');
        line.push_str(&disk.name);
        line.push(':');
        match disk.busy {
            Some(value) => line.push_str(&format!("{value:.4}")),
            None => line.push('-'),
        }
        for rate in [disk.read, disk.written] {
            line.push(':');
            match rate {
                Some(value) => line.push_str(&value.to_string()),
                None => line.push('-'),
            }
        }
    }
    if let Some(processes) = &sample.processes {
        if let Ok(json) = serde_json::to_string(&StoredProcessHistory::from(processes)) {
            if json.len() <= MAX_SAMPLE_BYTES.saturating_sub(line.len() + 2) {
                line.push('\t');
                line.push_str(&json);
            }
        }
    }
    line.push('\n');
    line
}

/// One line of the log, or nothing when it is not one. A line that cannot be
/// read is left out rather than guessed at: the graph is then shorter by a
/// column, which is what a reading nobody has is.
pub fn parse_sample(line: &str) -> Option<Sample> {
    let (figures, stored) = line
        .split_once('\t')
        .map_or((line, None), |(figures, stored)| (figures, Some(stored)));
    let mut fields = figures.split_ascii_whitespace();
    let taken = fields.next()?.parse::<u64>().ok()?;
    let cpu = match fields.next()? {
        "-" => None,
        load => Some(fraction(load)?),
    };
    let memory = fraction(fields.next()?)?;
    let optional_fraction = |field: &str| match field {
        "-" => Some(None),
        value => fraction(value).map(Some),
    };
    let optional_rate = |field: &str| match field {
        "-" => Some(None),
        value => value.parse::<u64>().ok().map(Some),
    };
    let gpu = optional_fraction(fields.next()?)?;
    let vram = optional_fraction(fields.next()?)?;
    let received = optional_rate(fields.next()?)?;
    let sent = optional_rate(fields.next()?)?;
    let pressure = optional_fraction(fields.next()?)?;
    let mut disks = Vec::new();
    for token in fields {
        if disks.len() == disks::MAX_DISKS {
            return None;
        }
        let mut parts = token.split(':');
        let name = parts.next()?;
        if !disks::valid_name(name) || disks.iter().any(|disk: &DiskSample| disk.name == name) {
            return None;
        }
        let busy = optional_fraction(parts.next()?)?;
        let read = optional_rate(parts.next()?)?;
        let written = optional_rate(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        disks.push(DiskSample {
            name: name.to_owned(),
            busy,
            read,
            written,
        });
    }
    let processes = stored
        .filter(|stored| stored.len() <= MAX_SAMPLE_BYTES)
        .and_then(|stored| serde_json::from_str::<StoredProcessHistory>(stored).ok())
        .map(ProcessHistory::from)
        .filter(ProcessHistory::plausible);
    Some(Sample {
        taken,
        cpu,
        memory,
        gpu,
        vram,
        received,
        sent,
        pressure,
        disks,
        processes,
    })
}

/// One written share of something, which is a number between nothing and all
/// of it and nothing else.
pub fn fraction(field: &str) -> Option<f64> {
    field
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && (0.0..=1.0).contains(value))
}

/// Append-only history log (newest last), rewritten in full from memory once line count reaches 2x
/// retained capacity to avoid rewriting ~3 hours of data every second; readable by its owner alone.
pub struct HistoryLog {
    path: PathBuf,
    /// What the graphs would be drawn from right now, newest last. This is the
    /// truth the log is written from, so a compaction is a write of what is
    /// held here rather than a read of what was written before.
    samples: VecDeque<Sample>,
    lines: usize,
    /// Whether this writer has started a fresh log; earlier runs are separated by unknown downtime
    /// and must not be spliced into one continuous curve.
    started: bool,
}

impl HistoryLog {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            samples: VecDeque::new(),
            lines: 0,
            started: false,
        }
    }

    pub fn push(&mut self, sample: Sample) {
        while self.samples.len() >= RETAINED_SAMPLES {
            self.samples.pop_front();
        }
        let line = write_sample(&sample);
        self.samples.push_back(sample);
        if !self.started || self.lines >= COMPACT_AT_LINES {
            self.started = self.rewrite();
            return;
        }
        let appended = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)
            .and_then(|mut file| file.write_all(line.as_bytes()));
        match appended {
            Ok(()) => self.lines += 1,
            // Whatever went wrong with the file, the writer is still holding
            // every sample: writing the whole history out again is both the
            // repair and the next line.
            Err(_) => self.started = self.rewrite(),
        }
    }

    /// Write the whole history from what is held, replacing whatever was
    /// there. Answers whether it worked, which is also whether this writer
    /// has a log of its own yet.
    fn rewrite(&mut self) -> bool {
        let mut text = String::new();
        for sample in &self.samples {
            text.push_str(&write_sample(sample));
        }
        let written = seeddesk_atomic_file::Replacing::create(&self.path).and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.commit_with_permissions(Permissions::from_mode(0o600))
        });
        if written.is_err() {
            return false;
        }
        self.lines = self.samples.len();
        true
    }
}
