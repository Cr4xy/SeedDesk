//! The single CPU reserve and memory-headroom rule used by both launch paths.
//! Compiled into the controller and the installed native holder.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};
const CPU_SYSFS_ROOT: &str = "/sys/devices/system/cpu";
const ROOT_EFFECTIVE_CPU_LIST: &str = "/sys/fs/cgroup/cpuset.cpus.effective";
const FOREGROUND_CORE_FRACTION: usize = 4;
const HOST_MEMORY_INFORMATION: &str = "/proc/meminfo";
const MIB: u64 = 1 << 20;
pub const BACKGROUND_WORK_DESKTOP_HEADROOM_BYTES: u64 = 16 << 30;
/// The enrollment leaf `work` holds what drives the jobs rather than the jobs
/// themselves: chat agents, their tool commands and the gates' own drivers.
/// Each job's group keeps the kernel's default weight of 100 and a VM
/// guest's group 1000. At 100 the whole leaf counted as one job among dozens,
/// so while the pool kept the worker CPUs full every agent and gate driver
/// waited for CPU a tenth of the time. It uses little CPU but waits on every
/// answer, so it now outweighs a compilation; it stays below a guest, whose
/// vCPUs must still run promptly. The desktop is unaffected: the whole group
/// remains idle-class beside it.
pub const BACKGROUND_WORK_LEAF_CPU_WEIGHT: u32 = 500;
type Result<T> = io::Result<T>;
trait Context<T> {
    fn with_context(self, message: impl FnOnce() -> String) -> Result<T>;
    fn context(self, message: &str) -> Result<T>
    where
        Self: Sized,
    {
        self.with_context(|| message.to_owned())
    }
}
impl<T, E: std::fmt::Display> Context<T> for std::result::Result<T, E> {
    fn with_context(self, message: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|e| io::Error::other(format!("{}: {e}", message())))
    }
}
impl<T> Context<T> for Option<T> {
    fn with_context(self, message: impl FnOnce() -> String) -> Result<T> {
        self.ok_or_else(|| io::Error::other(message()))
    }
}
macro_rules! bail { ($($arg:tt)*) => { return Err(io::Error::other(format!($($arg)*))) } }
macro_rules! ensure { ($condition:expr, $($arg:tt)*) => { if !$condition { bail!($($arg)*); } } }
/// The host CPUs left to ordinary work and those on which Mutator work may
/// run. CPU sets always contain complete SMT cores.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackgroundCpuPartition {
    pub(crate) schedulable: BTreeSet<u32>,
    pub(crate) background: BTreeSet<u32>,
}

impl BackgroundCpuPartition {
    pub fn background_cpu_list(&self) -> String {
        format_cpu_list(&self.background)
    }
}

/// One physical core of the machine: every CPU of it, and the last-level
/// cache it shares with the cores around it.
#[derive(Clone, Debug)]
pub struct PhysicalCore {
    pub cpus: BTreeSet<u32>,
    pub last_level_cache: BTreeSet<u32>,
    pub last_level_cache_bytes: u64,
}

/// Derive a deterministic CPU partition from the kernel's effective CPU set
/// and topology. One quarter of the physical cores, never more than half, is
/// reserved for ordinary work, taken from a single last-level cache domain and
/// preferring the domain with the most capacity. A one-core machine cannot be
/// partitioned and relies on idle scheduling alone.
pub fn background_cpu_partition() -> Result<BackgroundCpuPartition> {
    background_cpu_partition_from(
        Path::new(CPU_SYSFS_ROOT),
        Path::new(ROOT_EFFECTIVE_CPU_LIST),
    )
}

