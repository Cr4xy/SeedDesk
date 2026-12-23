//! What the machine says it is doing, read out of `/proc` and `/sys`.
//!
//! Everything here is split in two on purpose. The parsers take the text a
//! kernel file holds and answer a value, so a test can hand them the exact
//! `/proc/stat` of a machine that does not exist. The monitors do the reading,
//! and each reads from a root it is told rather than from `/proc` by name, so
//! a test can build a whole fake machine out of ordinary files and watch two
//! readings of it produce a processor load.
//!
//! There are two monitors because there are two kinds of reading, and two
//! processes take them:
//!
//! - [`MachineMonitor`] reads the machine as a whole — the processors, the
//!   memory, how long it has been up. That is a measurement with a past, so it
//!   is taken once a second by the background recorder in Task Manager's `record` module,
//!   whether or not a window is open, and a window is shown the [`Machine`] it
//!   published.
//! - [`Monitor`] reads the process table for both the live window and the
//!   independent background recorder in Task Manager's `record` module. The recorder keeps
//!   bounded display names and PIDs of selected resource contributors with
//!   graph samples in its owner-only history. Full command lines and accounts
//!   remain in the live table and are not serialized into that history.
//!
//! Four things a process table needs are not in `/proc` as numbers at all:
//!
//! - **A processor load is a change, not a reading.** `/proc/<pid>/stat`
//!   counts the ticks a process has ever spent running. What a task manager
//!   shows is how many of those it spent since the last reading, against how
//!   many the whole machine spent in the same interval — which is why the
//!   column adds up to one hundred percent across every process rather than to
//!   one hundred per core.
//! - **How many ticks the machine had to give in that interval** is the
//!   interval itself on the clock, times one processor's hundred ticks a
//!   second, times the processors there are. The whole-machine counters in
//!   `/proc/stat` state the same thing, and they are deliberately not read by
//!   this monitor: only that file's fixed boot timestamp is. The counters
//!   belong to the whole-machine measurement, while both the live window and
//!   the background recorder use this monitor to measure processes.
//! - **A process that just started has no earlier reading.** Its start time
//!   against the machine's uptime at the previous reading says whether every
//!   tick it has spent was spent since then, which is what keeps a compiler
//!   that lives for half a second from looking idle.
//! - **A launch time has two halves.** A process states its start as ticks
//!   since boot, while `/proc/stat` states when that boot happened on the wall
//!   clock. The monitor joins those once and keeps the kernel tick for sorting.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::disks::{self, Disk, DiskMonitor};
use crate::files::Files;
use crate::storage::{self, SolidStateDrive};

/// The unit `/proc` counts processor time in. Linux states these times in
/// `USER_HZ`, which is one hundredth of a second on every architecture the
/// kernel reports through this interface, whatever its own tick rate is.
pub const TICKS_PER_SECOND: u64 = 100;

/// The page size to assume of another machine until it has stated its own.
pub const DEFAULT_PAGE_SIZE: u64 = 4096;

/// `PF_KTHREAD` in the flags `/proc/<pid>/stat` states: a thread of the
/// kernel's own, which no program was ever started in.
const KERNEL_THREAD_FLAG: u64 = 0x0020_0000;

/// The longest command line this window will hold on to. A command line is
/// shown on one line and has an ellipsis put in it long before this, and a
/// process may set its own to a megabyte of anything.
const MAX_COMMAND_BYTES: usize = 512;

/// How much of `/proc/<pid>/cmdline` is read at all: comfortably above the
/// [`MAX_COMMAND_BYTES`] shown, so nothing visible is lost, while a command
/// line another account set to megabytes costs this reading nothing extra.
const MAX_CMDLINE_READ_BYTES: usize = 4096;

/// The longest process name kept: the longest file name Linux allows, which
/// is the longest name a program can be started from.
const MAX_PROCESS_NAME_BYTES: usize = 255;

/// The most processors this window will keep a meter for. Far above any machine
/// SeedDesk runs on, and a stop for a `/proc/stat` that names an absurd one.
const MAX_PROCESSORS: usize = 1024;

/// More adapters or interfaces than a Task Manager could usefully distinguish
/// are almost certainly a synthetic tree. These bounds also keep a damaged
/// kernel view from making a published measurement grow without limit.
const MAX_GRAPHICS_ADAPTERS: u32 = 64;
const MAX_NETWORK_INTERFACES: usize = 1024;
const MAX_GRAPHICS_NAME_BYTES: usize = 128;
const MAX_APPLICATION_NETWORK_GROUPS: usize = 4096;
const MAX_APPLICATION_NETWORK_DOCUMENT_BYTES: u64 = 1024 * 1024;
const APPLICATION_NETWORK_SCHEMA: u32 = 2;
const APPLICATION_NETWORK_ENV: &str = "SEEDDESK_APPLICATION_NETWORK_ACCOUNTING";
const PROCESS_IO_ENV: &str = "SEEDDESK_PROCESS_IO_ACCOUNTING";
const PROCESS_IO_SCHEMA: u32 = 1;
const MAX_PROCESS_IO_ENTRIES: usize = 16_384;
const MAX_PROCESS_IO_DOCUMENT_BYTES: u64 = 8 * 1024 * 1024;
const CONTROL_GROUP_ROOT: &str = "/sys/fs/cgroup";
const NETWORK_IDENTITY_RETENTION: Duration = Duration::from_secs(60);
/// Five known-idle readings are enough to reject a phantom or unused adapter,
/// while eight readings keep a short burst relevant through a momentary lull.
const GRAPHICS_IDLE_SAMPLES: usize = 5;
const GRAPHICS_ACTIVITY_SAMPLES: usize = 8;

/// Cumulative CPU time counters since boot (busy and total); meaningful only as deltas between two
/// readings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuTicks {
    pub busy: u64,
    pub total: u64,
}

impl CpuTicks {
    /// Returns None (not 0.0, which means idle) on uncomparable readings or backward counters (e.g.
    /// an offlined CPU). Rounded to 4 decimals because USER_HZ is 100 Hz, graphs are pixel-aligned,
    /// and extra precision bloats the published document.
    pub fn load_since(self, earlier: Self) -> Option<f64> {
        let elapsed = self.total.checked_sub(earlier.total)?;
        let busy = self.busy.checked_sub(earlier.busy)?;
        (elapsed > 0).then(|| {
            let load = (busy as f64 / elapsed as f64).clamp(0.0, 1.0);
            (load * 10_000.0).round() / 10_000.0
        })
    }
}

/// Only sum the first 8 columns; guest and guest_nice are already included in user and nice.
fn parse_cpu_line(fields: &str) -> CpuTicks {
    let mut total = 0_u64;
    let mut idle = 0_u64;
    for (index, field) in fields.split_ascii_whitespace().take(8).enumerate() {
        let value = field.parse::<u64>().unwrap_or(0);
        total = total.saturating_add(value);
        if index == 3 || index == 4 {
            idle = idle.saturating_add(value);
        }
    }
    CpuTicks {
        busy: total.saturating_sub(idle),
        total,
    }
}

/// What `/proc/stat` says about the processors and the run queue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Processors {
    /// Every processor added together, which is the line without a number.
    pub all: CpuTicks,
    /// Counters keyed by the online processor number.
    pub cores: BTreeMap<usize, CpuTicks>,
    /// How many tasks were runnable when the file was read.
    pub running: u64,
}

pub fn parse_stat(text: &str) -> Option<Processors> {
    let mut processors = Processors::default();
    for line in text.lines() {
        let Some((name, rest)) = line.split_once(' ') else {
            continue;
        };
        if name == "cpu" {
            processors.all = parse_cpu_line(rest);
        } else if let Some(number) = name.strip_prefix("cpu") {
            let index = number
                .parse::<usize>()
                .ok()
                .filter(|index| *index < MAX_PROCESSORS)?;
            if processors
                .cores
                .insert(index, parse_cpu_line(rest))
                .is_some()
            {
                return None;
            }
        } else if name == "procs_running" {
            processors.running = rest.trim().parse().unwrap_or(0);
        }
    }
    Some(processors)
}

/// When the machine booted, as whole seconds since the Unix epoch.
pub fn parse_boot_time(text: &str) -> Option<i64> {
    text.lines().find_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        if fields.next()? != "btime" {
            return None;
        }
        let seconds = fields.next()?.parse::<u64>().ok()?;
        i64::try_from(seconds).ok()
    })
}

/// What `/proc/meminfo` says, in bytes.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Memory {
    pub total: u64,
    /// What can be given out without pushing anything to swap, which is the
    /// only one of these numbers that answers "how much is left".
    pub available: u64,
    pub free: u64,
    pub buffers: u64,
    /// Cache the kernel can give back. Shared memory and files in memory are
    /// counted in the kernel's own figure but cannot be given back, so they
    /// are left out of this one and stay in [`Self::used`].
    pub cached: u64,
    pub swap_total: u64,
    pub swap_free: u64,
}

impl Memory {
    pub const fn used(self) -> u64 {
        self.total.saturating_sub(self.available)
    }

    pub fn fraction(self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        (self.used() as f64 / self.total as f64).clamp(0.0, 1.0)
    }

    pub const fn swap_used(self) -> u64 {
        self.swap_total.saturating_sub(self.swap_free)
    }
}

/// The kibibytes one `/proc/meminfo` line states.
fn meminfo_value(rest: &str) -> Option<u64> {
    rest.split_ascii_whitespace()
        .next()
        .and_then(|value| value.parse::<u64>().ok())
        .map(|value| value.saturating_mul(1024))
}

pub fn parse_meminfo(text: &str) -> Memory {
    let mut memory = Memory::default();
    let mut reclaimable = 0;
    let mut shared = 0;
    let mut available = None;
    for line in text.lines() {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let parsed = meminfo_value(rest);
        let value = parsed.unwrap_or(0);
        match name {
            "MemTotal" => memory.total = value,
            "MemFree" => memory.free = value,
            "MemAvailable" => available = parsed,
            "Buffers" => memory.buffers = value,
            "Cached" => memory.cached = value,
            // The kernel's reclaimable slab is cache too, and a machine with a
            // large one looks like it has lost memory without it.
            "SReclaimable" => reclaimable = value,
            "Shmem" => shared = value,
            "SwapTotal" => memory.swap_total = value,
            "SwapFree" => memory.swap_free = value,
            _ => {}
        }
    }
    memory.cached = memory
        .cached
        .saturating_sub(shared)
        .saturating_add(reclaimable);
    // A kernel too old to state MemAvailable still has to answer how much is
    // left, and free plus cache is the estimate that predates it.
    memory.available = available.unwrap_or_else(|| {
        memory
            .free
            .saturating_add(memory.buffers)
            .saturating_add(memory.cached)
            .min(memory.total)
    });
    memory
}

pub fn parse_uptime(text: &str) -> u64 {
    parse_uptime_ticks(text).map_or(0, |ticks| ticks / TICKS_PER_SECOND)
}

/// How long the machine has been up in the ticks a process's start time is
/// stated in, read digit by digit so no tick is lost to rounding.
fn parse_uptime_ticks(text: &str) -> Option<u64> {
    let stated = text.split_ascii_whitespace().next()?;
    let (seconds, fraction) = stated.split_once('.').unwrap_or((stated, ""));
    let hundredths = fraction
        .bytes()
        .chain(*b"00")
        .take(2)
        .try_fold(0_u64, |ticks, digit| {
            digit
                .is_ascii_digit()
                .then(|| ticks * 10 + u64::from(digit - b'0'))
        })?;
    seconds
        .parse::<u64>()
        .ok()?
        .checked_mul(TICKS_PER_SECOND)?
        .checked_add(hundredths)
}

pub fn parse_loadavg(text: &str) -> [f64; 3] {
    let mut load = [0.0; 3];
    for (slot, field) in load.iter_mut().zip(text.split_ascii_whitespace()) {
        *slot = field
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0);
    }
    load
}

/// Dedicated graphics memory, in bytes.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphicsMemory {
    pub total: u64,
    pub used: u64,
}

impl GraphicsMemory {
    pub fn fraction(self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        (self.used as f64 / self.total as f64).clamp(0.0, 1.0)
    }
}

/// Selected graphics adapter, chosen independently of vendor or card number: recent activity wins
/// (cards idle for consecutive readings yield to viable alternatives), then connected outputs,
/// firmware preferred-display flag, and dedicated VRAM. Optional driver management data maps by PCI
/// address.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Graphics {
    pub adapters: u32,
    pub name: Option<String>,
    pub load: Option<f64>,
    pub memory: GraphicsMemory,
    /// Whether this adapter can attribute the corresponding measurement to
    /// processes. These are capabilities, not claims that a process was busy.
    pub process_load: bool,
    pub process_memory: bool,
}

impl Graphics {
    fn plausible(&self) -> bool {
        self.adapters <= MAX_GRAPHICS_ADAPTERS
            && self.name.as_ref().is_none_or(|name| {
                !name.is_empty()
                    && name.len() <= MAX_GRAPHICS_NAME_BYTES
                    && !name.chars().any(char::is_control)
            })
            && self
                .load
                .is_none_or(|load| load.is_finite() && (0.0..=1.0).contains(&load))
            && self.memory.used <= self.memory.total
            && (self.memory.total > 0 || self.memory == GraphicsMemory::default())
            && (self.adapters > 0
                || (self.name.is_none()
                    && self.load.is_none()
                    && self.memory == GraphicsMemory::default()
                    && !self.process_load
                    && !self.process_memory))
    }
}

/// Per-process values for the selected adapter. This never enters the machine
/// document: only the bounded historical process suffix may retain it.
#[derive(Clone, Debug, Default)]
pub struct GraphicsProcesses {
    loads: Option<HashMap<i32, f64>>,
    memory: Option<HashMap<i32, u64>>,
}

impl GraphicsProcesses {
    fn from_provider(reading: &task_manager_gpu_probe::Reading) -> Self {
        let loads = reading.process_load.as_ref().map(|loads| {
            loads
                .iter()
                .filter_map(|process| {
                    let pid = i32::try_from(process.pid).ok().filter(|pid| *pid > 0)?;
                    process
                        .load
                        .is_finite()
                        .then_some((pid, process.load.clamp(0.0, 1.0)))
                })
                .collect()
        });
        let memory = reading.process_memory.as_ref().map(|memory| {
            memory
                .iter()
                .filter_map(|process| {
                    let pid = i32::try_from(process.pid).ok().filter(|pid| *pid > 0)?;
                    Some((pid, process.bytes))
                })
                .collect()
        });
        Self { loads, memory }
    }

    fn load(&self, pid: i32) -> Option<f64> {
        self.loads
            .as_ref()
            .map(|loads| loads.get(&pid).copied().unwrap_or(0.0))
    }

    fn memory(&self, pid: i32) -> Option<u64> {
        self.memory
            .as_ref()
            .map(|memory| memory.get(&pid).copied().unwrap_or(0))
    }
}

fn read_counter(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse::<u64>().ok()
}

/// Whether one `/sys/class/drm` entry is an adapter rather than one of that
/// adapter's connectors (`card0-DP-1`, for example).
fn is_drm_card(name: &str) -> bool {
    name.strip_prefix("card").is_some_and(|number| {
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
    })
}

#[derive(Clone, Debug, Default)]
struct AdapterActivity {
    samples: VecDeque<Option<u16>>,
}

impl AdapterActivity {
    fn observe(&mut self, load: Option<f64>) {
        while self.samples.len() >= GRAPHICS_ACTIVITY_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(
            load.map(|load| (load.clamp(0.0, 1.0) * 1000.0).round().clamp(0.0, 1000.0) as u16),
        );
    }

    fn peak(&self) -> u16 {
        self.samples.iter().flatten().copied().max().unwrap_or(0)
    }

    fn persistently_idle(&self) -> bool {
        self.samples.len() >= GRAPHICS_IDLE_SAMPLES
            && self
                .samples
                .iter()
                .rev()
                .take(GRAPHICS_IDLE_SAMPLES)
                .all(|sample| *sample == Some(0))
    }
}

#[derive(Debug)]
struct Adapter {
    order: usize,
    key: String,
    name: Option<String>,
    connected_outputs: u32,
    boot_vga: bool,
    load: Option<f64>,
    memory: GraphicsMemory,
    processes: GraphicsProcesses,
}

impl Adapter {
    fn score(&self, activity: &AdapterActivity) -> (u16, u32, bool, u64, bool, Reverse<usize>) {
        (
            activity.peak(),
            self.connected_outputs,
            self.boot_vga,
            self.memory.total,
            self.load.is_some(),
            Reverse(self.order),
        )
    }
}

struct GraphicsMonitor {
    provider: Option<task_manager_gpu_probe::Probe>,
    cards: KnownCards,
    activity: HashMap<String, AdapterActivity>,
    processes: GraphicsProcesses,
}

impl GraphicsMonitor {
    fn new() -> Self {
        Self {
            provider: task_manager_gpu_probe::Probe::new(),
            cards: KnownCards::default(),
            activity: HashMap::new(),
            processes: GraphicsProcesses::default(),
        }
    }

    fn without_provider() -> Self {
        Self {
            provider: None,
            cards: KnownCards::default(),
            activity: HashMap::new(),
            processes: GraphicsProcesses::default(),
        }
    }

    fn refresh(&mut self, sys_root: &Path) -> Graphics {
        let mut adapters = read_adapters(sys_root, &mut self.cards, self.provider.as_mut());
        let adapters_count = u32::try_from(adapters.len()).unwrap_or(MAX_GRAPHICS_ADAPTERS);
        let keys = adapters
            .iter()
            .map(|adapter| adapter.key.clone())
            .collect::<Vec<_>>();
        self.activity.retain(|key, _| keys.contains(key));
        for adapter in &adapters {
            self.activity
                .entry(adapter.key.clone())
                .or_default()
                .observe(adapter.load);
        }

        let has_viable = adapters.iter().any(|adapter| {
            !self
                .activity
                .get(&adapter.key)
                .is_some_and(AdapterActivity::persistently_idle)
        });
        let selected = adapters
            .drain(..)
            .filter(|adapter| {
                !has_viable
                    || !self
                        .activity
                        .get(&adapter.key)
                        .is_some_and(AdapterActivity::persistently_idle)
            })
            .max_by_key(|adapter| {
                adapter.score(
                    self.activity
                        .get(&adapter.key)
                        .unwrap_or(&AdapterActivity::default()),
                )
            });
        let Some(selected) = selected else {
            self.processes = GraphicsProcesses::default();
            return Graphics {
                adapters: adapters_count,
                ..Graphics::default()
            };
        };
        let process_load = selected.processes.loads.is_some();
        let process_memory = selected.processes.memory.is_some();
        self.processes = selected.processes;
        Graphics {
            adapters: adapters_count,
            name: selected.name,
            load: selected.load,
            memory: selected.memory,
            process_load,
            process_memory,
        }
    }
}

/// What sysfs says of one card for as long as it is there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Card {
    slot: Option<String>,
    boot_vga: bool,
    /// Whether the management library may know the card. Every card it cannot
    /// know is one it is not asked about each second.
    managed: bool,
}

/// The cards below `/sys/class/drm`, and what sysfs said of each, until a card
/// comes or goes.
#[derive(Default)]
struct KnownCards {
    names: Vec<String>,
    said: HashMap<String, Card>,
}

impl KnownCards {
    fn card(&mut self, name: &str, device: &Path) -> Card {
        if let Some(said) = self.said.get(name) {
            return said.clone();
        }
        let uevent = fs::read_to_string(device.join("uevent")).ok();
        let card = Card {
            slot: uevent.as_deref().and_then(pci_slot),
            boot_vga: read_counter(&device.join("boot_vga")) == Some(1),
            managed: uevent
                .as_deref()
                .is_some_and(task_manager_gpu_probe::may_manage),
        };
        if uevent.is_some() {
            self.said.insert(name.to_owned(), card.clone());
        }
        card
    }
}

fn read_adapters(
    sys_root: &Path,
    known: &mut KnownCards,
    mut provider: Option<&mut task_manager_gpu_probe::Probe>,
) -> Vec<Adapter> {
    let root = sys_root.join("class/drm");
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    // The cards and their connectors stand side by side in this one list.
    let entries = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect::<Vec<_>>();
    let mut cards = entries
        .iter()
        .filter(|name| is_drm_card(name))
        .cloned()
        .collect::<Vec<_>>();
    cards.sort();
    cards.truncate(usize::try_from(MAX_GRAPHICS_ADAPTERS).unwrap_or(usize::MAX));
    if known.names != cards {
        known.said.clear();
        known.names.clone_from(&cards);
    }

    cards
        .into_iter()
        .enumerate()
        .map(|(order, card)| {
            let device = root.join(&card).join("device");
            let Card {
                slot,
                boot_vga,
                managed: may_be_managed,
            } = known.card(&card, &device);
            let sysfs_load = read_counter(&device.join("gpu_busy_percent"))
                .filter(|load| *load <= 100)
                .map(|load| load as f64 / 100.0);
            let sysfs_memory = read_counter(&device.join("mem_info_vram_total"))
                .filter(|total| *total > 0)
                .zip(read_counter(&device.join("mem_info_vram_used")))
                .map(|(total, used)| GraphicsMemory {
                    total,
                    used: used.min(total),
                })
                .unwrap_or_default();
            let managed = slot
                .as_deref()
                .filter(|_| may_be_managed)
                .and_then(|slot| provider.as_deref_mut()?.read(slot));
            let load = managed
                .as_ref()
                .and_then(|reading| reading.load)
                .or(sysfs_load);
            let memory = managed
                .as_ref()
                .and_then(|reading| reading.memory)
                .map(|memory| GraphicsMemory {
                    total: memory.total,
                    used: memory.used.min(memory.total),
                })
                .unwrap_or(sysfs_memory);
            Adapter {
                order,
                connected_outputs: connected_outputs(&root, &entries, &card),
                key: slot.unwrap_or(card),
                name: managed
                    .as_ref()
                    .and_then(|reading| reading.name.as_deref())
                    .and_then(bounded_graphics_name),
                boot_vga,
                load,
                memory,
                processes: managed
                    .as_ref()
                    .map(GraphicsProcesses::from_provider)
                    .unwrap_or_default(),
            }
        })
        .collect()
}

fn bounded_graphics_name(name: &str) -> Option<String> {
    let mut name = sanitize_line(name);
    name.truncate(floor_char_boundary(&name, MAX_GRAPHICS_NAME_BYTES));
    (!name.is_empty()).then_some(name)
}

fn pci_slot(uevent: &str) -> Option<String> {
    uevent.lines().find_map(|line| {
        line.strip_prefix("PCI_SLOT_NAME=")
            .filter(|slot| {
                !slot.is_empty()
                    && slot.len() <= 32
                    && slot
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit() || matches!(byte, b':' | b'.'))
            })
            .map(str::to_owned)
    })
}

/// How many of `card`'s connectors among the `entries` of `root` have a
/// display on them.
fn connected_outputs(root: &Path, entries: &[String], card: &str) -> u32 {
    entries
        .iter()
        .filter(|name| {
            name.strip_prefix(card)
                .is_some_and(|connector| connector.starts_with('-'))
        })
        .take(256)
        .filter(|name| {
            fs::read_to_string(root.join(name).join("status"))
                .is_ok_and(|status| status.trim() == "connected")
        })
        .count()
        .try_into()
        .unwrap_or(u32::MAX)
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    /// Physical interfaces included in the aggregate. When sysfs cannot say
    /// which interfaces are physical, every non-loopback interface is used.
    pub interfaces: u32,
    pub received_per_second: Option<u64>,
    pub sent_per_second: Option<u64>,
}

impl Network {
    fn plausible(self) -> bool {
        usize::try_from(self.interfaces).is_ok_and(|count| count <= MAX_NETWORK_INTERFACES)
            && (self.interfaces > 0
                || (self.received_per_second.is_none() && self.sent_per_second.is_none()))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NetworkCounters {
    received: u64,
    sent: u64,
}

/// The byte counters from `/proc/net/dev`, by interface.
fn parse_network_devices(text: &str) -> HashMap<String, NetworkCounters> {
    let mut counters = HashMap::new();
    for line in text.lines().skip(2).take(MAX_NETWORK_INTERFACES) {
        let Some((name, figures)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() || name == "lo" || name.len() > 64 || name.chars().any(char::is_control)
        {
            continue;
        }
        let mut fields = figures.split_ascii_whitespace();
        let Some(received) = fields.next().and_then(|field| field.parse::<u64>().ok()) else {
            continue;
        };
        let sent = fields.nth(7).and_then(|field| field.parse::<u64>().ok());
        if let Some(sent) = sent {
            counters.insert(name.to_owned(), NetworkCounters { received, sent });
        }
    }
    counters
}

/// Prefer interfaces with a sysfs device link to avoid double-counting bridges/VPNs; fall back to
/// all non-loopback in containers.
fn measured_network_devices(
    files: &Files,
    sys_root: &Path,
    mut counters: HashMap<String, NetworkCounters>,
) -> HashMap<String, NetworkCounters> {
    let physical = counters
        .keys()
        .filter(|name| files.exists(&sys_root.join("class/net").join(name).join("device")))
        .cloned()
        .collect::<Vec<_>>();
    if !physical.is_empty() {
        counters.retain(|name, _| physical.contains(name));
    }
    counters
}

pub fn per_second(bytes: u64, elapsed: Duration) -> Option<u64> {
    let nanos = elapsed.as_nanos();
    if nanos == 0 {
        return None;
    }
    let rate = u128::from(bytes)
        .saturating_mul(1_000_000_000)
        .saturating_add(nanos / 2)
        / nanos;
    Some(u64::try_from(rate).unwrap_or(u64::MAX))
}

fn network_since(
    current: &HashMap<String, NetworkCounters>,
    previous: Option<&HashMap<String, NetworkCounters>>,
    elapsed: Duration,
) -> Network {
    let change = |counter: fn(NetworkCounters) -> u64| {
        let previous = previous?;
        if previous.len() != current.len() || current.is_empty() {
            return None;
        }
        current.iter().try_fold(0_u64, |total, (name, current)| {
            let previous = previous.get(name)?;
            counter(*current)
                .checked_sub(counter(*previous))
                .map(|change| total.saturating_add(change))
        })
    };
    let received = change(|counters| counters.received);
    let sent = change(|counters| counters.sent);
    Network {
        interfaces: u32::try_from(current.len()).unwrap_or(u32::MAX),
        received_per_second: received.and_then(|received| per_second(received, elapsed)),
        sent_per_second: sent.and_then(|sent| per_second(sent, elapsed)),
    }
}

/// What a process is doing, as `/proc/<pid>/stat` states it in one letter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Running,
    Sleeping,
    /// Waiting for something that cannot be interrupted, which is almost always
    /// a disk.
    Waiting,
    Idle,
    Stopped,
    Traced,
    Zombie,
    Dead,
    #[default]
    Unknown,
}

impl State {
    pub const fn from_letter(letter: char) -> Self {
        match letter {
            'R' => Self::Running,
            'S' => Self::Sleeping,
            'D' => Self::Waiting,
            'I' => Self::Idle,
            'T' => Self::Stopped,
            't' => Self::Traced,
            'Z' => Self::Zombie,
            'X' | 'x' => Self::Dead,
            _ => Self::Unknown,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Sleeping => "Sleeping",
            Self::Waiting => "Waiting",
            Self::Idle => "Idle",
            Self::Stopped => "Stopped",
            Self::Traced => "Traced",
            Self::Zombie => "Zombie",
            Self::Dead => "Dead",
            Self::Unknown => "Unknown",
        }
    }
}

/// The fields of `/proc/<pid>/stat` this window reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatFields {
    /// The name the kernel holds, cut to fifteen characters.
    pub comm: String,
    pub state: State,
    pub parent: i32,
    /// Whether this is one of the kernel's own threads. One that has ended
    /// says nothing about itself any more and is not counted as one.
    pub kernel_thread: bool,
    /// User and system time added together, in `USER_HZ` ticks.
    pub cpu_ticks: u64,
    /// The scheduling niceness from -20 (favoured) to 19 (deferred).
    pub nice: i32,
    /// When the process started, in ticks since the machine did. Two processes
    /// that took the same number is what tells a reused PID apart from the one
    /// that had it before.
    pub start_ticks: u64,
    pub threads: u32,
    pub resident_pages: u64,
}

/// comm may contain spaces and ')', so parse fields after the last ')'.
pub fn parse_process_stat(text: &str) -> Option<StatFields> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close < open {
        return None;
    }
    let comm = sanitize_line(&text[open + 1..close]);
    let tail: Vec<&str> = text[close + 1..].split_ascii_whitespace().collect();
    // The tail starts at the third field of the line, so a field's documented
    // number is its index here plus three.
    let field = |number: usize| tail.get(number - 3).copied().unwrap_or_default();
    let number = |slot: usize| field(slot).parse::<u64>().unwrap_or(0);
    let state = field(3)
        .chars()
        .next()
        .map_or(State::Unknown, State::from_letter);
    Some(StatFields {
        comm,
        state,
        parent: field(4).parse::<i32>().unwrap_or(0),
        kernel_thread: number(9) & KERNEL_THREAD_FLAG != 0 && state != State::Zombie,
        cpu_ticks: number(14).saturating_add(number(15)),
        nice: field(19).parse::<i32>().unwrap_or(0),
        start_ticks: parse_process_start_ticks(text).unwrap_or(0),
        threads: u32::try_from(number(20)).unwrap_or(u32::MAX),
        resident_pages: number(24),
    })
}

/// Read the start time strictly when it authorizes a process operation. The
/// display parser tolerates missing fields; an identity check must not.
pub fn parse_process_start_ticks(text: &str) -> Option<u64> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close < open {
        return None;
    }
    // The tail starts at field 3; starttime is field 22.
    text[close + 1..]
        .split_ascii_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

/// Parses /proc/<pid>/cmdline (NUL-delimited bytes, empty for kernel threads and zombies), turning untrusted
/// process bytes into sanitized single-line text via lossy UTF-8 and control-character replacement.
pub fn parse_cmdline(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|argument| !argument.is_empty())
        .map(|argument| sanitize_line(&String::from_utf8_lossy(argument)))
        .collect()
}

/// Sanitizes untrusted text for single-line UI labels by replacing control characters (which could
/// spoof multiple lines) with spaces and collapsing runs.
pub fn sanitize_line(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_control() {
            if !clean.ends_with(' ') {
                clean.push(' ');
            }
        } else {
            clean.push(character);
        }
    }
    clean.trim().to_owned()
}