/// The machine's physical cores, each with every CPU of it that is in
/// `schedulable`, ordered by their lowest CPU. Every CPU of `schedulable`
/// belongs to exactly one of them.
pub fn physical_cores(cpu_root: &Path, schedulable: &BTreeSet<u32>) -> Result<Vec<PhysicalCore>> {
    let mut cores = BTreeMap::<Vec<u32>, PhysicalCore>::new();
    for cpu in schedulable {
        let cpu_directory = cpu_root.join(format!("cpu{cpu}"));
        let mut siblings = read_cpu_list(
            &cpu_directory.join("topology/thread_siblings_list"),
            &format!("SMT siblings for CPU {cpu}"),
        )?;
        siblings.retain(|sibling| schedulable.contains(sibling));
        ensure!(
            siblings.contains(cpu),
            "CPU {cpu} is absent from its effective SMT sibling set"
        );
        let (last_level_cache, last_level_cache_bytes) =
            last_level_cache(&cpu_directory, schedulable)?.unwrap_or_else(|| {
                // A virtual CPU may publish no cache topology. Treating the
                // effective machine as one domain keeps the reserve bounded
                // and still preserves complete SMT cores.
                (schedulable.clone(), 0)
            });
        ensure!(
            siblings.is_subset(&last_level_cache),
            "CPU {cpu}'s last-level cache does not contain its complete SMT core"
        );
        let key = siblings.iter().copied().collect::<Vec<_>>();
        match cores.entry(key) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(PhysicalCore {
                    cpus: siblings,
                    last_level_cache,
                    last_level_cache_bytes,
                });
            }
            std::collections::btree_map::Entry::Occupied(entry) => {
                let existing = entry.get();
                ensure!(
                    existing.last_level_cache == last_level_cache
                        && existing.last_level_cache_bytes == last_level_cache_bytes,
                    "one SMT core reports inconsistent last-level cache topology"
                );
            }
        }
    }
    let cores = cores.into_values().collect::<Vec<_>>();
    let covered = cores
        .iter()
        .flat_map(|core| core.cpus.iter().copied())
        .collect::<BTreeSet<_>>();
    ensure!(
        covered == *schedulable,
        "the host CPU topology does not cover its effective CPU set"
    );
    Ok(cores)
}

pub fn background_cpu_partition_from(
    cpu_root: &Path,
    effective_cpu_list: &Path,
) -> Result<BackgroundCpuPartition> {
    let schedulable = read_cpu_list(effective_cpu_list, "effective host CPU list")?;
    ensure!(!schedulable.is_empty(), "the host has no effective CPU");
    let cores = physical_cores(cpu_root, &schedulable)?;

    if cores.len() == 1 {
        return Ok(BackgroundCpuPartition {
            background: schedulable.clone(),
            schedulable,
        });
    }

    // The reserve is sized from measured foreground demand, not from the
    // shape of the machine: the desktop broker, the visible Mutator, and the
    // ordinary applications together want a small number of cores. Reserving
    // a whole cache domain would cost half of a two-domain machine's build
    // capacity around the clock to protect work that never asks for it.
    let target = cores
        .len()
        .div_ceil(FOREGROUND_CORE_FRACTION)
        .min(cores.len() / 2);
    let mut domains = BTreeMap::<Vec<u32>, (u64, BTreeSet<usize>)>::new();
    for (index, core) in cores.iter().enumerate() {
        let key = core.last_level_cache.iter().copied().collect::<Vec<_>>();
        let domain = domains
            .entry(key)
            .or_insert((core.last_level_cache_bytes, BTreeSet::new()));
        ensure!(
            domain.0 == core.last_level_cache_bytes,
            "one last-level cache domain reports inconsistent capacity"
        );
        domain.1.insert(index);
    }
    let mut domains = domains.into_iter().collect::<Vec<_>>();
    domains.sort_by(
        |(left_cpus, (left_size, _)), (right_cpus, (right_size, _))| {
            right_size
                .cmp(left_size)
                .then_with(|| left_cpus.cmp(right_cpus))
        },
    );

    // Draw the whole reserve from one cache domain, preferring the domain
    // with the most capacity, so foreground work shares a last-level cache
    // with as few compiler processes as the machine allows.
    let mut reserved_cores = BTreeSet::new();
    for (_, (_, domain_cores)) in &domains {
        if domain_cores.len() >= target {
            reserved_cores = domain_cores.iter().copied().take(target).collect();
            break;
        }
    }
    // Every cache domain on this machine is smaller than the reserve, so it
    // has to span them. The lowest-numbered cores keep the choice stable.
    if reserved_cores.is_empty() {
        reserved_cores = (0..target).collect();
    }
    ensure!(
        reserved_cores.len() == target,
        "could not retain the whole foreground CPU reserve"
    );

    let reserved = reserved_cores
        .into_iter()
        .flat_map(|index| cores[index].cpus.iter().copied())
        .collect::<BTreeSet<_>>();
    let background = schedulable
        .difference(&reserved)
        .copied()
        .collect::<BTreeSet<_>>();
    ensure!(
        !background.is_empty(),
        "foreground CPU reservation left no CPU for background work"
    );
    Ok(BackgroundCpuPartition {
        schedulable,
        background,
    })
}