/// Chooses display name from kernel comm (15-char capped) and argv[0]: if they share a prefix,
/// picks the longer to recover truncated names (e.g. systemd-journald); if they disagree, trusts
/// comm so deliberate renames (e.g. browser content processes) win. A kernel thread is written in
/// brackets, as every other tool on the machine writes it; a program that has ended, or that
/// cleared its command line, has only its comm.
pub fn process_name(comm: &str, arguments: &[String], kernel_thread: bool) -> String {
    if kernel_thread {
        return format!("[{comm}]");
    }
    let Some(first) = arguments.first().filter(|argument| !argument.is_empty()) else {
        return comm.to_owned();
    };
    let base = first
        .rsplit('/')
        .next()
        .unwrap_or(first)
        .trim_end_matches(':');
    // A first argument is whatever the process put there, not necessarily a
    // file name, so it is held to the length a file name could have.
    let base = &base[..floor_char_boundary(base, MAX_PROCESS_NAME_BYTES)];
    if base.is_empty() {
        return comm.to_owned();
    }
    if base.starts_with(comm) || comm.starts_with(base) {
        base.to_owned()
    } else {
        comm.to_owned()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Process {
    pub pid: i32,
    pub parent: i32,
    pub name: String,
    /// The whole command line, or the process's name where it states none,
    /// which for a kernel thread is in brackets.
    pub command: String,
    pub kernel_thread: bool,
    pub state: State,
    pub cpu_ticks: u64,
    /// The kernel's scheduling niceness. Lower values receive more favourable
    /// scheduling; ordinary processes start at zero.
    pub nice: i32,
    pub start_ticks: u64,
    /// The wall-clock second in which this process started, or nothing when a
    /// synthetic or damaged `/proc` did not say when the machine booted.
    pub started_at: Option<i64>,
    pub threads: u32,
    pub memory: u64,
    pub user: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProcessReading {
    pub process: Process,
    /// The share of the whole machine's processor time this process took since
    /// the previous reading, or nothing when there was no previous reading of
    /// it to compare against.
    pub load: Option<f64>,
    /// The share of the selected graphics adapter's execution engine this
    /// process used, when that adapter exposes process accounting.
    pub gpu: Option<f64>,
    /// Dedicated graphics memory currently held by this process, when the
    /// selected adapter exposes process accounting.
    pub vram: Option<u64>,
    /// Cgroup throughput is placed on one representative row only so summing rows never
    /// double-counts.
    pub network: Option<ProcessNetwork>,
    /// The kernel identity of this process's unified cgroup. Kept only in
    /// memory; neither this id nor the cgroup path enters history. The window
    /// also groups processes into applications by it.
    pub network_cgroup: Option<u64>,
    /// Whether this process runs on cores SeedDesk dedicated to one program:
    /// it stands in one of the control groups SeedDesk makes for that, which
    /// the program and everything it started share.
    pub dedicated_cores: bool,
    /// How many whole cores that group has, where the machine says.
    pub dedicated_core_count: Option<u16>,
    /// What this process caused to be read from and written to storage, and
    /// how long its threads waited for it, as the broker counted it. Nothing
    /// when the broker supplied no two counter readings to compare.
    pub disk: Option<ProcessDisk>,
}

impl ProcessReading {
    /// The load as a number to sort and colour by. A process nothing is known
    /// about yet sorts as idle rather than ahead of everything.
    pub fn load_or_zero(&self) -> f64 {
        self.load.unwrap_or(0.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessNetwork {
    pub received_per_second: u64,
    pub sent_per_second: u64,
}

/// A workload that transferred bytes during the last interval and exited
/// before this process scan. The recorder may retain this last known bounded
/// identity for the sample; it is never inserted into the live process table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentNetworkProcess {
    pub pid: i32,
    pub name: String,
    pub start_ticks: u64,
    pub network: ProcessNetwork,
}

#[derive(Clone)]
struct NetworkGroupIdentity {
    pid: i32,
    name: String,
    start_ticks: u64,
    last_seen: Instant,
}

impl ProcessNetwork {
    pub fn total_per_second(self) -> u64 {
        self.received_per_second
            .saturating_add(self.sent_per_second)
    }
}

/// Per-process storage rates over the last interval. Writes are attributed when the process
/// produces the data rather than when a kernel writeback thread later flushes it to disk.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProcessDisk {
    pub read_per_second: u64,
    pub written_per_second: u64,
    /// Seconds its threads together waited for storage per second, or
    /// nothing while the kernel does not count waiting per process.
    pub waited: Option<f64>,
}

impl ProcessDisk {
    pub fn total_per_second(self) -> u64 {
        self.read_per_second.saturating_add(self.written_per_second)
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessIoSample {
    pid: i32,
    start_ticks: u64,
    read_bytes: u64,
    write_bytes: u64,
    cancelled_write_bytes: u64,
    blkio_delay_ticks: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessIoDocument {
    schema: u32,
    sampled_monotonic_ns: u64,
    available: bool,
    delay_accounting: bool,
    clock_ticks_per_second: u64,
    processes: Vec<ProcessIoSample>,
}

/// Per-process storage use for one interval, by pid and start time.
#[derive(Clone, Debug, Default)]
struct ProcessIoRates {
    /// Whether two readings bounded these rates; a process absent from them
    /// then used no storage in that interval.
    recorded: bool,
    waited: bool,
    processes: HashMap<(i32, u64), ProcessDisk>,
    /// How old the newest available census was when it was found too old to
    /// describe the present. Its rates are then nobody's.
    stale: Option<Duration>,
}

/// Max broker census age (5s): tolerates late publications on unaligned 1s broker/UI cadences
/// without treating a stalled census as current activity.
const PROCESS_IO_MAX_AGE_NS: u64 = 5_000_000_000;

/// `CLOCK_MONOTONIC`, the clock the broker stamps its census with.
fn monotonic_now_ns() -> u64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(now.tv_sec)
        .unwrap_or(0)
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::try_from(now.tv_nsec).unwrap_or(0))
}

/// The broker's per-process storage counters, read as a change since the
/// previous document it published.
struct ProcessIoMonitor {
    publication: Option<PathBuf>,
    previous: HashMap<(i32, u64), (u64, u64, u64)>,
    previous_sampled_monotonic_ns: Option<u64>,
    /// The rates of the newest interval. The broker and this window read once
    /// a second each, unaligned, so a second can find the same document
    /// again; it then still describes the latest interval.
    latest: ProcessIoRates,
}

impl ProcessIoMonitor {
    fn new(publication: Option<PathBuf>) -> Self {
        Self {
            publication,
            previous: HashMap::new(),
            previous_sampled_monotonic_ns: None,
            latest: ProcessIoRates::default(),
        }
    }

    fn refresh(&mut self) -> ProcessIoRates {
        let document = self.read();
        // The clock is read after the document, so however long reading it
        // took counts against its age.
        self.refresh_at(document, monotonic_now_ns())
    }

    fn forget(&mut self) {
        self.previous.clear();
        self.previous_sampled_monotonic_ns = None;
        self.latest = ProcessIoRates::default();
    }

    fn refresh_at(&mut self, document: Option<ProcessIoDocument>, now_ns: u64) -> ProcessIoRates {
        let Some(document) = document.filter(|document| document.available) else {
            self.forget();
            return ProcessIoRates::default();
        };
        // A census from the future is not one this clock can trust.
        let Some(age) = now_ns.checked_sub(document.sampled_monotonic_ns) else {
            self.forget();
            return ProcessIoRates::default();
        };
        // The census stopped being replaced: the broker stalled, or it could
        // neither publish a new census nor say that it had none. Its rates
        // belong to an interval long gone.
        if age > PROCESS_IO_MAX_AGE_NS {
            self.forget();
            return ProcessIoRates {
                stale: Some(Duration::from_nanos(age)),
                ..ProcessIoRates::default()
            };
        }
        if self.previous_sampled_monotonic_ns == Some(document.sampled_monotonic_ns) {
            return self.latest.clone();
        }
        // An earlier census than the last one, or one so long after it that
        // the counts between are an average over minutes nobody watched,
        // starts afresh: it is a baseline, and the next census has rates.
        if self.previous_sampled_monotonic_ns.is_some_and(|earlier| {
            document
                .sampled_monotonic_ns
                .checked_sub(earlier)
                .is_none_or(|elapsed| elapsed > PROCESS_IO_MAX_AGE_NS)
        }) {
            self.previous.clear();
            self.previous_sampled_monotonic_ns = None;
        }
        let elapsed = self
            .previous_sampled_monotonic_ns
            .and_then(|earlier| document.sampled_monotonic_ns.checked_sub(earlier))
            .filter(|elapsed| *elapsed > 0)
            .map(Duration::from_nanos);
        let ticks = document.clock_ticks_per_second.max(1) as f64;
        let mut processes = HashMap::with_capacity(document.processes.len());
        let mut current = HashMap::with_capacity(document.processes.len());
        for sample in &document.processes {
            let key = (sample.pid, sample.start_ticks);
            let written = sample
                .write_bytes
                .saturating_sub(sample.cancelled_write_bytes);
            current.insert(key, (sample.read_bytes, written, sample.blkio_delay_ticks));
            let Some(elapsed) = elapsed else {
                continue;
            };
            // A process the previous document did not list had used no
            // storage then, or did not exist yet: either way it started at
            // zero, so a short-lived writer is not lost between two readings.
            let (read, earlier_written, waited) =
                self.previous.get(&key).copied().unwrap_or_default();
            let rate = ProcessDisk {
                read_per_second: per_second(sample.read_bytes.saturating_sub(read), elapsed)
                    .unwrap_or(0),
                written_per_second: per_second(written.saturating_sub(earlier_written), elapsed)
                    .unwrap_or(0),
                waited: document.delay_accounting.then(|| {
                    sample.blkio_delay_ticks.saturating_sub(waited) as f64
                        / ticks
                        / elapsed.as_secs_f64()
                }),
            };
            if rate.total_per_second() > 0 || rate.waited.is_some_and(|waited| waited > 0.0) {
                processes.insert(key, rate);
            }
        }
        self.previous = current;
        self.previous_sampled_monotonic_ns = Some(document.sampled_monotonic_ns);
        self.latest = ProcessIoRates {
            recorded: elapsed.is_some(),
            waited: document.delay_accounting,
            processes,
            stale: None,
        };
        self.latest.clone()
    }

    fn read(&self) -> Option<ProcessIoDocument> {
        let path = self.publication.as_ref()?;
        let file = File::open(path).ok()?;
        if file.metadata().ok()?.len() > MAX_PROCESS_IO_DOCUMENT_BYTES {
            return None;
        }
        let mut contents = Vec::new();
        file.take(MAX_PROCESS_IO_DOCUMENT_BYTES.saturating_add(1))
            .read_to_end(&mut contents)
            .ok()?;
        if u64::try_from(contents.len()).ok()? > MAX_PROCESS_IO_DOCUMENT_BYTES {
            return None;
        }
        let document: ProcessIoDocument = serde_json::from_slice(&contents).ok()?;
        (document.schema == PROCESS_IO_SCHEMA
            && document.sampled_monotonic_ns > 0
            && document.processes.len() <= MAX_PROCESS_IO_ENTRIES
            && document.processes.iter().all(|sample| sample.pid > 0))
        .then_some(document)
    }
}

fn attribute_process_io(rows: &mut [ProcessReading], rates: &ProcessIoRates) {
    for row in rows {
        row.disk = rates.recorded.then(|| {
            rates
                .processes
                .get(&(row.process.pid, row.process.start_ticks))
                .copied()
                .unwrap_or(ProcessDisk {
                    waited: rates.waited.then_some(0.0),
                    ..ProcessDisk::default()
                })
        });
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplicationNetworkSample {
    cgroup_id: u64,
    leader_pid: Option<u32>,
    leader_start_ticks: Option<u64>,
    received_bytes: u64,
    sent_bytes: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum NetworkAccountingCoverage {
    Machine,
    SeeddeskApplications,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplicationNetworkDocument {
    schema: u32,
    sampled_monotonic_ns: u64,
    available: bool,
    coverage: NetworkAccountingCoverage,
    groups: Vec<ApplicationNetworkSample>,
    unassigned_received_bytes: u64,
    unassigned_sent_bytes: u64,
}

#[derive(Clone, Copy, Default)]
struct PreviousApplicationNetwork {
    received_bytes: u64,
    sent_bytes: u64,
}

#[derive(Default)]
struct ApplicationNetworkMonitor {
    publication: Option<PathBuf>,
    previous: HashMap<u64, PreviousApplicationNetwork>,
    previous_sampled_monotonic_ns: Option<u64>,
    previous_coverage: Option<NetworkAccountingCoverage>,
}

struct ApplicationNetworkRates {
    recorded: bool,
    groups: HashMap<u64, (ApplicationNetworkSample, Option<ProcessNetwork>)>,
}

impl ApplicationNetworkMonitor {
    fn new(publication: Option<PathBuf>) -> Self {
        Self {
            publication,
            ..Self::default()
        }
    }

    fn refresh(&mut self) -> ApplicationNetworkRates {
        let Some(document) = self.read() else {
            self.previous.clear();
            self.previous_sampled_monotonic_ns = None;
            self.previous_coverage = None;
            return ApplicationNetworkRates {
                recorded: false,
                groups: HashMap::new(),
            };
        };
        if !document.available {
            self.previous.clear();
            self.previous_sampled_monotonic_ns = None;
            self.previous_coverage = None;
            return ApplicationNetworkRates {
                recorded: false,
                groups: HashMap::new(),
            };
        }

        let earlier_time = (self.previous_coverage == Some(document.coverage))
            .then_some(self.previous_sampled_monotonic_ns)
            .flatten();
        if earlier_time == Some(document.sampled_monotonic_ns) {
            return ApplicationNetworkRates {
                recorded: false,
                groups: document
                    .groups
                    .into_iter()
                    .map(|sample| (sample.cgroup_id, (sample, None)))
                    .collect(),
            };
        }
        let elapsed = earlier_time
            .and_then(|earlier| document.sampled_monotonic_ns.checked_sub(earlier))
            .filter(|elapsed| *elapsed > 0)
            .map(Duration::from_nanos);
        let groups = document
            .groups
            .iter()
            .copied()
            .map(|sample| {
                let rate = (|| {
                    let elapsed = elapsed?;
                    let earlier = self
                        .previous
                        .get(&sample.cgroup_id)
                        .copied()
                        .unwrap_or_default();
                    Some(ProcessNetwork {
                        received_per_second: per_second(
                            sample.received_bytes.checked_sub(earlier.received_bytes)?,
                            elapsed,
                        )?,
                        sent_per_second: per_second(
                            sample.sent_bytes.checked_sub(earlier.sent_bytes)?,
                            elapsed,
                        )?,
                    })
                })();
                (sample.cgroup_id, (sample, rate))
            })
            .collect();
        self.previous = document
            .groups
            .iter()
            .map(|sample| {
                (
                    sample.cgroup_id,
                    PreviousApplicationNetwork {
                        received_bytes: sample.received_bytes,
                        sent_bytes: sample.sent_bytes,
                    },
                )
            })
            .collect();
        self.previous_sampled_monotonic_ns = Some(document.sampled_monotonic_ns);
        self.previous_coverage = Some(document.coverage);
        ApplicationNetworkRates {
            recorded: elapsed.is_some(),
            groups,
        }
    }

    fn read(&self) -> Option<ApplicationNetworkDocument> {
        let path = self.publication.as_ref()?;
        let file = File::open(path).ok()?;
        if file.metadata().ok()?.len() > MAX_APPLICATION_NETWORK_DOCUMENT_BYTES {
            return None;
        }
        let mut contents = Vec::new();
        file.take(MAX_APPLICATION_NETWORK_DOCUMENT_BYTES.saturating_add(1))
            .read_to_end(&mut contents)
            .ok()?;
        if u64::try_from(contents.len()).ok()? > MAX_APPLICATION_NETWORK_DOCUMENT_BYTES {
            return None;
        }
        let document: ApplicationNetworkDocument = serde_json::from_slice(&contents).ok()?;
        if document.schema != APPLICATION_NETWORK_SCHEMA
            || document.sampled_monotonic_ns == 0
            || document.groups.len() > MAX_APPLICATION_NETWORK_GROUPS
            || (document.coverage == NetworkAccountingCoverage::SeeddeskApplications
                && (document.unassigned_received_bytes != 0 || document.unassigned_sent_bytes != 0))
        {
            return None;
        }
        let mut cgroups = HashSet::new();
        document
            .groups
            .iter()
            .all(|sample| {
                let identity_valid = match document.coverage {
                    NetworkAccountingCoverage::Machine => {
                        sample.leader_pid.is_none() && sample.leader_start_ticks.is_none()
                    }
                    NetworkAccountingCoverage::SeeddeskApplications => {
                        sample.leader_pid.is_some_and(|pid| pid > 0)
                            && sample.leader_start_ticks.is_some()
                    }
                };
                sample.cgroup_id > 0 && identity_valid && cgroups.insert(sample.cgroup_id)
            })
            .then_some(document)
    }
}

fn unified_control_group_path(membership: &str) -> Option<&Path> {
    let path = membership
        .lines()
        .find_map(|line| line.strip_prefix("0::"))?
        .trim();
    let relative = Path::new(path).strip_prefix("/").ok()?;
    if relative
        .components()
        .any(|component| !matches!(component, std::path::Component::Normal(_)))
        && !relative.as_os_str().is_empty()
    {
        return None;
    }
    Some(relative)
}

const PROCESSOR_ROOT: &str = "/sys/devices/system/cpu";

/// Must match DEDICATED_CORES_GROUP_PREFIX in SeedDesk's src/dedicated_cores.rs.
const DEDICATED_CORES_GROUP_PREFIX: &str = "seeddesk-dedicated-cores-";

/// The group of dedicated cores a process whose `/proc/<pid>/cgroup` reads
/// `membership` stands in, which is always a direct child of the hierarchy's
/// root.
fn dedicated_cores_group(membership: &str) -> Option<&str> {
    unified_control_group_path(membership)
        .and_then(|path| path.components().next())
        .and_then(|first| first.as_os_str().to_str())
        .filter(|first| first.starts_with(DEDICATED_CORES_GROUP_PREFIX))
}

/// The processors a kernel list such as `2-3,10` names, or nothing for one
/// that is not such a list.
fn parse_processor_list(list: &str) -> Option<Vec<u32>> {
    /// More than any machine has, and a stop for a range that is nonsense.
    const MOST: usize = 4096;
    let mut processors = Vec::new();
    for part in list.trim().split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let (first, last) = (first.parse::<u32>().ok()?, last.parse::<u32>().ok()?);
        if last < first || (last - first) as usize >= MOST || processors.len() >= MOST {
            return None;
        }
        processors.extend(first..=last);
    }
    Some(processors)
}

fn control_group_id(root: &Path, relative: &Path) -> Option<u64> {
    fs::metadata(root.join(relative))
        .ok()
        .map(|metadata| metadata.ino())
        .filter(|cgroup_id| *cgroup_id > 0)
}

#[cfg(test)]
fn unified_control_group_id(root: &Path, membership: &str) -> Option<u64> {
    control_group_id(root, unified_control_group_path(membership)?)
}

fn cached_unified_control_group_id(
    root: &Path,
    membership: &str,
    cache: &mut HashMap<PathBuf, Option<u64>>,
) -> Option<u64> {
    let relative = unified_control_group_path(membership)?;
    if let Some(cgroup_id) = cache.get(relative) {
        return *cgroup_id;
    }
    let cgroup_id = control_group_id(root, relative);
    cache.insert(relative.to_owned(), cgroup_id);
    cgroup_id
}

fn attribute_application_network(
    rows: &mut [ProcessReading],
    rates: &ApplicationNetworkRates,
    identities: &mut HashMap<u64, NetworkGroupIdentity>,
    now: Instant,
) -> Vec<RecentNetworkProcess> {
    let mut representatives = HashMap::new();
    for (index, row) in rows.iter().enumerate() {
        let Some(cgroup_id) = row.network_cgroup else {
            continue;
        };
        let Some((identity, _)) = rates.groups.get(&cgroup_id) else {
            continue;
        };
        let exact_leader = identity.leader_pid.is_some_and(|leader| {
            u32::try_from(row.process.pid) == Ok(leader)
                && identity
                    .leader_start_ticks
                    .is_some_and(|started| started == 0 || row.process.start_ticks == started)
        });
        let priority = (
            row.process.memory,
            exact_leader,
            Reverse(row.process.start_ticks),
            Reverse(row.process.pid),
        );
        if representatives
            .get(&cgroup_id)
            .is_none_or(|(_, existing)| priority > *existing)
        {
            representatives.insert(cgroup_id, (index, priority));
        }
    }

    let mut recent = Vec::new();
    for (cgroup_id, (_, rate)) in &rates.groups {
        let representative = representatives.get(cgroup_id).map(|(index, _)| *index);
        if let Some(index) = representative {
            rows[index].network = *rate;
            identities.insert(
                *cgroup_id,
                NetworkGroupIdentity {
                    pid: rows[index].process.pid,
                    name: rows[index].process.name.clone(),
                    start_ticks: rows[index].process.start_ticks,
                    last_seen: now,
                },
            );
        } else if let (Some(identity), Some(network)) = (identities.get(cgroup_id), rate) {
            if network.total_per_second() > 0
                && now.saturating_duration_since(identity.last_seen) <= NETWORK_IDENTITY_RETENTION
            {
                recent.push(RecentNetworkProcess {
                    pid: identity.pid,
                    name: identity.name.clone(),
                    start_ticks: identity.start_ticks,
                    network: *network,
                });
            }
        }
    }
    identities.retain(|cgroup_id, identity| {
        rates.groups.contains_key(cgroup_id)
            && now.saturating_duration_since(identity.last_seen) <= NETWORK_IDENTITY_RETENTION
    });
    let mut combined: Vec<RecentNetworkProcess> = Vec::new();
    for process in recent {
        if let Some(row) = rows.iter_mut().find(|row| {
            row.process.pid == process.pid && row.process.start_ticks == process.start_ticks
        }) {
            let existing = row.network.unwrap_or_default();
            row.network = Some(ProcessNetwork {
                received_per_second: existing
                    .received_per_second
                    .saturating_add(process.network.received_per_second),
                sent_per_second: existing
                    .sent_per_second
                    .saturating_add(process.network.sent_per_second),
            });
        } else if let Some(existing) = combined.iter_mut().find(|existing| {
            existing.pid == process.pid && existing.start_ticks == process.start_ticks
        }) {
            existing.network.received_per_second = existing
                .network
                .received_per_second
                .saturating_add(process.network.received_per_second);
            existing.network.sent_per_second = existing
                .network
                .sent_per_second
                .saturating_add(process.network.sent_per_second);
        } else {
            combined.push(process);
        }
    }
    combined
}

/// One whole-machine reading published by background measurement and safe to persist: keeps only
/// bounded drive/adapter models and kernel whole-disk names, never paths, serials, accounts,
/// process names, or user input.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Machine {
    /// How long the machine has been up, in seconds.
    pub uptime: u64,
    pub load_average: [f64; 3],
    /// Every processor's working time added together since the machine
    /// started, in `USER_HZ` ticks. How much work the machine has done, rather
    /// than how long ago it started.
    pub busy_ticks: u64,
    /// How many tasks were runnable when it was read.
    pub running: u64,
    pub memory: Memory,
    pub graphics: Graphics,
    pub network: Network,
    /// Physical built-in SSDs ordered by disk number to match [`Machine::disks`], or `None` until
    /// the disk service has usable inventory. Serial numbers and device paths are never included.
    pub solid_state_drives: Option<Vec<SolidStateDrive>>,
    pub storage_freshness: storage::StorageFreshness,
    /// Every physical disk and its activity since the previous reading, in
    /// number order: "Disk 1" is the first.
    pub disks: Vec<Disk>,
    /// The share of the last ten seconds in which every task that wanted to
    /// run was waiting for I/O — the kernel's `full avg10` I/O pressure — or
    /// nothing when this kernel does not report pressure at all.
    pub io_pressure: Option<f64>,
    /// How hard every processor together has been working since the previous
    /// reading, and each one on its own. Nothing at all for the first reading
    /// of a machine, which has no earlier one to be a change from.
    pub cpu_load: Option<f64>,
    pub core_load: Vec<Option<f64>>,
    /// Omitted for the ordinary contiguous numbering, which position implies.
    #[serde(default, skip_serializing_if = "contiguous_core_ids")]
    pub core_ids: Vec<usize>,
}

fn contiguous_core_ids(ids: &[usize]) -> bool {
    ids.iter().copied().eq(0..ids.len())
}

impl Machine {
    #[must_use]
    pub fn processors(&self) -> usize {
        self.core_load.len()
    }

    pub fn core_id(&self, position: usize) -> usize {
        self.core_ids.get(position).copied().unwrap_or(position)
    }

    /// The number a person knows a disk by — "Disk 2" — from its kernel name,
    /// or nothing for a disk this reading does not list.
    #[must_use]
    pub fn disk_number(&self, name: &str) -> Option<usize> {
        self.disks
            .iter()
            .position(|disk| disk.name == name)
            .map(|index| index + 1)
    }

    /// Validates value bounds (`[0.0, 1.0]` shares, non-negative loads, `<= MAX_PROCESSORS`);
    /// published documents failing this are refused whole rather than drawn.
    #[must_use]
    pub fn plausible(&self) -> bool {
        let share = |value: &Option<f64>| {
            value.is_none_or(|value| value.is_finite() && (0.0..=1.0).contains(&value))
        };
        self.core_load.len() <= MAX_PROCESSORS
            && (self.core_ids.is_empty() || (self.core_ids.len() == self.core_load.len()
                && self.core_ids.iter().all(|id| *id < MAX_PROCESSORS)
                && self.core_ids.windows(2).all(|pair| pair[0] < pair[1])))
            && share(&self.cpu_load)
            && self.core_load.iter().all(share)
            && self.graphics.plausible()
            && self.network.plausible()
            && self.storage_freshness.plausible(self.solid_state_drives.is_some())
            && self.solid_state_drives.as_ref().is_none_or(|drives| {
                drives.len() <= storage::MAX_DRIVES && drives.iter().all(SolidStateDrive::plausible)
            })
            && self.disks.len() <= disks::MAX_DISKS
            && self.disks.iter().all(Disk::plausible)
            // Numbered in order, so no name twice and none out of place.
            && self.disks.windows(2).all(|pair| {
                disks::natural_order(&pair[0].name, &pair[1].name) == std::cmp::Ordering::Less
            })
            && share(&self.io_pressure)
            && self
                .load_average
                .iter()
                .all(|average| average.is_finite() && *average >= 0.0)
    }
}

/// Polled once a second solely by Task Manager's `record` module; windows display the published
/// [`Machine`] without reading `/proc` or `/sys` themselves.
pub struct MachineMonitor {
    files: Files,
    /// Another machine's drive lifetime figures and when they were read: its
    /// disk service answers over the connection, not through this machine's.
    remote_drives: Option<(Vec<SolidStateDrive>, u64)>,
    proc_root: PathBuf,
    sys_root: PathBuf,
    graphics: GraphicsMonitor,
    storage: storage::Monitor,
    disks: DiskMonitor,
    previous: Option<Processors>,
    previous_network: Option<(Instant, HashMap<String, NetworkCounters>)>,
}

impl MachineMonitor {
    #[must_use]
    pub fn new(storage: storage::Monitor) -> Self {
        Self::with_roots(
            PathBuf::from("/proc"),
            PathBuf::from("/sys"),
            GraphicsMonitor::new(),
            storage,
        )
    }

    #[must_use]
    #[cfg(test)]
    pub fn with_root(root: PathBuf) -> Self {
        let sys_root = root.join("sys");
        Self::with_roots(
            root,
            sys_root,
            GraphicsMonitor::without_provider(),
            storage::Monitor::without_provider(),
        )
    }

    /// Watch another machine, from the copies of its files that
    /// [`Self::refresh_copy`] is handed. Its graphics adapters and its disk
    /// service are not this machine's to ask, so neither is read.
    #[must_use]
    pub fn remote() -> Self {
        let mut monitor = Self::with_roots(
            PathBuf::from("/proc"),
            PathBuf::from("/sys"),
            GraphicsMonitor::without_provider(),
            storage::Monitor::without_provider(),
        );
        monitor.files = Files::Copy(Default::default());
        monitor
    }

    /// Another machine's drives, as its disk service described them at
    /// `taken`, for every reading of it from now on.
    pub fn set_remote_drives(&mut self, drives: Vec<SolidStateDrive>, taken: u64) {
        self.remote_drives = Some((drives, taken));
    }

    /// Read another machine from one moment's copy of its files, taken at
    /// `now` on that machine's own clock.
    pub fn refresh_copy(&mut self, files: Files, now: Instant) -> Machine {
        self.files = files;
        self.refresh_at(now)
    }

    fn with_roots(
        proc_root: PathBuf,
        sys_root: PathBuf,
        graphics: GraphicsMonitor,
        storage: storage::Monitor,
    ) -> Self {
        Self {
            files: Files::Disk,
            remote_drives: None,
            proc_root,
            sys_root,
            graphics,
            storage,
            disks: DiskMonitor::new(),
            previous: None,
            previous_network: None,
        }
    }

    pub fn refresh(&mut self) -> Machine {
        self.refresh_at(Instant::now())
    }

    fn refresh_at(&mut self, now: Instant) -> Machine {
        let processors = self
            .read("stat")
            .and_then(|text| parse_stat(&text))
            .unwrap_or_default();
        let memory = self
            .read("meminfo")
            .map(|text| parse_meminfo(&text))
            .unwrap_or_default();
        let uptime = self.read("uptime").map_or(0, |text| parse_uptime(&text));
        let load_average = self
            .read("loadavg")
            .map(|text| parse_loadavg(&text))
            .unwrap_or_default();
        // Another machine's adapters cannot be read from a copy: the files
        // that describe them are this machine's, and their counters need the
        // vendor library on the machine itself.
        let graphics = if self.files.copied() {
            Graphics::default()
        } else {
            self.graphics.refresh(&self.sys_root)
        };
        let disks = self
            .disks
            .refresh_from(&self.files, &self.proc_root, &self.sys_root, now);
        // A kernel booted without pressure accounting refuses to read this
        // file at all; that is no figure, never a figure of nothing.
        let io_pressure = self
            .read("pressure/io")
            .and_then(|text| disks::parse_io_pressure(&text));
        let (mut solid_state_drives, storage_freshness) = if self.files.copied() {
            match &self.remote_drives {
                Some((drives, taken)) => (
                    Some(drives.clone()),
                    storage::StorageFreshness {
                        last_success: Some(*taken),
                        state: storage::FreshnessState::Available,
                        ..storage::StorageFreshness::default()
                    },
                ),
                None => (None, storage::StorageFreshness::default()),
            }
        } else {
            (self.storage.refresh(), self.storage.freshness())
        };
        // The lifetime table is numbered the way the disks are, so each drive
        // stands in the order of the disk it is. One the disk list does not
        // know keeps the disk service's order after them.
        if let Some(drives) = &mut solid_state_drives {
            drives.sort_by_key(|drive| {
                drive
                    .device
                    .as_deref()
                    .and_then(|device| disks.iter().position(|disk| disk.name == device))
                    .unwrap_or(usize::MAX)
            });
        }
        let network_counters = self
            .read("net/dev")
            .map(|text| parse_network_devices(&text))
            .map(|counters| measured_network_devices(&self.files, &self.sys_root, counters))
            .unwrap_or_default();
        let network = network_since(
            &network_counters,
            self.previous_network.as_ref().map(|(_, counters)| counters),
            self.previous_network
                .as_ref()
                .map_or(Duration::ZERO, |(earlier, _)| {
                    now.saturating_duration_since(*earlier)
                }),
        );

        // First reading returns `None` instead of subtracting from zeroed `/proc` counters, which
        // would report boot-to-now work rather than current load.
        let earlier = self.previous.take();
        let cpu_load = earlier
            .as_ref()
            .and_then(|earlier| processors.all.load_since(earlier.all));
        let core_load = processors
            .cores
            .iter()
            .map(|(index, core)| {
                let earlier = earlier.as_ref()?.cores.get(index).copied()?;
                core.load_since(earlier)
            })
            .collect();
        let core_ids = if processors
            .cores
            .keys()
            .copied()
            .eq(0..processors.cores.len())
        {
            Vec::new()
        } else {
            processors.cores.keys().copied().collect()
        };
        let machine = Machine {
            uptime,
            load_average,
            busy_ticks: processors.all.busy,
            running: processors.running,
            memory,
            graphics,
            network,
            solid_state_drives,
            storage_freshness,
            disks,
            io_pressure,
            cpu_load,
            core_load,
            core_ids,
        };
        self.previous = Some(processors);
        self.previous_network = Some((now, network_counters));
        machine
    }

    /// Per-process values behind the selected adapter's current reading.
    /// These stay beside the monitor rather than entering the content-free
    /// machine document.
    pub fn graphics_processes(&self) -> &GraphicsProcesses {
        &self.graphics.processes
    }

    fn read(&self, name: &str) -> Option<String> {
        self.files.read_to_string(&self.proc_root.join(name))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProcessTable {
    pub rows: Vec<ProcessReading>,
    /// Last known identities for groups that transferred bytes and vanished
    /// between successive samples. Used only by bounded history.
    pub recent_network: Vec<RecentNetworkProcess>,
    pub threads: u64,
    /// Whether two distinct broker counter snapshots bounded this reading.
    /// A supported facility with only one snapshot still has no rate to state.
    pub network_recorded: bool,
    /// How old the broker's per-process disk census was, when it was too old
    /// to describe the present. Every row's disk use is then unknown.
    pub disk_stale: Option<Duration>,
}

/// Everything one window shows: the machine as the measurement published it,
/// and the process table as this window read it a moment ago.
#[derive(Clone, Debug, Default)]
pub struct Reading {
    pub machine: Machine,
    pub processes: Vec<ProcessReading>,
    pub threads: u64,
}

/// This machine's page size, which a resident set is counted in.
fn own_page_size() -> u64 {
    u64::try_from(rustix::param::page_size()).unwrap_or(DEFAULT_PAGE_SIZE)
}

struct Previous {
    at: Instant,
    /// How long the machine had been up just before the processes were
    /// listed, in ticks.
    uptime_ticks: Option<u64>,
    /// One entry per process, by PID, holding the ticks it had spent and when
    /// it started.
    processes: HashMap<i32, (u64, u64)>,
}

/// The process table, read by both the live window and Task Manager's `record` module.
/// The recorder retains bounded display names and PIDs of selected contributors.
pub struct Monitor {
    files: Files,
    root: PathBuf,
    cgroup_root: PathBuf,
    processor_root: PathBuf,
    page_size: u64,
    users: HashMap<u32, String>,
    boot_time: Option<i64>,
    previous: Option<Previous>,
    application_network: ApplicationNetworkMonitor,
    network_identities: HashMap<u64, NetworkGroupIdentity>,
    process_io: ProcessIoMonitor,
    request_accounting: Option<fn()>,
    available: bool,
}

impl Monitor {
    pub fn available(&self) -> bool {
        self.available
    }

    /// Watch this machine.
    // No `Default`: a monitor reads this machine's `/proc`, which nothing
    // asking for a default value means to start.
    #[allow(clippy::new_without_default)]
    #[must_use]
    pub fn new() -> Self {
        let mut monitor = Self::with_sources(
            PathBuf::from("/proc"),
            Path::new("/etc/passwd"),
            std::env::var_os(APPLICATION_NETWORK_ENV).map(PathBuf::from),
            PathBuf::from(CONTROL_GROUP_ROOT),
        );
        monitor.process_io =
            ProcessIoMonitor::new(std::env::var_os(PROCESS_IO_ENV).map(PathBuf::from));
        monitor
    }

    /// The window supplies its service client; the server recorder reuses
    /// these measuring modules without depending on a graphical toolkit.
    pub fn observe_accounting(&mut self, request: fn()) {
        if self.application_network.publication.is_some() || self.process_io.publication.is_some() {
            self.request_accounting = Some(request);
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn with_root(root: PathBuf, passwd: &Path) -> Self {
        let cgroup_root = root.join("cgroup");
        Self::with_sources(root, passwd, None, cgroup_root)
    }

    fn with_sources(
        root: PathBuf,
        passwd: &Path,
        network: Option<PathBuf>,
        cgroup_root: PathBuf,
    ) -> Self {
        let users = fs::read_to_string(passwd)
            .map(|text| parse_passwd(&text))
            .unwrap_or_default();
        let boot_time = fs::read_to_string(root.join("stat"))
            .ok()
            .and_then(|text| parse_boot_time(&text));
        Self {
            files: Files::Disk,
            root,
            cgroup_root,
            processor_root: PathBuf::from(PROCESSOR_ROOT),
            page_size: own_page_size(),
            users,
            boot_time,
            previous: None,
            available: false,
            application_network: ApplicationNetworkMonitor::new(network),
            network_identities: HashMap::new(),
            process_io: ProcessIoMonitor::new(None),
            request_accounting: None,
        }
    }

    #[must_use]
    pub fn remote() -> Self {
        Self {
            files: Files::Copy(Default::default()),
            root: PathBuf::from("/proc"),
            cgroup_root: PathBuf::from(CONTROL_GROUP_ROOT),
            processor_root: PathBuf::from(PROCESSOR_ROOT),
            page_size: DEFAULT_PAGE_SIZE,
            users: HashMap::new(),
            boot_time: None,
            previous: None,
            available: false,
            application_network: ApplicationNetworkMonitor::new(None),
            network_identities: HashMap::new(),
            process_io: ProcessIoMonitor::new(None),
            request_accounting: None,
        }
    }

    /// What another machine says about itself once, rather than with every
    /// copy: its page size and the account names its `/etc/passwd` lists.
    pub fn describe_remote(&mut self, page_size: Option<u64>, passwd: Option<&str>) {
        if let Some(page_size) = page_size.filter(|size| size.is_power_of_two()) {
            self.page_size = page_size;
        }
        if let Some(passwd) = passwd {
            self.users = parse_passwd(passwd);
        }
    }

    /// Read another machine's process table from one moment's copy of its
    /// files, taken at `now` on that machine's own clock.
    pub fn refresh_copy(&mut self, files: Files, now: Instant, processors: usize) -> ProcessTable {
        self.boot_time = files
            .read_to_string(&self.root.join("stat"))
            .and_then(|text| parse_boot_time(&text));
        self.files = files;
        self.refresh_at(now, processors)
    }

    /// Refreshes process deltas; `processors` is the background measurement's CPU count (defining
    /// total available ticks), and `0` (unknown) yields `None` loads.
    pub fn refresh(&mut self, processors: usize) -> ProcessTable {
        self.refresh_at(Instant::now(), processors)
    }

    /// Read the process table with the background monitor's graphics
    /// attribution for the same second.
    pub fn refresh_with_graphics(
        &mut self,
        processors: usize,
        graphics: &GraphicsProcesses,
    ) -> ProcessTable {
        self.refresh_at_with_graphics(Instant::now(), processors, graphics)
    }

    fn refresh_at(&mut self, now: Instant, processors: usize) -> ProcessTable {
        self.refresh_at_with_graphics(now, processors, &GraphicsProcesses::default())
    }

    fn refresh_at_with_graphics(
        &mut self,
        now: Instant,
        processors: usize,
        graphics: &GraphicsProcesses,
    ) -> ProcessTable {
        if let Some(request) = self.request_accounting {
            // This monitor runs off the window thread. A lost service leaves
            // the counters' ordinary missing/stale states visible, and a
            // future reading requests them again. No observer, no census.
            request();
        }
        let network = self.application_network.refresh();
        let disk = self.process_io.refresh();
        let previous = self.previous.take();
        let available = previous
            .as_ref()
            .map(|previous| now.saturating_duration_since(previous.at))
            .map(|elapsed| elapsed.as_secs_f64() * processors as f64 * TICKS_PER_SECOND as f64)
            .filter(|available| *available >= 1.0);
        let (previously_seen, previous_uptime) = previous
            .map(|previous| (previous.processes, previous.uptime_ticks))
            .unwrap_or_default();
        let uptime_ticks = self
            .files
            .read_to_string(&self.root.join("uptime"))
            .and_then(|text| parse_uptime_ticks(&text));

        let mut rows = Vec::new();
        let mut threads = 0_u64;
        let mut current = HashMap::new();
        let mut cgroup_ids = HashMap::new();
        let mut core_counts = HashMap::new();
        let pids = self.pids();
        self.available = pids.is_some();
        for pid in pids.unwrap_or_default() {
            let Some(process) = self.read_process(pid) else {
                continue;
            };
            threads = threads.saturating_add(u64::from(process.threads));
            current.insert(pid, (process.cpu_ticks, process.start_ticks));
            // A PID that was handed out again is a different process, and the
            // ticks the last one spent are not this one's to subtract. One
            // that started since the last reading spent all of its own since
            // then; any other that was not seen then is not known.
            let spent = match previously_seen
                .get(&pid)
                .filter(|(_, started)| *started == process.start_ticks)
            {
                Some((ticks, _)) => process.cpu_ticks.checked_sub(*ticks),
                None => previous_uptime
                    .is_some_and(|uptime| process.start_ticks >= uptime)
                    .then_some(process.cpu_ticks),
            };
            let load = match (spent, available) {
                (Some(spent), Some(available)) => Some((spent as f64 / available).clamp(0.0, 1.0)),
                _ => None,
            };
            let membership = self
                .files
                .read_to_string(&self.root.join(pid.to_string()).join("cgroup"));
            let dedicated = membership.as_deref().and_then(dedicated_cores_group);
            rows.push(ProcessReading {
                gpu: graphics.load(pid),
                vram: graphics.memory(pid),
                dedicated_cores: dedicated.is_some(),
                dedicated_core_count: dedicated.and_then(|group| {
                    if let Some(count) = core_counts.get(group) {
                        return *count;
                    }
                    let count = self.whole_cores(group);
                    core_counts.insert(group.to_owned(), count);
                    count
                }),
                network_cgroup: membership.and_then(|cgroup| {
                    cached_unified_control_group_id(&self.cgroup_root, &cgroup, &mut cgroup_ids)
                }),
                process,
                load,
                network: None,
                disk: None,
            });
        }

        let recent_network =
            attribute_application_network(&mut rows, &network, &mut self.network_identities, now);
        attribute_process_io(&mut rows, &disk);

        self.previous = Some(Previous {
            at: now,
            uptime_ticks,
            processes: current,
        });
        ProcessTable {
            rows,
            recent_network,
            threads,
            network_recorded: network.recorded,
            disk_stale: disk.stale,
        }
    }

    /// How many whole cores the group of dedicated cores named `group` has. Its
    /// list names processors, of which a core may have several.
    fn whole_cores(&self, group: &str) -> Option<u16> {
        let listed = self
            .files
            .read_to_string(&self.cgroup_root.join(group).join("cpuset.cpus.effective"))?;
        let cores = parse_processor_list(&listed)?
            .into_iter()
            .map(|processor| {
                self.files.read_to_string(
                    &self
                        .processor_root
                        .join(format!("cpu{processor}/topology/thread_siblings_list")),
                )
            })
            .collect::<Option<HashSet<String>>>()?;
        u16::try_from(cores.len()).ok().filter(|count| *count > 0)
    }

    fn pids(&self) -> Option<Vec<i32>> {
        let entries = self.files.entries(&self.root)?;
        Some(
            entries
                .iter()
                .filter_map(|name| name.parse::<i32>().ok())
                .filter(|pid| *pid > 0)
                .collect(),
        )
    }

    /// Reads one process, returning `None` if it exits between directory listing and file reads—the
    /// ordinary `/proc` race rather than a failure.
    fn read_process(&self, pid: i32) -> Option<Process> {
        let directory = self.root.join(pid.to_string());
        let stat = parse_process_stat(&self.files.read_to_string(&directory.join("stat"))?)?;
        let arguments = self
            .files
            .read_prefix(&directory.join("cmdline"), MAX_CMDLINE_READ_BYTES)
            .map(|bytes| parse_cmdline(&bytes))
            .unwrap_or_default();
        let name = process_name(&stat.comm, &arguments, stat.kernel_thread);
        let command = if arguments.is_empty() {
            name.clone()
        } else {
            let mut command = arguments.join(" ");
            command.truncate(floor_char_boundary(&command, MAX_COMMAND_BYTES));
            command
        };
        let uid = self.files.owner(&directory);
        let user = uid.map_or_else(String::new, |uid| {
            self.users
                .get(&uid)
                .cloned()
                .unwrap_or_else(|| uid.to_string())
        });
        Some(Process {
            pid,
            parent: stat.parent,
            name,
            command,
            kernel_thread: stat.kernel_thread,
            state: stat.state,
            cpu_ticks: stat.cpu_ticks,
            nice: stat.nice,
            start_ticks: stat.start_ticks,
            started_at: self.boot_time.and_then(|boot| {
                i64::try_from(stat.start_ticks / TICKS_PER_SECOND)
                    .ok()
                    .and_then(|elapsed| boot.checked_add(elapsed))
            }),
            threads: stat.threads,
            memory: stat.resident_pages.saturating_mul(self.page_size),
            user,
        })
    }
}

/// Largest byte index `<= limit` on a UTF-8 char boundary; reimplements unstable
/// `str::floor_char_boundary` for safe command-line truncation.
fn floor_char_boundary(text: &str, limit: usize) -> usize {
    if limit >= text.len() {
        return text.len();
    }
    let mut index = limit;
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

pub fn parse_passwd(text: &str) -> HashMap<u32, String> {
    let mut users = HashMap::new();
    for line in text.lines() {
        let mut fields = line.split(':');
        let Some(name) = fields.next() else {
            continue;
        };
        let Some(uid) = fields.nth(1).and_then(|uid| uid.parse::<u32>().ok()) else {
            continue;
        };
        if !name.is_empty() {
            users.entry(uid).or_insert_with(|| sanitize_line(name));
        }
    }
    users
}

#[cfg(test)]
mod tests {
    #[test]
    fn zero_available_memory_is_preserved_and_only_missing_values_are_estimated() {
        let base = "MemTotal: 1000 kB\nMemFree: 100 kB\nBuffers: 20 kB\nCached: 30 kB\nSReclaimable: 10 kB\n";
        let exhausted = parse_meminfo(&format!("{base}MemAvailable: 0 kB\n"));
        assert_eq!(exhausted.available, 0);
        assert_eq!(exhausted.used(), exhausted.total);
        for suffix in ["", "MemAvailable: invalid kB\n", "MemAvailable:\n"] {
            assert_eq!(
                parse_meminfo(&format!("{base}{suffix}")).available,
                160 * 1024
            );
        }
    }

    use super::{attribute_process_io, Process, ProcessDisk, ProcessIoMonitor, ProcessReading};
    use super::{
        own_page_size, parse_boot_time, parse_cmdline, parse_loadavg, parse_meminfo,
        parse_network_devices, parse_passwd, parse_process_start_ticks, parse_process_stat,
        parse_stat, parse_uptime, parse_uptime_ticks, process_name, read_adapters, sanitize_line,
        unified_control_group_id, AdapterActivity, CpuTicks, Graphics, GraphicsMemory,
        GraphicsMonitor, GraphicsProcesses, KnownCards, Machine, MachineMonitor, Memory, Monitor,
        ProcessNetwork, State, GRAPHICS_IDLE_SAMPLES, MAX_NETWORK_INTERFACES, MAX_PROCESSORS,
        TICKS_PER_SECOND,
    };
    use seeddesk_app_storage::test_support::Directory;
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    use std::time::{Duration, Instant};

    #[test]
    fn a_load_is_the_change_between_two_readings_and_nothing_on_its_own() {
        let earlier = CpuTicks {
            busy: 100,
            total: 400,
        };
        let later = CpuTicks {
            busy: 130,
            total: 500,
        };
        assert_eq!(later.load_since(earlier), Some(0.3));
        assert_eq!(
            earlier.load_since(earlier),
            None,
            "no time passed, so there is nothing to say yet"
        );
        assert_eq!(
            earlier.load_since(later),
            None,
            "a counter that went backwards is not a load of zero"
        );
        assert_eq!(
            CpuTicks {
                busy: 900,
                total: 500
            }
            .load_since(earlier),
            Some(1.0),
            "and nothing reads past fully busy"
        );
    }

    #[test]
    fn the_processor_lines_are_read_per_processor_with_waiting_counted_as_idle() {
        let processors = parse_stat(
            "cpu  100 10 50 800 40 0 0 0 0 0\n\
             cpu0 60 5 25 400 20 0 0 0 0 0\n\
             cpu1 40 5 25 400 20 0 0 0 0 0\n\
             intr 12345 0 0\n\
             ctxt 999\n\
             procs_running 3\n\
             procs_blocked 0\n",
        )
        .unwrap();
        assert_eq!(processors.all.total, 1000);
        assert_eq!(
            processors.all.busy, 160,
            "idle and iowait are both time nothing was done in"
        );
        assert_eq!(processors.cores.len(), 2);
        assert_eq!(processors.cores[&0].total, 510);
        assert_eq!(processors.running, 3);
    }

    #[test]
    fn guest_processor_time_is_already_in_user_and_nice() {
        let processors = parse_stat(
            "cpu 100 10 50 800 40 10 20 30 60 5\n\
             cpu0 60 5 25 400 20 4 8 10 50 2\n",
        )
        .unwrap();
        assert_eq!(
            processors.all,
            CpuTicks {
                busy: 220,
                total: 1060
            }
        );
        assert_eq!(
            processors.cores[&0],
            CpuTicks {
                busy: 112,
                total: 532
            }
        );
        assert_eq!(
            processors.all,
            parse_stat("cpu 100 10 50 800 40 10 20 30 0 0\n")
                .unwrap()
                .all,
            "guest columns describe time already counted, not extra work"
        );
    }

    #[test]
    fn a_processor_is_placed_by_the_number_it_states() {
        let processors = parse_stat("cpu 1 0 0 1 0\ncpu3 4 0 0 0 0\ncpu0 1 0 0 0 0\n").unwrap();
        assert_eq!(processors.cores.len(), 2);
        assert_eq!(processors.cores[&3].busy, 4);
        assert_eq!(processors.cores[&0].busy, 1);
        assert!(!processors.cores.contains_key(&1));
        assert!(parse_stat("cpu0 1 0 0 1\ncpu0 2 0 0 2\n").is_none());
        assert!(parse_stat(&format!("cpu{MAX_PROCESSORS} 1 0 0 1\n")).is_none());
    }

    #[test]
    fn the_memory_is_read_with_the_reclaimable_slab_counted_as_cache() {
        let memory = parse_meminfo(
            "MemTotal:       32700000 kB\n\
             MemFree:         1000000 kB\n\
             MemAvailable:   19000000 kB\n\
             Buffers:          200000 kB\n\
             Cached:         11000000 kB\n\
             SReclaimable:    1000000 kB\n\
             SwapTotal:       8000000 kB\n\
             SwapFree:        7500000 kB\n",
        );
        assert_eq!(memory.total, 32_700_000 * 1024);
        assert_eq!(memory.cached, 12_000_000 * 1024);
        assert_eq!(memory.used(), (32_700_000 - 19_000_000) * 1024);
        assert_eq!(memory.swap_used(), 500_000 * 1024);
        assert!((memory.fraction() - 0.4189).abs() < 0.001);
    }

    #[test]
    fn shared_memory_is_in_use_and_not_cache_that_can_be_given_back() {
        let stated = |shared: u64| {
            parse_meminfo(&format!(
                "MemTotal: 16000 kB\nMemFree: 1000 kB\nMemAvailable: 6000 kB\n\
                 Buffers: 100 kB\nCached: 12000 kB\nShmem: {shared} kB\nSReclaimable: 500 kB\n"
            ))
        };
        let memory = stated(8000);
        assert_eq!(memory.cached, 4500 * 1024);
        assert_eq!(memory.used(), 10_000 * 1024);
        assert!(
            memory.used() + memory.cached <= memory.total,
            "nothing is counted twice"
        );
        assert_eq!(
            stated(99_000).cached,
            500 * 1024,
            "two figures read at different moments never go below nothing"
        );
    }

    #[test]
    fn a_kernel_that_does_not_state_what_is_available_still_has_to_answer() {
        let memory = parse_meminfo(
            "MemTotal:        1000000 kB\nMemFree:          100000 kB\nCached:  300000 kB\n",
        );
        assert_eq!(memory.available, 400_000 * 1024);
        assert_eq!(memory.used(), 600_000 * 1024);

        let nothing = Memory::default();
        assert_eq!(
            nothing.fraction(),
            0.0,
            "and a machine with no memory is 0%"
        );
        assert_eq!(nothing.used(), 0);
    }

    #[test]
    fn the_uptime_and_the_load_average_are_what_their_files_start_with() {
        assert_eq!(parse_uptime_ticks("12.07 3.00\n"), Some(1207));
        assert_eq!(parse_uptime_ticks("12.5"), Some(1250));
        assert_eq!(parse_uptime_ticks("12"), Some(1200));
        assert_eq!(parse_uptime_ticks("-1.00"), None);
        assert_eq!(parse_uptime_ticks("1.x0"), None);
        assert_eq!(parse_uptime_ticks(""), None);
        assert_eq!(parse_uptime("11647.42 92847.11\n"), 11_647);
        assert_eq!(parse_uptime(""), 0);
        assert_eq!(parse_uptime("nonsense"), 0);
        assert_eq!(parse_uptime("-3.0 1.0"), 0, "time does not run backwards");

        assert_eq!(
            parse_loadavg("0.42 0.31 0.28 2/1204 98765\n"),
            [0.42, 0.31, 0.28]
        );
        assert_eq!(parse_loadavg(""), [0.0, 0.0, 0.0]);
        assert_eq!(parse_loadavg("1.5 x 2.5"), [1.5, 0.0, 2.5]);
    }

    #[test]
    fn graphics_and_physical_network_activity_are_read_without_double_counting_virtual_links() {
        let scratch = Directory::new("graphics-network");
        scratch.write("stat", "cpu 0 0 0 100\ncpu0 0 0 0 100\n");
        scratch.write("meminfo", "MemTotal: 1000 kB\nMemAvailable: 500 kB\n");
        scratch.write("uptime", "60.0 60.0\n");
        scratch.write("loadavg", "0.5 0.4 0.3 1/4 9\n");
        // This resembles a quiet integrated adapter which happens to expose
        // the legacy counter. Merely having that counter must not select it.
        scratch.write("sys/class/drm/card0/device/gpu_busy_percent", "0\n");
        scratch.write(
            "sys/class/drm/card0/device/mem_info_vram_total",
            (2_u64 << 30).to_string(),
        );
        scratch.write(
            "sys/class/drm/card0/device/mem_info_vram_used",
            (1_u64 << 30).to_string(),
        );
        scratch.write("sys/class/drm/card1/device/boot_vga", "1\n");
        scratch.write("sys/class/drm/card1-HDMI-A-1/status", "connected\n");
        scratch.write(
            "sys/class/drm/card1/device/mem_info_vram_total",
            (8_u64 << 30).to_string(),
        );
        scratch.write(
            "sys/class/drm/card1/device/mem_info_vram_used",
            (2_u64 << 30).to_string(),
        );
        // This is an adapter but its impossible counter is not an idle one.
        scratch.write("sys/class/drm/card2/device/gpu_busy_percent", "150\n");
        // A capacity without a readable used counter is not zero use.
        scratch.write(
            "sys/class/drm/card3/device/mem_info_vram_total",
            (16_u64 << 30).to_string(),
        );
        // A connector starts with the same word but is not another adapter.
        scratch.write("sys/class/drm/card0-DP-1/device/gpu_busy_percent", "100\n");

        fs::create_dir_all(scratch.join("sys/class/net/eth0/device"))
            .expect("a physical network adapter");
        let network = |eth_received: u64, eth_sent: u64, tunnel_received: u64| {
            format!(
                "Inter-| Receive | Transmit\n face |bytes |bytes\n\
                 lo: 999 0 0 0 0 0 0 0 999 0 0 0 0 0 0 0\n\
                 eth0: {eth_received} 0 0 0 0 0 0 0 {eth_sent} 0 0 0 0 0 0 0\n\
                 tun0: {tunnel_received} 0 0 0 0 0 0 0 7000 0 0 0 0 0 0 0\n"
            )
        };
        scratch.write("net/dev", network(1000, 2000, 5000));

        let mut monitor = MachineMonitor::with_root(scratch.path.as_path().to_owned());
        let now = Instant::now();
        let first = monitor.refresh_at(now);
        assert_eq!(first.graphics.adapters, 4);
        assert_eq!(
            first.graphics.load, None,
            "the selected display adapter does not borrow an integrated adapter's counter"
        );
        assert_eq!(first.graphics.memory.total, 8_u64 << 30);
        assert_eq!(first.graphics.memory.used, 2_u64 << 30);
        assert_eq!(first.network.interfaces, 1, "the physical adapter only");
        assert_eq!(first.network.received_per_second, None);
        assert_eq!(first.network.sent_per_second, None);

        scratch.write("net/dev", network(3_001_000, 4_002_000, 99_000_000));
        let second = monitor.refresh_at(now + Duration::from_secs(2));
        assert_eq!(second.network.received_per_second, Some(1_500_000));
        assert_eq!(second.network.sent_per_second, Some(2_000_000));
        assert!(second.plausible());

        scratch.write("net/dev", network(10, 5_002_000, 100_000_000));
        let reset = monitor.refresh_at(now + Duration::from_secs(3));
        assert_eq!(
            reset.network.received_per_second, None,
            "a reset byte counter is not zero traffic"
        );
        assert_eq!(reset.network.sent_per_second, Some(1_000_000));
    }

    #[test]
    fn network_device_lines_take_receive_and_transmit_bytes_from_their_real_columns() {
        let counters = parse_network_devices(
            "Inter-| Receive | Transmit\n face |bytes |bytes\n\
             lo: 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16\n\
             eth0: 100 2 3 4 5 6 7 8 900 10 11 12 13 14 15 16\n\
             broken: not-a-number\n",
        );
        assert_eq!(counters.len(), 1, "loopback and damaged lines are left out");
        assert_eq!(counters["eth0"].received, 100);
        assert_eq!(counters["eth0"].sent, 900);
    }

    #[test]
    fn a_card_is_described_once_and_again_when_the_cards_change() {
        let scratch = Directory::new("known-cards");
        let uevent =
            |slot: &str| format!("DRIVER=amdgpu\nPCI_ID=1002:73BF\nPCI_SLOT_NAME={slot}\n");
        scratch.write("sys/class/drm/card1/device/uevent", uevent("0000:03:00.0"));
        scratch.write("sys/class/drm/card1/device/boot_vga", "1\n");
        scratch.write("sys/class/drm/card1-DP-1/status", "connected\n");
        scratch.write("sys/class/drm/card1-DP-2/status", "disconnected\n");
        scratch.write("sys/class/drm/card10-DP-1/status", "connected\n");
        let sys = scratch.join("sys");
        let mut known = KnownCards::default();
        let mut read = || {
            read_adapters(&sys, &mut known, None)
                .into_iter()
                .map(|adapter| (adapter.key, adapter.boot_vga, adapter.connected_outputs))
                .collect::<Vec<_>>()
        };
        assert_eq!(read(), [("0000:03:00.0".to_owned(), true, 1)]);

        // A display is plugged in at any time; a card's place is not.
        scratch.write("sys/class/drm/card1/device/uevent", uevent("0000:04:00.0"));
        scratch.write("sys/class/drm/card1/device/boot_vga", "0\n");
        scratch.write("sys/class/drm/card1-DP-2/status", "connected\n");
        assert_eq!(read(), [("0000:03:00.0".to_owned(), true, 2)]);

        scratch.write("sys/class/drm/card10/device/uevent", uevent("0000:0a:00.0"));
        assert_eq!(
            read(),
            [
                ("0000:04:00.0".to_owned(), false, 2),
                ("0000:0a:00.0".to_owned(), false, 1)
            ]
        );
    }

    #[test]
    fn an_adapter_is_only_called_persistently_idle_after_five_known_zeroes() {
        let mut activity = AdapterActivity::default();
        for _ in 0..GRAPHICS_IDLE_SAMPLES - 1 {
            activity.observe(Some(0.0));
        }
        assert!(!activity.persistently_idle());
        activity.observe(Some(0.0));
        assert!(activity.persistently_idle());
        activity.observe(None);
        assert!(
            !activity.persistently_idle(),
            "an unavailable counter is not evidence that an adapter was idle"
        );
    }

    #[test]
    fn a_persistently_idle_adapter_is_set_aside_for_an_unknown_alternative() {
        let scratch = Directory::new("idle-graphics-adapter");
        scratch.write("sys/class/drm/card0/device/gpu_busy_percent", "0\n");
        scratch.write("sys/class/drm/card0/device/boot_vga", "1\n");
        scratch.write("sys/class/drm/card0-HDMI-A-1/status", "connected\n");
        scratch.write(
            "sys/class/drm/card0/device/mem_info_vram_total",
            (2_u64 << 30).to_string(),
        );
        scratch.write("sys/class/drm/card0/device/mem_info_vram_used", "0\n");
        scratch.write(
            "sys/class/drm/card1/device/mem_info_vram_total",
            (8_u64 << 30).to_string(),
        );
        scratch.write("sys/class/drm/card1/device/mem_info_vram_used", "0\n");

        let mut monitor = GraphicsMonitor::without_provider();
        for _ in 0..GRAPHICS_IDLE_SAMPLES - 1 {
            assert_eq!(
                monitor.refresh(&scratch.join("sys")).memory.total,
                2_u64 << 30,
                "the display adapter remains preferred while its idle history is too short"
            );
        }
        assert_eq!(
            monitor.refresh(&scratch.join("sys")).memory.total,
            8_u64 << 30,
            "five known-zero readings set the card aside for an alternative whose load is unknown"
        );
    }

    #[test]
    fn supported_process_accounting_distinguishes_idle_from_unavailable() {
        let processes = GraphicsProcesses::from_provider(&task_manager_gpu_probe::Reading {
            process_load: Some(vec![task_manager_gpu_probe::ProcessLoad {
                pid: 42,
                load: 0.4,
            }]),
            process_memory: Some(vec![task_manager_gpu_probe::ProcessMemory {
                pid: 42,
                bytes: 3 << 30,
            }]),
            ..task_manager_gpu_probe::Reading::default()
        });
        assert_eq!(processes.load(42), Some(0.4));
        assert_eq!(processes.memory(42), Some(3 << 30));
        assert_eq!(
            processes.load(7),
            Some(0.0),
            "a process absent from a supported sample was idle"
        );
        assert_eq!(processes.memory(7), Some(0));
        assert_eq!(GraphicsProcesses::default().load(42), None);
    }

    #[test]
    fn the_boot_time_is_the_named_wall_clock_reading() {
        assert_eq!(
            parse_boot_time("cpu  1 2 3 4\nbtime 1755338400\nprocs_running 2\n"),
            Some(1_755_338_400)
        );
        assert_eq!(parse_boot_time("cpu  1 2 3 4\n"), None);
        assert_eq!(parse_boot_time("btime not-a-time\n"), None);
        assert_eq!(parse_boot_time("btime -1\n"), None);
    }

    #[test]
    fn a_process_line_is_read_from_the_last_bracket_of_its_name() {
        // A real name, with a space and a bracket in it, sitting where the
        // second field is: counting words from the front would take "b)" for
        // the state and everything after it would be one field out.
        let line = "42 (weird (name) here) S 7 42 42 0 -1 4194304 100 0 0 0 \
                    11 5 0 0 20 -7 9 0 8888 12345678 4096 18446744073709551615 1 1 0";
        let stat = parse_process_stat(line).expect("a process line");
        assert_eq!(stat.comm, "weird (name) here");
        assert_eq!(stat.state, State::Sleeping);
        assert_eq!(stat.parent, 7);
        assert_eq!(stat.cpu_ticks, 16, "user and system time together");
        assert_eq!(stat.nice, -7, "niceness is the signed nineteenth field");
        assert_eq!(stat.threads, 9);
        assert_eq!(stat.start_ticks, 8888);
        assert_eq!(parse_process_start_ticks(line), Some(8888));
        assert_eq!(stat.resident_pages, 4096);
    }

    #[test]
    fn a_process_line_that_is_not_one_is_refused_rather_than_guessed_at() {
        assert!(parse_process_stat("").is_none());
        assert!(parse_process_stat("1 no brackets here S 0").is_none());
        assert!(parse_process_stat("1 ) backwards ( S 0").is_none());
        // Truncated after the name: every field it does not have reads as zero
        // rather than as the field beside it.
        let stat = parse_process_stat("5 (short) R").expect("a process line");
        assert_eq!(stat.state, State::Running);
        assert_eq!(stat.cpu_ticks, 0);
        assert_eq!(stat.threads, 0);
    }

    #[test]
    fn a_start_time_cannot_be_guessed_from_a_missing_or_invalid_field() {
        for line in [
            "",
            "1 no brackets here S 0",
            "1 ) backwards ( S 0",
            "5 (short) R",
        ] {
            assert_eq!(parse_process_start_ticks(line), None);
        }
        let line = "42 (name ) with brackets) S 7 42 42 0 -1 4194304 100 0 0 0 \
                    11 5 0 0 20 -7 9 0 invalid 12345678 4096";
        assert_eq!(parse_process_start_ticks(line), None);
        assert_eq!(
            parse_process_start_ticks(&line.replace("invalid", "18446744073709551615")),
            Some(u64::MAX)
        );
        assert_eq!(
            parse_process_start_ticks(&line.replace("invalid", "0")),
            Some(0)
        );
    }

    #[test]
    fn every_state_letter_the_kernel_writes_has_a_word() {
        for (letter, state) in [
            ('R', State::Running),
            ('S', State::Sleeping),
            ('D', State::Waiting),
            ('I', State::Idle),
            ('T', State::Stopped),
            ('t', State::Traced),
            ('Z', State::Zombie),
            ('X', State::Dead),
            ('?', State::Unknown),
        ] {
            assert_eq!(State::from_letter(letter), state);
            assert!(!state.label().is_empty());
            assert!(
                state
                    .label()
                    .chars()
                    .all(|character| !character.is_control()),
                "{letter} reads as something that is not one line"
            );
        }
    }

    #[test]
    fn a_command_line_is_its_arguments_and_a_kernel_thread_has_none() {
        assert_eq!(
            parse_cmdline(b"/usr/bin/env\0RUST_LOG=info\0app\0"),
            vec!["/usr/bin/env", "RUST_LOG=info", "app"]
        );
        assert_eq!(parse_cmdline(b""), Vec::<String>::new());
        assert_eq!(parse_cmdline(b"\0\0\0"), Vec::<String>::new());
        assert_eq!(
            parse_cmdline(b"one\0\0two"),
            vec!["one", "two"],
            "an empty argument in the middle is not the end of the list"
        );
    }

    #[test]
    fn text_that_came_from_another_process_is_made_into_one_line() {
        assert_eq!(sanitize_line("plain"), "plain");
        assert_eq!(
            sanitize_line("two\nlines\r\nhere"),
            "two lines here",
            "a name cannot be allowed to look like two"
        );
        assert_eq!(sanitize_line("\u{1b}[31mred\u{1b}[0m"), "[31mred [0m");
        assert_eq!(sanitize_line("  \t padded \n"), "padded");
        assert_eq!(sanitize_line("\0\0"), "");
        // Invalid bytes have already become replacement characters by here, and
        // those are not control characters, so they survive as visible damage
        // rather than silently shortening the name.
        assert_eq!(parse_cmdline(&[0xff, 0x61]), vec!["\u{fffd}a"]);
    }

    #[test]
    fn a_name_is_recovered_from_the_file_it_was_started_from() {
        let argv = |arguments: &[&str]| {
            arguments
                .iter()
                .map(|argument| (*argument).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            process_name(
                "systemd-journal",
                &argv(&["/lib/systemd/systemd-journald"]),
                false
            ),
            "systemd-journald",
            "the kernel's fifteen characters are not the whole name"
        );
        assert_eq!(
            process_name(
                "chrome",
                &argv(&["/opt/chrome/chrome", "--type=renderer"]),
                false
            ),
            "chrome"
        );
        assert_eq!(
            process_name("Web Content", &argv(&["/usr/lib/firefox/firefox"]), false),
            "Web Content",
            "a process that renamed itself meant to be called that"
        );
        assert_eq!(
            process_name(
                "postgres",
                &argv(&["postgres:", "writer", "process"]),
                false
            ),
            "postgres"
        );
        assert_eq!(
            process_name("kworker/0:1", &[], true),
            "[kworker/0:1]",
            "a kernel thread is written the way every tool writes it"
        );
        assert_eq!(
            process_name("cc1", &[], false),
            "cc1",
            "a program without a command line is still no kernel thread"
        );
        assert_eq!(process_name("odd", &argv(&["/"]), false), "odd");
    }

    #[test]
    fn accounts_are_read_from_the_passwd_file_and_the_first_name_wins() {
        let users = parse_passwd(
            "root:x:0:0:root:/root:/bin/bash\n\
             seeddesk:x:1000:1000:SeedDesk:/home/seeddesk:/bin/bash\n\
             other:x:1000:1000::/home/other:/bin/sh\n\
             broken\n\
             nouid:x:notanumber:0::/:/bin/false\n",
        );
        assert_eq!(users.get(&0).map(String::as_str), Some("root"));
        assert_eq!(users.get(&1000).map(String::as_str), Some("seeddesk"));
        assert_eq!(users.len(), 2);
    }

    #[test]
    fn sparse_online_cpus_keep_identity_capacity_and_recorded_process_shares() {
        let scratch = Directory::new("sparse-cpus");
        let at = Instant::now();
        let process = |ticks| {
            format!("1 (busybee) R 1 1 1 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 1 0 50 100 10 0")
        };
        scratch.write("1/stat", process(0));
        scratch.write("1/cmdline", "busybee");
        scratch.write("stat", "cpu 0 0 0 1000\ncpu3 0 0 0 500\ncpu0 0 0 0 500\n");
        let mut machine = MachineMonitor::with_root(scratch.path.as_path().to_owned());
        let mut foreground =
            Monitor::with_root(scratch.path.as_path().to_owned(), Path::new("/etc/passwd"));
        let mut recorder =
            Monitor::with_root(scratch.path.as_path().to_owned(), Path::new("/etc/passwd"));
        let first = machine.refresh_at(at);
        assert_eq!(first.processors(), 2);
        assert_eq!(first.core_ids, [0, 3]);
        assert_eq!(first.core_load, [None, None]);
        foreground.refresh_at(at, first.processors());
        recorder.refresh_at(at, first.processors());
        scratch.write("1/stat", process(100));
        scratch.write(
            "stat",
            "cpu 100 0 0 1100\ncpu3 0 0 0 600\ncpu0 100 0 0 500\n",
        );
        let second = machine.refresh_at(at + Duration::from_secs(1));
        assert_eq!(second.core_ids, [0, 3]);
        assert_eq!(second.core_load, [Some(1.0), Some(0.0)]);
        assert_eq!(second.cpu_load, Some(0.5));
        let front = foreground.refresh_at(at + Duration::from_secs(1), second.processors());
        let recorded = recorder.refresh_at(at + Duration::from_secs(1), second.processors());
        assert_eq!(front.rows[0].load, Some(0.5));
        // Task Manager's record tests publish this reading and read it back.
        assert_eq!(recorded.rows[0].load, Some(0.5));
        scratch.write("stat", "cpu 100 0 0 1200\ncpu3 0 0 0 700\n");
        machine.refresh_at(at + Duration::from_secs(2));
        scratch.write(
            "stat",
            "cpu 200 0 0 1300\ncpu3 0 0 0 800\ncpu0 200 0 0 500\n",
        );
        let readded = machine.refresh_at(at + Duration::from_secs(3));
        assert_eq!(readded.core_load, [None, Some(0.0)]);
    }

    #[test]
    fn core_identity_arrays_are_optional_for_contiguous_cpus_and_validated_for_sparse_ones() {
        let contiguous = Machine {
            core_load: vec![None, None],
            ..Machine::default()
        };
        assert!(!serde_json::to_string(&contiguous)
            .unwrap()
            .contains("core_ids"));
        for ids in [vec![0], vec![0, 0], vec![3, 0], vec![0, MAX_PROCESSORS]] {
            assert!(!Machine {
                core_ids: ids,
                ..contiguous.clone()
            }
            .plausible());
        }
        let sparse = Machine {
            core_ids: vec![0, 3],
            ..contiguous
        };
        assert!(sparse.plausible());
        assert_eq!(
            serde_json::from_str::<Machine>(&serde_json::to_string(&sparse).unwrap()).unwrap(),
            sparse
        );
    }

    #[test]
    fn two_readings_of_one_machine_work_out_what_it_has_been_doing() {
        let scratch = Directory::new("two-readings");
        scratch.write(
            "stat",
            "cpu  0 0 0 1000 0\ncpu0 0 0 0 500 0\ncpu1 0 0 0 500 0\n",
        );
        scratch.write("meminfo", "MemTotal: 1000 kB\nMemAvailable: 400 kB\n");
        scratch.write("uptime", "60.0 60.0\n");
        scratch.write("loadavg", "0.5 0.4 0.3 1/4 9\n");

        let mut monitor = MachineMonitor::with_root(scratch.path.as_path().to_owned());
        let first = monitor.refresh();
        assert_eq!(
            first.cpu_load, None,
            "the first reading of a machine has nothing to compare against"
        );
        assert_eq!(
            first.core_load,
            vec![None, None],
            "and neither has either of its processors"
        );
        assert_eq!(first.uptime, 60);
        assert_eq!(first.load_average, [0.5, 0.4, 0.3]);
        assert_eq!(first.processors(), 2);
        assert!(first.plausible());

        // One second of two processors is two hundred ticks, and half of them
        // were spent.
        scratch.write(
            "stat",
            "cpu  100 0 0 1100 0\ncpu0 100 0 0 500 0\ncpu1 0 0 0 600 0\n",
        );
        let second = monitor.refresh();
        assert_eq!(second.cpu_load, Some(0.5));
        assert_eq!(
            second.core_load[0],
            Some(1.0),
            "one processor did all of it"
        );
        assert_eq!(second.core_load[1], Some(0.0));
        assert_eq!(second.busy_ticks, 100);
        assert_eq!(second.running, 0);
        assert!(second.plausible());
    }

    #[test]
    fn a_reading_that_could_not_have_come_from_a_machine_is_refused() {
        let sane = Machine {
            load_average: [0.5, 0.4, 0.3],
            cpu_load: Some(0.5),
            core_load: vec![Some(0.25), None],
            ..Machine::default()
        };
        assert!(sane.plausible());
        assert!(
            !Machine {
                cpu_load: Some(1.5),
                ..sane.clone()
            }
            .plausible(),
            "no machine is more than fully busy"
        );
        assert!(!Machine {
            core_load: vec![Some(f64::NAN)],
            ..sane.clone()
        }
        .plausible());
        assert!(!Machine {
            load_average: [-1.0, 0.0, 0.0],
            ..sane.clone()
        }
        .plausible());
        assert!(!Machine {
            graphics: Graphics {
                adapters: 1,
                load: Some(0.5),
                memory: GraphicsMemory {
                    total: 100,
                    used: 101,
                },
                ..Graphics::default()
            },
            ..sane.clone()
        }
        .plausible());
        let mut inconsistent_graphics = sane.clone();
        inconsistent_graphics.graphics.load = Some(0.5);
        assert!(!inconsistent_graphics.plausible());
        let mut impossible_network = sane.clone();
        impossible_network.network.interfaces =
            u32::try_from(MAX_NETWORK_INTERFACES + 1).unwrap_or(u32::MAX);
        assert!(!impossible_network.plausible());
        let mut traffic_without_an_interface = sane.clone();
        traffic_without_an_interface.network.received_per_second = Some(1);
        assert!(!traffic_without_an_interface.plausible());
        assert!(
            !Machine {
                core_load: vec![Some(0.5); MAX_PROCESSORS + 1],
                ..sane
            }
            .plausible(),
            "and none has more processors than a machine can have"
        );
    }

    #[test]
    fn a_process_start_tick_becomes_its_wall_clock_launch_time() {
        let scratch = Directory::new("process-launch-time");
        scratch.write("stat", "cpu 1 0 0 9\nbtime 1700000000\n");
        scratch.write(
            "1/stat",
            "1 (init) S 0 0 0 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 250 0 2 0",
        );
        scratch.write("1/cmdline", "/sbin/init\0");

        let mut monitor =
            Monitor::with_root(scratch.path.as_path().to_owned(), Path::new("/etc/passwd"));
        let reading = monitor.refresh(1);
        assert_eq!(reading.rows.len(), 1);
        assert_eq!(reading.rows[0].process.start_ticks, 250);
        assert_eq!(
            reading.rows[0].process.started_at,
            Some(1_700_000_002),
            "two and a half seconds after boot is in the second two seconds after it"
        );
    }

    #[test]
    fn only_a_living_thread_of_the_kernels_own_is_written_as_one() {
        let scratch = Directory::new("kernel-threads");
        // A kernel worker, the same one once it has ended, and a compiler
        // whose parent has not collected it: none has a command line left.
        for (pid, comm, state, flags) in [
            (5, "kworker/0:1", 'I', 69_238_880),
            (6, "kworker/0:2", 'Z', 2_129_984),
            (7, "cc1", 'Z', 4_228_100),
            (8, "bash", 'S', 4_194_304),
        ] {
            scratch.write(
                format!("{pid}/stat"),
                format!(
                    "{pid} ({comm}) {state} 2 0 0 0 -1 {flags} 0 0 0 0 0 0 0 0 20 0 1 0 5 0 0 0"
                ),
            );
            scratch.write(format!("{pid}/cmdline"), "");
        }
        let mut rows =
            Monitor::with_root(scratch.path.as_path().to_owned(), Path::new("/etc/passwd"))
                .refresh(1)
                .rows;
        rows.sort_by_key(|row| row.process.pid);
        let said = rows
            .iter()
            .map(|row| {
                let process = &row.process;
                assert_eq!(process.command, process.name);
                (process.name.as_str(), process.kernel_thread)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            said,
            [
                ("[kworker/0:1]", true),
                ("kworker/0:2", false),
                ("cc1", false),
                ("bash", false),
            ]
        );
    }

    #[test]
    fn a_process_that_started_since_the_last_reading_is_charged_everything_it_has_spent() {
        let scratch = Directory::new("short-lived");
        let process = |pid: i32, ticks: u64, started: u64| {
            scratch.write(
                format!("{pid}/stat"),
                format!(
                    "{pid} (p{pid}) R 1 1 1 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 1 0 {started} 0 0 0"
                ),
            );
            scratch.write(format!("{pid}/cmdline"), format!("/usr/bin/p{pid}\0"));
        };
        scratch.write("uptime", "1000.25 3000.00\n");
        process(1, 500, 10);
        let mut monitor =
            Monitor::with_root(scratch.path.as_path().to_owned(), Path::new("/etc/passwd"));
        let taken = Instant::now();
        assert_eq!(monitor.refresh_at(taken, 2).rows[0].load, None);

        // One second later: a compiler started in the very tick the last
        // reading was taken in, one that has been running for longer and was
        // missed, and a number given out again to a new process.
        scratch.write("uptime", "1001.25 3001.00\n");
        process(1, 40, 100_050);
        process(20, 100, 100_025);
        process(21, 900, 100_024);
        let load = |table: &super::ProcessTable, pid: i32| {
            table
                .rows
                .iter()
                .find(|row| row.process.pid == pid)
                .expect("listed")
                .load
        };
        let second = monitor.refresh_at(taken + Duration::from_secs(1), 2);
        assert_eq!(load(&second, 20), Some(0.5), "one whole core of two");
        assert_eq!(
            load(&second, 1),
            Some(0.2),
            "a new process, not the old one"
        );
        assert_eq!(
            load(&second, 21),
            None,
            "its ticks may have been spent before the last reading"
        );

        // From then on it is compared with itself.
        scratch.write("uptime", "1002.25 3002.00\n");
        process(20, 150, 100_025);
        let third = monitor.refresh_at(taken + Duration::from_secs(2), 2);
        assert_eq!(load(&third, 20), Some(0.25));

        // Its history says the same: the compiler is the busiest there was.
        let history = crate::history::process_history(&second.rows, &[], false, false, false, None);
        assert_eq!(history.processes[0].pid, 20);
        assert_eq!(history.processes[0].cpu, Some(0.5));
    }

    #[test]
    fn a_process_is_charged_the_share_of_the_machine_it_took() {
        let scratch = Directory::new("process-share");
        let process = |ticks: u64, started: u64, pages: u64| {
            format!(
                "1 (busybee) R 1 1 1 0 -1 0 0 0 0 0 {} {} 0 0 20 0 4 0 {started} 100 {pages} 0",
                ticks / 2,
                ticks - ticks / 2
            )
        };
        scratch.write("1/stat", process(0, 50, 10));
        scratch.write("1/cmdline", "");
        scratch.write(
            "7/stat",
            "7 (kthread) S 2 0 0 0 -1 2097216 0 0 0 0 0 0 0 0 20 0 1 0 5 0 0 0",
        );
        scratch.write("7/cmdline", "");

        let mut monitor =
            Monitor::with_root(scratch.path.as_path().to_owned(), Path::new("/etc/passwd"));
        let taken = Instant::now();
        let first = monitor.refresh_at(taken, 2);
        assert_eq!(first.rows.len(), 2);
        assert!(
            first.rows.iter().all(|process| process.load.is_none()),
            "the first reading of a process has nothing to compare against"
        );
        assert_eq!(first.threads, 5, "four threads and one");

        // A second of two processors is two hundred ticks to give, and this
        // process took eighty of them.
        scratch.write("1/stat", process(80, 50, 10));
        let second = monitor.refresh_at(taken + Duration::from_secs(1), 2);
        let busy = second
            .rows
            .iter()
            .find(|process| process.process.pid == 1)
            .expect("the busy process");
        assert!(
            (busy.load_or_zero() - 0.4).abs() < 1.0e-9,
            "eighty of two hundred ticks is two fifths of the machine, not {:?}",
            busy.load
        );
        // An empty command line alone makes nothing a kernel thread.
        assert_eq!(busy.process.name, "busybee");
        assert_eq!(busy.process.command, "busybee");
        assert_eq!(busy.process.memory, 10 * own_page_size());

        // The same PID, started at a different moment, is a different process,
        // and the ticks the old one spent are not this one's.
        scratch.write("1/stat", process(4, 900, 10));
        let third = monitor.refresh_at(taken + Duration::from_secs(2), 2);
        let reused = third
            .rows
            .iter()
            .find(|process| process.process.pid == 1)
            .expect("the new process");
        assert_eq!(
            reused.load, None,
            "a reused PID does not inherit the last one's work"
        );
        let unchanged = third
            .rows
            .iter()
            .find(|process| process.process.pid == 7)
            .expect("the kernel thread");
        assert!(unchanged.process.kernel_thread);
        assert_eq!(unchanged.process.name, "[kthread]");
        assert_eq!(
            unchanged.load,
            Some(0.0),
            "and time really did pass, so a process that did nothing says so"
        );
    }

    #[test]
    fn machine_network_counters_are_attributed_once_to_any_cgroup() {
        let scratch = Directory::new("application-network");
        let process = |pid: i32, parent: i32, name: &str, started: u64| {
            let resident_pages = if pid == 12 { 20 } else { 2 };
            scratch.write(
                format!("{pid}/stat"),
                format!(
                    "{pid} ({name}) S {parent} 0 0 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 {started} 0 {resident_pages} 0"
                ),
            );
            scratch.write(format!("{pid}/cmdline"), format!("/usr/bin/{name}\0"));
        };
        process(11, 1, "browser", 250);
        process(12, 11, "renderer", 300);
        process(20, 1, "terminal", 500);
        let cgroup_root = scratch.join("cgroupfs");
        let service = cgroup_root.join("system.slice/web.service");
        let application =
            cgroup_root.join("user.slice/session-4.scope/seeddesk-applications/launch-8");
        fs::create_dir_all(&service).expect("the ordinary system service cgroup");
        fs::create_dir_all(&application).expect("the SeedDesk application cgroup");
        let service_id = fs::metadata(&service).expect("service metadata").ino();
        let application_id = fs::metadata(&application)
            .expect("application metadata")
            .ino();
        scratch.write("11/cgroup", "0::/system.slice/web.service\n");
        scratch.write("12/cgroup", "0::/system.slice/web.service\n");
        scratch.write(
            "20/cgroup",
            "0::/user.slice/session-4.scope/seeddesk-applications/launch-8\n",
        );
        let publication = scratch.join("application-network.json");
        scratch.write(
            "application-network.json",
            format!(r#"{{"schema":2,"sampled_monotonic_ns":1000000000,"available":true,"coverage":"machine","groups":[{{"cgroup_id":{service_id},"leader_pid":null,"leader_start_ticks":null,"received_bytes":1000,"sent_bytes":2000}},{{"cgroup_id":{application_id},"leader_pid":null,"leader_start_ticks":null,"received_bytes":100,"sent_bytes":200}}],"unassigned_received_bytes":0,"unassigned_sent_bytes":0}}"#),
        );

        let mut monitor = Monitor::with_sources(
            scratch.path.as_path().to_owned(),
            Path::new("/etc/passwd"),
            Some(publication),
            cgroup_root,
        );
        let at = Instant::now();
        let first = monitor.refresh_at(at, 1);
        assert!(
            !first.network_recorded,
            "one counter snapshot is not a rate"
        );
        assert!(first.rows.iter().all(|row| row.network.is_none()));

        scratch.write(
            "application-network.json",
            format!(r#"{{"schema":2,"sampled_monotonic_ns":3000000000,"available":true,"coverage":"machine","groups":[{{"cgroup_id":{service_id},"leader_pid":null,"leader_start_ticks":null,"received_bytes":5000,"sent_bytes":8000}},{{"cgroup_id":{application_id},"leader_pid":null,"leader_start_ticks":null,"received_bytes":100,"sent_bytes":200}}],"unassigned_received_bytes":0,"unassigned_sent_bytes":0}}"#),
        );
        let second = monitor.refresh_at(at + Duration::from_secs(1), 1);
        assert!(second.network_recorded);
        let row = |pid| {
            second
                .rows
                .iter()
                .find(|row| row.process.pid == pid)
                .expect("the process")
        };
        assert_eq!(row(11).network, None, "one cgroup is never counted twice");
        assert_eq!(
            row(12).network,
            Some(ProcessNetwork {
                received_per_second: 2000,
                sent_per_second: 3000,
            }),
            "an ordinary system service is represented by its largest resident process"
        );
        assert_eq!(row(20).network, Some(ProcessNetwork::default()));

        fs::remove_dir_all(scratch.join("11")).expect("the leader exits");
        scratch.write(
            "application-network.json",
            format!(r#"{{"schema":2,"sampled_monotonic_ns":4000000000,"available":true,"coverage":"machine","groups":[{{"cgroup_id":{service_id},"leader_pid":null,"leader_start_ticks":null,"received_bytes":7000,"sent_bytes":9000}},{{"cgroup_id":{application_id},"leader_pid":null,"leader_start_ticks":null,"received_bytes":100,"sent_bytes":200}}],"unassigned_received_bytes":0,"unassigned_sent_bytes":0}}"#),
        );
        let third = monitor.refresh_at(at + Duration::from_secs(2), 1);
        assert_eq!(
            third
                .rows
                .iter()
                .find(|row| row.process.pid == 12)
                .expect("the surviving child")
                .network,
            Some(ProcessNetwork {
                received_per_second: 2000,
                sent_per_second: 1000,
            }),
            "the surviving process represents a service after another member exits"
        );

        fs::remove_dir_all(scratch.join("12")).expect("the service exits");
        scratch.write(
            "application-network.json",
            format!(r#"{{"schema":2,"sampled_monotonic_ns":5000000000,"available":true,"coverage":"machine","groups":[{{"cgroup_id":{service_id},"leader_pid":null,"leader_start_ticks":null,"received_bytes":8000,"sent_bytes":11000}},{{"cgroup_id":{application_id},"leader_pid":null,"leader_start_ticks":null,"received_bytes":100,"sent_bytes":200}}],"unassigned_received_bytes":0,"unassigned_sent_bytes":0}}"#),
        );
        let fourth = monitor.refresh_at(at + Duration::from_secs(3), 1);
        assert_eq!(
            fourth.recent_network,
            vec![super::RecentNetworkProcess {
                pid: 12,
                name: "renderer".to_owned(),
                start_ticks: 300,
                network: ProcessNetwork {
                    received_per_second: 1000,
                    sent_per_second: 2000,
                },
            }],
            "a workload that exits between samples keeps its last known numeric identity"
        );
    }

    #[test]
    fn seeddesk_application_counter_fallback_keeps_the_same_rate_contract() {
        let scratch = Directory::new("application-network-fallback");
        let publication = scratch.join("application-network.json");
        scratch.write(
            "application-network.json",
            r#"{"schema":2,"sampled_monotonic_ns":1000000000,"available":true,"coverage":"seeddesk_applications","groups":[{"cgroup_id":77,"leader_pid":11,"leader_start_ticks":250,"received_bytes":1000,"sent_bytes":2000}],"unassigned_received_bytes":0,"unassigned_sent_bytes":0}"#,
        );
        let mut monitor = super::ApplicationNetworkMonitor::new(Some(publication));
        let first = monitor.refresh();
        assert!(!first.recorded);
        assert_eq!(first.groups.get(&77).and_then(|(_, rate)| *rate), None);

        scratch.write(
            "application-network.json",
            r#"{"schema":2,"sampled_monotonic_ns":3000000000,"available":true,"coverage":"seeddesk_applications","groups":[{"cgroup_id":77,"leader_pid":11,"leader_start_ticks":250,"received_bytes":5000,"sent_bytes":8000}],"unassigned_received_bytes":0,"unassigned_sent_bytes":0}"#,
        );
        let second = monitor.refresh();
        assert!(second.recorded);
        assert_eq!(
            second.groups.get(&77).and_then(|(_, rate)| *rate),
            Some(ProcessNetwork {
                received_per_second: 2000,
                sent_per_second: 3000,
            })
        );
    }

    #[test]
    fn unified_cgroup_identity_accepts_any_safe_machine_workload() {
        let scratch = Directory::new("cgroup-identity");
        let root = scratch.join("cgroupfs");
        let service = root.join("system.slice/example.service");
        fs::create_dir_all(&service).expect("the service cgroup");
        assert_eq!(
            unified_control_group_id(&root, "0::/system.slice/example.service\n"),
            Some(fs::metadata(service).expect("service metadata").ino())
        );
        for membership in [
            "1:name=systemd:/system.slice/example.service\n",
            "0::relative/path\n",
            "0::/../../etc\n",
            "broken\n",
        ] {
            assert_eq!(
                unified_control_group_id(&root, membership),
                None,
                "{membership:?}"
            );
        }
    }

    #[test]
    fn only_a_group_seeddesk_dedicated_cores_in_counts_as_dedicated_cores() {
        for (membership, dedicated) in [
            ("0::/seeddesk-dedicated-cores-3\n", true),
            ("0::/seeddesk-dedicated-cores-3/leaf\n", true),
            ("0::/user.slice/seeddesk-dedicated-cores-3\n", false),
            (
                "0::/user.slice/user-1000.slice/session-1.scope/launch-7\n",
                false,
            ),
            ("1:name=systemd:/seeddesk-dedicated-cores-3\n", false),
            ("0::/../seeddesk-dedicated-cores-3\n", false),
            ("0::/\n", false),
        ] {
            assert_eq!(
                super::dedicated_cores_group(membership).is_some(),
                dedicated,
                "{membership:?}"
            );
        }
    }

    #[test]
    fn a_dedicated_group_counts_whole_cores_rather_than_processors() {
        let scratch = Directory::new("dedicated-cores");
        for (pid, group) in [
            (11, "seeddesk-dedicated-cores-3"),
            (12, "seeddesk-dedicated-cores-3"),
            (13, "seeddesk-dedicated-cores-4"),
            (14, "user.slice"),
        ] {
            scratch.write(
                format!("{pid}/stat"),
                format!("{pid} (game) S 1 0 0 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 5 0 2 0"),
            );
            scratch.write(format!("{pid}/cgroup"), format!("0::/{group}\n"));
        }
        scratch.write(
            "cgroup/seeddesk-dedicated-cores-3/cpuset.cpus.effective",
            "2-3,10-11\n",
        );
        for (processor, siblings) in [(2, "2,10"), (3, "3,11"), (10, "2,10"), (11, "3,11")] {
            scratch.write(
                format!("cpu/cpu{processor}/topology/thread_siblings_list"),
                format!("{siblings}\n"),
            );
        }
        let mut monitor =
            Monitor::with_root(scratch.path.as_path().to_owned(), Path::new("/nowhere"));
        monitor.processor_root = scratch.join("cpu");
        let mut counted: Vec<_> = monitor
            .refresh(1)
            .rows
            .iter()
            .map(|row| {
                (
                    row.process.pid,
                    row.dedicated_cores,
                    row.dedicated_core_count,
                )
            })
            .collect();
        counted.sort_unstable();
        assert_eq!(
            counted,
            [
                (11, true, Some(2)),
                (12, true, Some(2)),
                (13, true, None),
                (14, false, None)
            ],
            "a group whose processors cannot be read has dedicated cores all the same"
        );
        for nonsense in ["", "x", "3-2", "0-99999999", "1,,2"] {
            assert_eq!(super::parse_processor_list(nonsense), None, "{nonsense:?}");
        }
    }

    #[test]
    fn a_window_that_has_not_been_told_how_many_processors_there_are_states_no_load() {
        let scratch = Directory::new("no-processors");
        scratch.write(
            "1/stat",
            "1 (init) S 0 0 0 0 -1 0 0 0 0 0 50 50 0 0 20 0 1 0 5 0 2 0",
        );
        scratch.write("1/cmdline", "/sbin/init\0");
        let mut monitor =
            Monitor::with_root(scratch.path.as_path().to_owned(), Path::new("/etc/passwd"));
        let taken = Instant::now();
        monitor.refresh_at(taken, 0);
        scratch.write(
            "1/stat",
            "1 (init) S 0 0 0 0 -1 0 0 0 0 0 90 90 0 0 20 0 1 0 5 0 2 0",
        );
        let second = monitor.refresh_at(taken + Duration::from_secs(1), 0);
        assert_eq!(
            second.rows[0].load, None,
            "a machine with no measured processors had no ticks to divide by, \
             which is not the same as a process that did nothing"
        );
    }

    #[test]
    fn a_process_that_ends_while_it_is_being_read_is_left_out_rather_than_guessed() {
        let scratch = Directory::new("vanishing");
        scratch.write(
            "1/stat",
            "1 (init) S 0 0 0 0 -1 0 0 0 0 0 1 1 0 0 20 0 1 0 5 0 2 0",
        );
        scratch.write("1/cmdline", "/sbin/init\0");
        // A directory with no stat file is a process that went away between the
        // listing and the reading.
        fs::create_dir_all(scratch.join("999")).expect("a scratch directory");
        // And something in /proc that is not a process at all is not one.
        scratch.write(
            "self/stat",
            "1 (init) S 0 0 0 0 -1 0 0 0 0 0 1 1 0 0 20 0 1 0 5 0 2 0",
        );

        let mut monitor =
            Monitor::with_root(scratch.path.as_path().to_owned(), Path::new("/etc/passwd"));
        let reading = monitor.refresh(2);
        assert_eq!(reading.rows.len(), 1);
        assert_eq!(reading.rows[0].process.name, "init");
        assert_eq!(reading.rows[0].process.command, "/sbin/init");
    }

    #[test]
    fn a_very_long_command_line_is_cut_where_a_character_starts() {
        let scratch = Directory::new("long-command");
        let arguments = "ä".repeat(600).replace('ä', "ä\0");
        scratch.write(
            "1/stat",
            "1 (long) S 0 0 0 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 5 0 0 0",
        );
        scratch.write("1/cmdline", &arguments);
        let mut monitor =
            Monitor::with_root(scratch.path.as_path().to_owned(), Path::new("/etc/passwd"));
        let reading = monitor.refresh(2);
        let command = &reading.rows[0].process.command;
        assert!(command.len() <= 512, "{} bytes", command.len());
        assert!(command
            .chars()
            .all(|character| character == 'ä' || character == ' '));
    }

    #[test]
    fn only_the_beginning_of_a_megabyte_command_line_is_read() {
        let scratch = Directory::new("megabyte-command");
        scratch.write(
            "1/stat",
            "1 (aaaa) S 0 0 0 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 5 0 0 0",
        );
        // Tests the 4096-byte `cmdline` read cap: `real-name` sits past byte 5000, so capped reads
        // see only `a`s (matching `comm` `aaaa`) instead of falling back to `aaaa`.
        let mut cmdline = format!("/usr/bin/{}/real-name\0", "a".repeat(5000)).into_bytes();
        cmdline.resize(1024 * 1024, b'b');
        scratch.write("1/cmdline", &cmdline);
        let mut monitor =
            Monitor::with_root(scratch.path.as_path().to_owned(), Path::new("/etc/passwd"));
        let reading = monitor.refresh(2);
        let process = &reading.rows[0].process;
        assert_eq!(process.name, "a".repeat(255));
        assert!(
            process.command.len() <= 512,
            "{} bytes",
            process.command.len()
        );
        assert!(process.command.starts_with("/usr/bin/aaaa"));
    }

    #[test]
    fn a_name_is_never_longer_than_a_file_name_can_be() {
        let name = process_name("aaaa", &[format!("/usr/bin/{}", "a".repeat(1000))], false);
        assert_eq!(name, "a".repeat(255));
        // Two-byte characters are cut where one starts, not in the middle.
        let name = process_name("ä", &["ä".repeat(600)], false);
        assert_eq!(name, "ä".repeat(127));
    }

    #[test]
    fn this_machine_can_be_read_and_this_test_is_one_of_the_processes_on_it() {
        let machine = MachineMonitor::new(crate::storage::Monitor::without_provider()).refresh();
        assert!(machine.memory.total > 0, "this machine has some memory");
        assert!(machine.processors() > 0, "and some processors");
        assert!(
            machine.busy_ticks / TICKS_PER_SECOND <= machine.uptime * 4096,
            "the machine cannot have spent more processor time than it has existed for"
        );
        assert!(machine.plausible());

        let reading = Monitor::new().refresh(machine.processors());
        assert!(
            !reading.rows.is_empty(),
            "a machine running this test is running at least one process"
        );
        let own = i32::try_from(std::process::id()).expect("a PID fits in an i32");
        let found = reading
            .rows
            .iter()
            .find(|process| process.process.pid == own)
            .expect("this test's own process");
        assert!(
            !found.process.name.is_empty(),
            "and it has a name to show for itself"
        );
        assert!(found.process.threads >= 1);
        assert!(
            found.process.started_at.is_some(),
            "and /proc says when it was launched"
        );
    }

    /// The broker's document, as it publishes one: pid, start, the three
    /// storage counters and the waiting ticks.
    fn process_io(
        sampled_ns: u64,
        delay: bool,
        processes: &[(i32, u64, u64, u64, u64, u64)],
    ) -> String {
        let rows = processes
            .iter()
            .map(|(pid, start, read, written, cancelled, ticks)| {
                format!(
                    r#"{{"pid":{pid},"start_ticks":{start},"read_bytes":{read},"write_bytes":{written},"cancelled_write_bytes":{cancelled},"blkio_delay_ticks":{ticks}}}"#
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!(
            r#"{{"schema":1,"sampled_monotonic_ns":{sampled_ns},"available":true,"delay_accounting":{delay},"clock_ticks_per_second":100,"processes":[{rows}]}}"#
        )
    }

    fn at(monitor: &mut ProcessIoMonitor, now_ns: u64) -> super::ProcessIoRates {
        let document = monitor.read();
        monitor.refresh_at(document, now_ns)
    }

    fn census(sampled_ns: u64, written: u64) -> Option<super::ProcessIoDocument> {
        serde_json::from_str(&process_io(sampled_ns, true, &[(30, 4, 0, written, 0, 0)])).ok()
    }

    const SECOND: u64 = 1_000_000_000;

    #[test]
    fn a_census_that_stops_being_replaced_expires_after_the_allowed_age() {
        let mut monitor = ProcessIoMonitor::new(None);
        assert!(!monitor.refresh_at(census(SECOND, 0), SECOND).recorded);
        let busy = monitor.refresh_at(census(2 * SECOND, 4 << 20), 2 * SECOND);
        assert!(busy.recorded && busy.stale.is_none());
        let rate = busy.processes.get(&(30, 4)).copied();
        assert_eq!(rate.map(|disk| disk.written_per_second), Some(4 << 20));
        // Found again, as unaligned reads find it, up to the exact bound.
        for now in [
            2 * SECOND + 1,
            3 * SECOND,
            2 * SECOND + super::PROCESS_IO_MAX_AGE_NS,
        ] {
            let again = monitor.refresh_at(census(2 * SECOND, 4 << 20), now);
            assert!(again.recorded && again.stale.is_none(), "{now}");
            assert_eq!(again.processes.get(&(30, 4)).copied(), rate);
        }
        let expired_at = 2 * SECOND + super::PROCESS_IO_MAX_AGE_NS + 1;
        let expired = monitor.refresh_at(census(2 * SECOND, 4 << 20), expired_at);
        assert!(!expired.recorded && expired.processes.is_empty());
        assert_eq!(
            expired.stale,
            Some(Duration::from_nanos(super::PROCESS_IO_MAX_AGE_NS + 1))
        );
        let mut rows = vec![ProcessReading {
            process: Process {
                pid: 30,
                start_ticks: 4,
                ..Process::default()
            },
            load: Some(0.5),
            ..ProcessReading::default()
        }];
        attribute_process_io(&mut rows, &expired);
        assert_eq!(rows[0].disk, None, "unknown, not an idle zero");
        // The recorder writes no disk culprit for the interval, while the
        // process's other figures go on being recorded.
        let history = crate::history::process_history(&rows, &[], false, false, false, None);
        assert_eq!((history.disk_total, history.disk_wait_total), (None, None));
        let process = history
            .processes
            .iter()
            .find(|process| process.pid == 30)
            .expect("the busy process is still recorded");
        assert_eq!(process.cpu, Some(0.5));
        assert_eq!(
            (process.disk_read, process.disk_written, process.disk_waited),
            (None, None, None)
        );
        let later = monitor.refresh_at(census(2 * SECOND, 4 << 20), 60 * SECOND);
        assert!(!later.recorded);
        assert_eq!(later.stale, Some(Duration::from_secs(58)));
    }

    #[test]
    fn a_recovered_census_starts_a_new_baseline_before_stating_rates() {
        let mut monitor = ProcessIoMonitor::new(None);
        monitor.refresh_at(census(SECOND, 0), SECOND);
        monitor.refresh_at(census(2 * SECOND, 1 << 20), 2 * SECOND);
        assert!(monitor
            .refresh_at(census(2 * SECOND, 1 << 20), 30 * SECOND)
            .stale
            .is_some());
        // The first fresh census after expiry is a baseline only: no rate is
        // worked out across the gap.
        let first = monitor.refresh_at(census(31 * SECOND, 50 << 20), 31 * SECOND);
        assert!(!first.recorded && first.stale.is_none());
        let next = monitor.refresh_at(census(32 * SECOND, 51 << 20), 32 * SECOND);
        assert!(next.recorded);
        assert_eq!(
            next.processes
                .get(&(30, 4))
                .map(|disk| disk.written_per_second),
            Some(1 << 20)
        );
    }

    #[test]
    fn a_window_that_missed_the_gap_still_takes_a_fresh_census_as_a_baseline() {
        let mut monitor = ProcessIoMonitor::new(None);
        monitor.refresh_at(census(SECOND, 0), SECOND);
        assert!(
            monitor
                .refresh_at(census(2 * SECOND, 1 << 20), 2 * SECOND)
                .recorded
        );
        // Nothing read the census for a minute; the broker went on publishing.
        let fresh = monitor.refresh_at(census(62 * SECOND, 90 << 20), 62 * SECOND);
        assert!(!fresh.recorded && fresh.stale.is_none());
        assert!(
            monitor
                .refresh_at(census(63 * SECOND, 91 << 20), 63 * SECOND)
                .recorded
        );
    }

    #[test]
    fn a_census_from_the_future_or_from_before_the_last_one_is_not_a_rate() {
        let mut monitor = ProcessIoMonitor::new(None);
        monitor.refresh_at(census(SECOND, 0), SECOND);
        monitor.refresh_at(census(2 * SECOND, 1 << 20), 2 * SECOND);
        let future = monitor.refresh_at(census(10 * SECOND, 9 << 20), 3 * SECOND);
        assert!(!future.recorded && future.processes.is_empty() && future.stale.is_none());
        // The baseline went with it.
        assert!(
            !monitor
                .refresh_at(census(3 * SECOND, 2 << 20), 3 * SECOND)
                .recorded
        );
        assert!(
            monitor
                .refresh_at(census(4 * SECOND, 3 << 20), 4 * SECOND)
                .recorded
        );
        let regressed = monitor.refresh_at(census(3 * SECOND + 1, 0), 4 * SECOND);
        assert!(!regressed.recorded, "an earlier census is a new baseline");
        assert!(
            monitor
                .refresh_at(census(4 * SECOND + 1, 1 << 20), 4 * SECOND + 1)
                .recorded
        );
        // A broker saying it has no accounting still forgets everything.
        assert!(!monitor.refresh_at(None, 5 * SECOND).recorded);
        assert!(
            !monitor
                .refresh_at(census(5 * SECOND, 2 << 20), 5 * SECOND)
                .recorded
        );
    }

    #[test]
    fn storage_use_is_the_change_between_two_broker_readings_by_process_identity() {
        let scratch = Directory::new("process-io");
        let publication = scratch.join("process-io-v1.json");
        let mut monitor = ProcessIoMonitor::new(Some(publication.clone()));
        scratch.write(
            "process-io-v1.json",
            process_io(
                1_000_000_000,
                true,
                &[(10, 5, 4096, 1 << 20, 0, 10), (11, 7, 0, 0, 0, 3)],
            ),
        );
        let first = at(&mut monitor, 1_000_000_000);
        assert!(!first.recorded, "one reading states no rate yet");

        scratch.write(
            "process-io-v1.json",
            process_io(
                3_000_000_000,
                true,
                &[
                    // Read 8 KiB and wrote 4 MiB, 1 MiB of which it cancelled,
                    // and its threads waited 1.5 seconds, over two seconds.
                    (10, 5, 12_288, 5 << 20, 1 << 20, 160),
                    // The same pid started again: a new process from zero.
                    (11, 9, 0, 2 << 20, 0, 0),
                    // Not in the previous document: it had used nothing yet.
                    (12, 8, 2 << 20, 0, 0, 20),
                ],
            ),
        );
        let second = at(&mut monitor, 3_000_000_000);
        assert!(second.recorded && second.waited);
        assert_eq!(
            second.processes.get(&(10, 5)),
            Some(&ProcessDisk {
                read_per_second: 4096,
                written_per_second: (3 << 20) / 2,
                waited: Some(0.75),
            })
        );
        assert_eq!(
            second
                .processes
                .get(&(11, 9))
                .map(|disk| disk.written_per_second),
            Some(1 << 20)
        );
        assert_eq!(
            second.processes.get(&(11, 7)),
            None,
            "the earlier process of that pid is gone"
        );
        assert_eq!(
            second
                .processes
                .get(&(12, 8))
                .map(|disk| disk.read_per_second),
            Some(1 << 20)
        );

        let again = at(&mut monitor, 3_500_000_000);
        assert_eq!(
            again.processes, second.processes,
            "a window that reads the same document twice still shows its interval"
        );

        scratch.write(
            "process-io-v1.json",
            process_io(
                4_000_000_000,
                false,
                &[(10, 5, 12_288, 6 << 20, 1 << 20, 160)],
            ),
        );
        let unwaited = at(&mut monitor, 4_000_000_000);
        assert!(unwaited.recorded && !unwaited.waited);
        assert_eq!(
            unwaited.processes.get(&(10, 5)),
            Some(&ProcessDisk {
                read_per_second: 0,
                written_per_second: 1 << 20,
                waited: None,
            }),
            "without delay accounting nothing is said about waiting"
        );

        scratch.write(
            "process-io-v1.json",
            r#"{"schema":1,"sampled_monotonic_ns":5000000000,"available":false,"delay_accounting":false,"clock_ticks_per_second":100,"processes":[]}"#,
        );
        assert!(
            !at(&mut monitor, 5_000_000_000).recorded,
            "a broker without accounting records nothing"
        );
    }

    #[test]
    fn every_row_takes_its_own_processes_storage_use_and_idle_rows_read_zero() {
        let scratch = Directory::new("process-io-rows");
        let mut monitor = ProcessIoMonitor::new(Some(scratch.join("io.json")));
        scratch.write(
            "io.json",
            process_io(1_000_000_000, true, &[(20, 1, 0, 0, 0, 0)]),
        );
        at(&mut monitor, 1_000_000_000);
        scratch.write(
            "io.json",
            process_io(2_000_000_000, true, &[(20, 1, 0, 1000, 0, 50)]),
        );
        let rates = at(&mut monitor, 2_000_000_000);
        let row = |pid: i32, start_ticks: u64| ProcessReading {
            process: Process {
                pid,
                start_ticks,
                ..Process::default()
            },
            ..ProcessReading::default()
        };
        let mut rows = vec![row(20, 1), row(20, 2), row(21, 1)];
        attribute_process_io(&mut rows, &rates);
        assert_eq!(
            rows[0].disk,
            Some(ProcessDisk {
                read_per_second: 0,
                written_per_second: 1000,
                waited: Some(0.5),
            })
        );
        let idle = Some(ProcessDisk {
            waited: Some(0.0),
            ..ProcessDisk::default()
        });
        assert_eq!(
            rows[1].disk, idle,
            "a reused pid is not the process that wrote"
        );
        assert_eq!(rows[2].disk, idle);

        let mut unrecorded = vec![row(20, 1)];
        attribute_process_io(&mut unrecorded, &ProcessIoMonitor::new(None).refresh());
        assert_eq!(unrecorded[0].disk, None);
    }
}