fn last_level_cache(
    cpu_directory: &Path,
    schedulable: &BTreeSet<u32>,
) -> Result<Option<(BTreeSet<u32>, u64)>> {
    let cache_directory = cpu_directory.join("cache");
    let entries = match fs::read_dir(&cache_directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("read CPU cache topology"),
    };
    let mut best: Option<(u32, u64, BTreeSet<u32>)> = None;
    for entry in entries {
        let path = entry.context("read CPU cache topology entry")?.path();
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("index"))
        {
            continue;
        }
        let cache_type = fs::read_to_string(path.join("type"))
            .with_context(|| format!("read cache type from {}", path.display()))?;
        if !matches!(cache_type.trim(), "Data" | "Unified") {
            continue;
        }
        let level = fs::read_to_string(path.join("level"))
            .with_context(|| format!("read cache level from {}", path.display()))?
            .trim()
            .parse::<u32>()
            .with_context(|| format!("parse cache level from {}", path.display()))?;
        let size = parse_cache_size(
            fs::read_to_string(path.join("size"))
                .with_context(|| format!("read cache size from {}", path.display()))?
                .trim(),
        )
        .with_context(|| format!("parse cache size from {}", path.display()))?;
        let mut shared = read_cpu_list(
            &path.join("shared_cpu_list"),
            &format!("shared CPU list from {}", path.display()),
        )?;
        shared.retain(|cpu| schedulable.contains(cpu));
        if shared.is_empty() {
            continue;
        }
        let replace = best
            .as_ref()
            .is_none_or(|(best_level, best_size, _)| (level, size) > (*best_level, *best_size));
        if replace {
            best = Some((level, size, shared));
        }
    }
    Ok(best.map(|(_, size, shared)| (shared, size)))
}

pub fn parse_cache_size(value: &str) -> Result<u64> {
    let split = value
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(value.len());
    let amount = value[..split]
        .parse::<u64>()
        .context("cache size is not an integer")?;
    let multiplier = match value[split..].trim() {
        "" => 1,
        "K" | "k" => 1024,
        "M" | "m" => 1024 * 1024,
        "G" | "g" => 1024 * 1024 * 1024,
        suffix => bail!("cache size has unsupported suffix {suffix:?}"),
    };
    amount
        .checked_mul(multiplier)
        .context("cache size overflows bytes")
}

pub fn read_cpu_list(path: &Path, description: &str) -> Result<BTreeSet<u32>> {
    let document = fs::read_to_string(path).with_context(|| format!("read {description}"))?;
    parse_cpu_list(&document).with_context(|| format!("parse {description}"))
}

pub fn parse_cpu_list(document: &str) -> Result<BTreeSet<u32>> {
    let mut cpus = BTreeSet::new();
    for component in document.trim().split(',') {
        ensure!(
            !component.is_empty(),
            "CPU list contains an empty component"
        );
        let mut bounds = component.split('-');
        let first = bounds
            .next()
            .context("CPU list component has no beginning")?
            .parse::<u32>()
            .context("CPU list component has an invalid beginning")?;
        let last = bounds
            .next()
            .map(str::parse::<u32>)
            .transpose()
            .context("CPU list component has an invalid end")?
            .unwrap_or(first);
        ensure!(
            bounds.next().is_none() && first <= last,
            "CPU list contains an invalid range"
        );
        ensure!(
            last - first <= 1_048_576,
            "CPU list range is unreasonably large"
        );
        cpus.extend(first..=last);
    }
    ensure!(!cpus.is_empty(), "CPU list is empty");
    Ok(cpus)
}

pub fn format_cpu_list(cpus: &BTreeSet<u32>) -> String {
    let mut ranges = Vec::new();
    let mut iterator = cpus.iter().copied().peekable();
    while let Some(first) = iterator.next() {
        let mut last = first;
        while iterator.peek().is_some_and(|next| *next == last + 1) {
            last = iterator.next().expect("peeked CPU exists");
        }
        if first == last {
            ranges.push(first.to_string());
        } else {
            ranges.push(format!("{first}-{last}"));
        }
    }
    ranges.join(",")
}

/// The memory ceiling (`MemoryHigh`) of the background group on this host.
pub fn background_work_memory_high() -> Result<u64> {
    let document = fs::read_to_string(HOST_MEMORY_INFORMATION)
        .context("read how much memory this host has")?;
    Ok(background_work_memory_high_for(physical_memory_bytes(
        &document,
    )?))
}

/// The ceiling on a host with `total` bytes of memory: all of it but the
/// desktop's headroom, and never more than half of it on a small machine,
/// rounded down to whole mebibytes so the kernel keeps it exactly.
pub fn background_work_memory_high_for(total: u64) -> u64 {
    let headroom = BACKGROUND_WORK_DESKTOP_HEADROOM_BYTES.min(total / 2);
    (total - headroom) / MIB * MIB
}

pub fn physical_memory_bytes(document: &str) -> Result<u64> {
    let line = document
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))
        .context("the host's memory information has no MemTotal")?;
    let mut fields = line.split_ascii_whitespace();
    let amount = fields
        .next()
        .and_then(|amount| amount.parse::<u64>().ok())
        .filter(|amount| *amount > 0)
        .context("the host's MemTotal is not a positive number")?;
    ensure!(
        fields.next() == Some("kB") && fields.next().is_none(),
        "the host's MemTotal is not counted in kB"
    );
    amount
        .checked_mul(1024)
        .context("the host's MemTotal overflows a byte count")
}

/// What every child of the background group gets of its own: memory
/// accounting, from which a job's memory is read, and CPU control, through
/// which the desktop user's job pool weighs one job's share of the group's
/// CPU time against another's (a VM guest's vCPUs ahead of a compilation).
/// The group's own idle class, CPU set and limits stay above every child.
const BACKGROUND_WORK_CHILD_CONTROLLERS: [(&str, &str); 2] =
    [("memory", "memory accounting"), ("cpu", "CPU control")];

/// Hand the desktop user the group's subtree, as the system manager hands a
/// delegated group to a unit's own user: memory accounting and CPU control
/// for every child of the group, and the right to create children and move
/// processes that are already in the group between them.
///
/// Each child also gets I/O accounting of its own wherever the kernel offers
/// the group the `io` controller, which is how the Test Worker Pool counts
/// what one job read and wrote and the broker's performance snapshot what
/// each job wrote this minute. That half is observation only and best
/// effort: a kernel that refuses it leaves those counters absent, and the
/// group is delegated all the same.
///
/// The group's own limits and its enrollment leaf stay root's, so nothing
/// below the group can loosen them, and the user can move nothing into the
/// group from outside it: only the broker enrolls.
pub fn delegate_background_work_group(group: &Path, session_uid: u32) -> Result<()> {
    let subtree = group.join("cgroup.subtree_control");
    for (controller, description) in BACKGROUND_WORK_CHILD_CONTROLLERS {
        let enabled = fs::read_to_string(&subtree)
            .context("read which controllers background work's children have")?;
        if lists_controller(&enabled, controller) {
            continue;
        }
        fs::OpenOptions::new()
            .write(true)
            .open(&subtree)
            .and_then(|mut file| {
                std::io::Write::write_all(&mut file, format!("+{controller}").as_bytes())
            })
            .with_context(|| {
                format!("give background work's children {description} of their own")
            })?;
        let enabled = fs::read_to_string(&subtree)
            .context("read back which controllers background work's children have")?;
        ensure!(
            lists_controller(&enabled, controller),
            "background work's children have no {description}: its group enables {:?}",
            enabled.trim()
        );
    }
    enable_io_accounting(group);
    for path in [group.to_path_buf(), group.join("cgroup.procs")] {
        std::os::unix::fs::chown(&path, Some(session_uid), None).with_context(|| {
            format!(
                "hand {} to the desktop user so it can give each job a group of its own",
                path.display()
            )
        })?;
    }
    Ok(())
}

/// Weigh the enrollment leaf `work` against the job groups beside it
/// (`BACKGROUND_WORK_LEAF_CPU_WEIGHT`), once its parent gives children CPU
/// control. A leaf without its own `cpu.weight` has no CPU control to weigh,
/// and is left as it is.
pub fn weigh_background_work_leaf(group: &Path) -> Result<()> {
    let weight = group.join("work").join("cpu.weight");
    if !weight.exists() {
        return Ok(());
    }
    fs::OpenOptions::new()
        .write(true)
        .open(&weight)
        .and_then(|mut file| {
            std::io::Write::write_all(
                &mut file,
                BACKGROUND_WORK_LEAF_CPU_WEIGHT.to_string().as_bytes(),
            )
        })
        .context("weigh the background work leaf against the jobs beside it")?;
    let written =
        fs::read_to_string(&weight).context("read back the background work leaf's weight")?;
    ensure!(
        written.trim() == BACKGROUND_WORK_LEAF_CPU_WEIGHT.to_string(),
        "the background work leaf's weight is {:?}, not {BACKGROUND_WORK_LEAF_CPU_WEIGHT}",
        written.trim()
    );
    Ok(())
}

/// Give the group's children I/O accounting where the group itself has the
/// `io` controller; whether it did is read back from the file, never assumed.
pub fn enable_io_accounting(group: &Path) -> bool {
    let subtree = group.join("cgroup.subtree_control");
    let enabled = |path: &Path| {
        fs::read_to_string(path).is_ok_and(|document| lists_controller(&document, "io"))
    };
    if enabled(&subtree) {
        return true;
    }
    if !enabled(&group.join("cgroup.controllers")) {
        return false;
    }
    let _ = fs::OpenOptions::new()
        .write(true)
        .open(&subtree)
        .and_then(|mut file| std::io::Write::write_all(&mut file, b"+io"));
    enabled(&subtree)
}

pub fn lists_controller(document: &str, controller: &str) -> bool {
    document
        .split_ascii_whitespace()
        .any(|listed| listed == controller)
}
