//! The processor: what it is, how it is put together, how fast it is allowed to
//! run, what it can be told to do, and what it is known to get wrong.

use seeddesk_app_drawing::widget_source;
use seeddesk_app_services::regional;
use std::collections::{BTreeMap, BTreeSet};

use crate::format;
use crate::ids::NOTABLE_FLAGS;
use crate::machine::Machine;
use crate::probe::util;
use crate::report::{Category, Group, Tone};
use seeddesk_app_drawing::widget::WidgetSource;

pub const IDENTITY: WidgetSource = widget_source!(Definition);
pub const TOPOLOGY: WidgetSource = widget_source!(Definition);
pub const FREQUENCY: WidgetSource = widget_source!(Definition);
pub const CACHES: WidgetSource = widget_source!(Definition);
pub const INSTRUCTIONS: WidgetSource = widget_source!(Definition);
pub const ERRATA: WidgetSource = widget_source!(Definition);
pub const LOAD: WidgetSource = widget_source!(Definition);

/// The most processor flags written on one line before the rest are counted.
const MOST_FLAGS: usize = 64;

pub fn category(machine: &Machine, info: &CpuInfo) -> Category {
    let mut category = Category::new("processor", crate::locale::label("Processor"));
    category.add(identity(machine, info));
    category.add(topology(machine, info));
    category.add(frequency(machine, info));
    category.add(caches(machine, info));
    category.add(instructions(info));
    category.add(errata(machine, info));
    category.add(load(machine, info));
    category.set_summary(summary(machine, info));
    category
}

fn summary(machine: &Machine, info: &CpuInfo) -> crate::locale::Label {
    let name = model_name(info);
    let threads = info.processors().max(online_count(machine).unwrap_or(0));
    let count = regional::integer(threads);
    match (name, threads > 1) {
        (Some(name), true) => crate::locale::label_with_detail(
            "Processor with {count} threads.",
            &[("count", &count)],
            format!("{name} · {count} threads"),
            name,
        ),
        (None, true) => crate::locale::label_message_raw(
            "Unknown processor · {count} threads",
            &[("count", &count)],
            format!("Unknown processor · {count} threads"),
        ),
        (Some(name), false) => name.into(),
        (None, false) => crate::locale::label("Unknown processor"),
    }
}

/// Parsed /proc/cpuinfo blocks (one per logical processor across architectures that emit the file),
/// used to count threads reliably when sysfs topology is absent.
#[derive(Clone, Debug, Default)]
pub struct CpuInfo {
    blocks: Vec<Vec<(String, String)>>,
}

impl CpuInfo {
    pub fn read(machine: &Machine) -> Self {
        Self::parse(machine.text("proc/cpuinfo").unwrap_or_default().as_str())
    }

    pub fn parse(text: &str) -> Self {
        let mut blocks = Vec::new();
        let mut block: Vec<(String, String)> = Vec::new();
        for line in text.lines() {
            if line.trim().is_empty() {
                if !block.is_empty() {
                    blocks.push(std::mem::take(&mut block));
                }
                continue;
            }
            if let Some((key, value)) = line.split_once(':') {
                let key = key.trim().to_lowercase();
                let value = value.trim().to_owned();
                if !key.is_empty() {
                    block.push((key, value));
                }
            }
        }
        if !block.is_empty() {
            blocks.push(block);
        }
        Self { blocks }
    }

    pub fn processors(&self) -> usize {
        self.blocks.len()
    }

    /// One field of the first processor, which is where everything that is true
    /// of the whole chip is written.
    pub fn field(&self, key: &str) -> Option<&str> {
        self.blocks
            .first()?
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
            .filter(|value| !value.is_empty())
    }

    pub fn every(&self, key: &str) -> Vec<&str> {
        self.blocks
            .iter()
            .filter_map(|block| {
                block
                    .iter()
                    .find(|(name, _)| name == key)
                    .map(|(_, value)| value.as_str())
            })
            .collect()
    }

    /// How many distinct values one field takes across every processor, which
    /// is how packages and cores are counted without `sysfs` topology.
    pub fn distinct(&self, key: &str) -> usize {
        self.every(key).into_iter().collect::<BTreeSet<_>>().len()
    }
}

pub fn flags(info: &CpuInfo) -> Vec<String> {
    info.field("flags")
        .or_else(|| info.field("features"))
        .map(|line| line.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default()
}

fn model_name(info: &CpuInfo) -> Option<String> {
    let raw = info
        .field("model name")
        .or_else(|| info.field("cpu"))
        .or_else(|| info.field("hardware"))
        .or_else(|| info.field("processor"))?;
    format::tidy(raw)
}

pub fn identity(machine: &Machine, info: &CpuInfo) -> Group {
    let mut group = Group::new(crate::locale::label("Processor"), IDENTITY);
    group.maybe(crate::locale::label("Model"), model_name(info));
    group.maybe(
        crate::locale::label("Vendor"),
        info.field("vendor_id")
            .or_else(|| info.field("cpu implementer"))
            .map(str::to_owned),
    );
    group.optional(
        crate::locale::label("Family, model, stepping"),
        family_model_stepping(info),
    );
    group.optional(
        crate::locale::label("Microcode"),
        info.field("microcode").map(str::to_owned),
    );
    group.optional(
        crate::locale::label("Firmware microcode"),
        machine.line("sys/devices/system/cpu/cpu0/microcode/version"),
    );
    group.maybe(
        crate::locale::label("Cores"),
        total_cores(machine, info).map(regional::integer),
    );
    group.maybe(
        crate::locale::label("Threads"),
        Some(thread_count(machine, info))
            .filter(|count| *count > 0)
            .map(regional::integer),
    );
    group.optional(
        crate::locale::label("Address sizes"),
        info.field("address sizes").map(str::to_owned),
    );
    group.optional(
        crate::locale::label("BogoMIPS"),
        info.field("bogomips")
            .map(|value| regional::number_text(value, regional::preferences().region.is_some())),
    );
    group.optional(crate::locale::label("Byte order"), byte_order(machine));
    group
}

fn family_model_stepping(info: &CpuInfo) -> Option<String> {
    let family = info.field("cpu family")?;
    let model = info.field("model")?;
    let stepping = info.field("stepping").unwrap_or("\u{2014}");
    Some(format!("{family}, {model}, {stepping}"))
}

fn byte_order(machine: &Machine) -> Option<String> {
    // The kernel writes it out for whoever asks; there is no reason to guess it
    // from the architecture this app was compiled for.
    machine.line("sys/kernel/cpu_byteorder")
}

pub fn topology(machine: &Machine, info: &CpuInfo) -> Group {
    let mut group = Group::new(crate::locale::label("Topology"), TOPOLOGY);
    group.maybe(
        crate::locale::label("Packages"),
        package_count(machine, info).map(regional::integer),
    );
    group.optional(
        crate::locale::label("Dies"),
        die_count(machine)
            .filter(|count| *count > 0)
            .map(regional::integer),
    );
    group.maybe(
        crate::locale::label("Cores in total"),
        total_cores(machine, info).map(regional::integer),
    );
    group.maybe(
        crate::locale::label("Threads in total"),
        Some(thread_count(machine, info))
            .filter(|count| *count > 0)
            .map(regional::integer),
    );
    group.optional(
        crate::locale::label("Threads per core"),
        threads_per_core(machine, info),
    );
    group.optional(
        crate::locale::label("Simultaneous multithreading"),
        machine
            .line("sys/devices/system/cpu/smt/active")
            .map(|active| match active.as_str() {
                "1" => crate::locale::label("Active"),
                "0" => crate::locale::label("Not active"),
                other => other.to_owned().into(),
            }),
    );
    group.optional(
        crate::locale::label("Online"),
        machine.line("sys/devices/system/cpu/online"),
    );
    group.optional(
        crate::locale::label("Present"),
        machine.line("sys/devices/system/cpu/present"),
    );
    group.optional(
        crate::locale::label("Possible"),
        machine.line("sys/devices/system/cpu/possible"),
    );
    group.optional(
        crate::locale::label("Offline"),
        machine
            .line("sys/devices/system/cpu/offline")
            .filter(|list| !list.is_empty()),
    );
    let nodes = machine.entries_starting("sys/devices/system/node", "node");
    if !nodes.is_empty() {
        group.row(
            crate::locale::label("NUMA nodes"),
            regional::integer(nodes.len()),
        );
        for node in &nodes {
            group.optional(
                crate::locale::label_message_raw(
                    "{node} processors",
                    &[("node", &(node).to_string())],
                    format!("{node} processors"),
                ),
                machine.line(&format!("sys/devices/system/node/{node}/cpulist")),
            );
        }
    }
    group
}

pub fn frequency(machine: &Machine, info: &CpuInfo) -> Group {
    let mut group = Group::new(crate::locale::label("Clock"), FREQUENCY);
    let policy = "sys/devices/system/cpu/cpu0/cpufreq";
    group.maybe(
        crate::locale::label("Scaling driver"),
        machine.line(&format!("{policy}/scaling_driver")),
    );
    group.maybe(
        crate::locale::label("Governor"),
        machine.line(&format!("{policy}/scaling_governor")),
    );
    group.optional(
        crate::locale::label("Available governors"),
        machine
            .line(&format!("{policy}/scaling_available_governors"))
            .map(|list| list.split_whitespace().collect::<Vec<_>>().join(", ")),
    );
    group.optional(
        crate::locale::label("Energy preference"),
        machine.line(&format!("{policy}/energy_performance_preference")),
    );
    group.optional(
        crate::locale::label("Base frequency"),
        machine
            .number(&format!("{policy}/base_frequency"))
            .map(format::kilohertz),
    );
    group.optional(
        crate::locale::label("Hardware range"),
        frequency_range(machine, "cpuinfo_min_freq", "cpuinfo_max_freq"),
    );
    group.optional(
        crate::locale::label("Allowed range"),
        frequency_range(machine, "scaling_min_freq", "scaling_max_freq"),
    );
    group.optional(
        crate::locale::label("Boost"),
        machine
            .flag("sys/devices/system/cpu/cpufreq/boost")
            .map(|on| if on { "Enabled" } else { "Disabled" }.to_owned()),
    );
    let current = current_frequencies(machine);
    if let Some((lowest, average, highest)) = current {
        group.row(
            crate::locale::label("Running at"),
            format!(
                "{} on average, {} to {}",
                format::kilohertz(average),
                format::kilohertz(lowest),
                format::kilohertz(highest)
            ),
        );
    } else {
        group.maybe(crate::locale::label("Running at"), cpuinfo_average(info));
    }
    group
}

/// Spans the minimum and maximum across all CPUs so hybrid (P/E or big.LITTLE) processors report
/// the full clock envelope rather than CPU 0's alone.
fn frequency_range(machine: &Machine, low_attr: &str, high_attr: &str) -> Option<String> {
    let cpus = cpu_entries(machine);
    let mut lowest: Option<u64> = None;
    let mut highest: Option<u64> = None;
    for cpu in &cpus {
        let base = format!("sys/devices/system/cpu/{cpu}/cpufreq");
        if let Some(low) = machine.number(&format!("{base}/{low_attr}")) {
            lowest = Some(lowest.map_or(low, |current| current.min(low)));
        }
        if let Some(high) = machine.number(&format!("{base}/{high_attr}")) {
            highest = Some(highest.map_or(high, |current| current.max(high)));
        }
    }
    let (low, high) = (lowest?, highest?);
    Some(format!(
        "{} to {}",
        format::kilohertz(low),
        format::kilohertz(high)
    ))
}

/// Returns (min, mean, max) across all CPUs because independently governed cores make a single
/// core's clock unrepresentative.
fn current_frequencies(machine: &Machine) -> Option<(u64, u64, u64)> {
    let mut readings = Vec::new();
    for cpu in cpu_entries(machine) {
        if let Some(khz) = machine.number(&format!(
            "sys/devices/system/cpu/{cpu}/cpufreq/scaling_cur_freq"
        )) {
            readings.push(khz);
        }
    }
    if readings.is_empty() {
        return None;
    }
    let total: u64 = readings.iter().sum();
    let average = total / readings.len() as u64;
    Some((
        readings.iter().copied().min()?,
        average,
        readings.iter().copied().max()?,
    ))
}

/// The clock as `/proc/cpuinfo` states it, for a machine with no `cpufreq`.
fn cpuinfo_average(info: &CpuInfo) -> Option<String> {
    let readings: Vec<f64> = info
        .every("cpu mhz")
        .into_iter()
        .filter_map(|value| value.parse().ok())
        .collect();
    if readings.is_empty() {
        return None;
    }
    let average = readings.iter().sum::<f64>() / readings.len() as f64;
    Some(format::megahertz(average))
}

#[derive(Clone, Debug, Default)]
struct Cache {
    bytes: Option<u64>,
    ways: Option<u64>,
    line: Option<u64>,
    sets: Option<u64>,
}

pub fn caches(machine: &Machine, info: &CpuInfo) -> Group {
    let mut group = Group::new(crate::locale::label("Caches"), CACHES);
    let mut levels: BTreeMap<(u64, String, String), Cache> = BTreeMap::new();
    for cpu in cpu_entries(machine) {
        let base = format!("sys/devices/system/cpu/{cpu}/cache");
        for index in machine.entries_starting(&base, "index") {
            let directory = format!("{base}/{index}");
            let Some(level) = machine.number(&format!("{directory}/level")) else {
                continue;
            };
            let kind = machine
                .line(&format!("{directory}/type"))
                .unwrap_or_else(|| "Unified".to_owned());
            let shared = machine
                .line(&format!("{directory}/shared_cpu_list"))
                .unwrap_or_else(|| cpu.clone());
            let entry = levels.entry((level, kind, shared)).or_default();
            entry.bytes = entry.bytes.or_else(|| {
                machine
                    .line(&format!("{directory}/size"))
                    .and_then(|size| parse_size(&size))
            });
            entry.ways = entry
                .ways
                .or_else(|| machine.number(&format!("{directory}/ways_of_associativity")));
            entry.line = entry
                .line
                .or_else(|| machine.number(&format!("{directory}/coherency_line_size")));
            entry.sets = entry
                .sets
                .or_else(|| machine.number(&format!("{directory}/number_of_sets")));
        }
    }
    for ((level, kind, shared), cache) in &levels {
        group.row(
            format!("L{level} {} (CPUs {shared})", kind.to_lowercase()),
            describe_cache(cache),
        );
    }
    if levels.is_empty() {
        // Some architectures publish no cache tree at all, and `/proc/cpuinfo`
        // then carries the one number it has.
        group.optional(
            crate::locale::label("Cache"),
            info.field("cache size").map(str::to_owned),
        );
    }
    group
}

fn describe_cache(cache: &Cache) -> String {
    let mut text = cache
        .bytes
        .map(format::bytes)
        .unwrap_or_else(|| crate::report::ABSENT.to_owned());
    let mut detail = Vec::new();
    if let Some(ways) = cache.ways {
        detail.push(format!("{ways}-way"));
    }
    if let Some(line) = cache.line {
        detail.push(format!("{line}-byte lines"));
    }
    if let Some(sets) = cache.sets {
        detail.push(format!("{} sets", format::thousands(sets)));
    }
    if !detail.is_empty() {
        text.push_str(&format!(" ({})", detail.join(", ")));
    }
    text
}

fn parse_size(size: &str) -> Option<u64> {
    let size = size.trim();
    let (digits, unit) = size.split_at(
        size.find(|c: char| !c.is_ascii_digit())
            .unwrap_or(size.len()),
    );
    let value: u64 = digits.parse().ok()?;
    Some(match unit.trim().to_ascii_uppercase().as_str() {
        "" | "B" => value,
        "K" | "KB" | "KIB" => value * 1024,
        "M" | "MB" | "MIB" => value * 1024 * 1024,
        "G" | "GB" | "GIB" => value * 1024 * 1024 * 1024,
        _ => return None,
    })
}

pub fn instructions(info: &CpuInfo) -> Group {
    let mut group = Group::new(crate::locale::label("Instruction sets"), INSTRUCTIONS);
    let flags = flags(info);
    if flags.is_empty() {
        return group;
    }
    let present: Vec<String> = NOTABLE_FLAGS
        .iter()
        .filter(|(flag, _)| flags.iter().any(|have| have == flag))
        .map(|(_, name)| (*name).to_owned())
        .collect();
    group.maybe(crate::locale::label("Notable"), util::list(&present, 24));
    group.row(
        crate::locale::label("Flags in total"),
        flags.len().to_string(),
    );
    group.maybe(
        crate::locale::label("Flags"),
        util::list(&flags, MOST_FLAGS),
    );
    group
}

pub fn errata(machine: &Machine, info: &CpuInfo) -> Group {
    let mut group = Group::new(crate::locale::label("Errata and mitigations"), ERRATA);
    group.optional(
        crate::locale::label("Known errata"),
        info.field("bugs")
            .map(|bugs| bugs.split_whitespace().collect::<Vec<_>>().join(", ")),
    );
    for name in machine.entries("sys/devices/system/cpu/vulnerabilities") {
        let Some(state) = machine.line(&format!("sys/devices/system/cpu/vulnerabilities/{name}"))
        else {
            continue;
        };
        // "Vulnerable" is the one reading on this page a person may want to act
        // on, and it is the only one coloured as such.
        let tone = if state.starts_with("Vulnerable") {
            Tone::Bad
        } else if state.starts_with("Not affected") {
            Tone::Good
        } else {
            Tone::Normal
        };
        group.toned(name.replace('_', " "), state, tone);
    }
    group
}

pub fn load(machine: &Machine, info: &CpuInfo) -> Group {
    let mut group = Group::new(crate::locale::label("Load"), LOAD);
    let threads = thread_count(machine, info).max(1) as f64;
    if let Some(line) = machine.line("proc/loadavg") {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let averages = ["Last minute", "Last five minutes", "Last fifteen minutes"];
        for (label, field) in averages.iter().zip(fields.iter()) {
            match field.parse::<f64>() {
                Ok(value) => group.bar(
                    crate::locale::label(label),
                    regional::decimal(value, 2),
                    value / threads,
                ),
                Err(_) => group.maybe(crate::locale::label(label), None::<String>),
            }
        }
        if let Some(running) = fields.get(3) {
            group.row(
                crate::locale::label("Runnable tasks"),
                (*running).to_string(),
            );
        }
        if let Some(last) = fields.get(4) {
            group.row(
                crate::locale::label("Most recent process"),
                (*last).to_string(),
            );
        }
    }
    if let Some(stat) = machine.text("proc/stat") {
        for (key, label) in [
            ("ctxt", "Context switches"),
            ("processes", "Processes started"),
            ("procs_running", "Processes running"),
            ("procs_blocked", "Processes waiting on I/O"),
        ] {
            let value = stat
                .lines()
                .find_map(|line| line.strip_prefix(&format!("{key} ")))
                .and_then(|value| value.trim().parse::<u64>().ok());
            group.optional(crate::locale::label(label), value.map(format::thousands));
        }
    }
    group
}

/// Counts CPUs in a kernel sysfs cpulist, handling range (0-31), mixed (0-3,8-11), and single-CPU
/// (2) forms.
pub fn cpu_list_count(list: &str) -> u64 {
    list.split(',')
        .filter_map(|part| {
            let part = part.trim();
            if part.is_empty() {
                return None;
            }
            match part.split_once('-') {
                Some((low, high)) => {
                    let low: u64 = low.trim().parse().ok()?;
                    let high: u64 = high.trim().parse().ok()?;
                    (high >= low).then(|| high - low + 1)
                }
                None => part.parse::<u64>().ok().map(|_| 1),
            }
        })
        .sum()
}

fn online_count(machine: &Machine) -> Option<usize> {
    machine
        .line("sys/devices/system/cpu/online")
        .map(|list| cpu_list_count(&list) as usize)
        .filter(|count| *count > 0)
}

/// Logical CPU directories under `/sys/devices/system/cpu`, excluding siblings like `cpufreq` and
/// `cpuidle`.
fn cpu_entries(machine: &Machine) -> Vec<String> {
    machine
        .entries_starting("sys/devices/system/cpu", "cpu")
        .into_iter()
        .filter(|name| name.len() > 3 && name[3..].bytes().all(|byte| byte.is_ascii_digit()))
        .collect()
}

fn thread_count(machine: &Machine, info: &CpuInfo) -> usize {
    online_count(machine)
        .unwrap_or(0)
        .max(info.processors())
        .max(cpu_entries(machine).len())
}

fn distinct_topology(machine: &Machine, attribute: &str) -> Option<usize> {
    let mut values = BTreeSet::new();
    for cpu in cpu_entries(machine) {
        if let Some(value) = machine.line(&format!(
            "sys/devices/system/cpu/{cpu}/topology/{attribute}"
        )) {
            values.insert(value);
        }
    }
    (!values.is_empty()).then_some(values.len())
}

/// Dies are identified within a package, just as cores are.
fn die_count(machine: &Machine) -> Option<usize> {
    let mut dies = BTreeSet::new();
    for cpu in cpu_entries(machine) {
        let topology = format!("sys/devices/system/cpu/{cpu}/topology");
        let Some(die) = machine.line(&format!("{topology}/die_id")) else {
            continue;
        };
        let package = machine
            .line(&format!("{topology}/physical_package_id"))
            .unwrap_or_default();
        dies.insert(format!("{package}/{die}"));
    }
    (!dies.is_empty()).then_some(dies.len())
}

fn package_count(machine: &Machine, info: &CpuInfo) -> Option<usize> {
    distinct_topology(machine, "physical_package_id").or_else(|| {
        let packages = info.distinct("physical id");
        (packages > 0).then_some(packages)
    })
}

/// How many cores the whole machine has, counted as distinct core identities
/// within each package.
fn total_cores(machine: &Machine, info: &CpuInfo) -> Option<usize> {
    let mut cores = BTreeSet::new();
    for cpu in cpu_entries(machine) {
        let topology = format!("sys/devices/system/cpu/{cpu}/topology");
        let Some(core) = machine.line(&format!("{topology}/core_id")) else {
            continue;
        };
        let package = machine
            .line(&format!("{topology}/physical_package_id"))
            .unwrap_or_default();
        cores.insert(format!("{package}/{core}"));
    }
    if !cores.is_empty() {
        return Some(cores.len());
    }
    let per_package: usize = info.field("cpu cores")?.parse().ok()?;
    Some(per_package * package_count(machine, info).unwrap_or(1).max(1))
}

fn threads_per_core(machine: &Machine, info: &CpuInfo) -> Option<String> {
    let mut per_core_counts: BTreeSet<u64> = BTreeSet::new();
    let mut by_core: BTreeMap<(String, String), u64> = BTreeMap::new();
    for cpu in cpu_entries(machine) {
        let topology = format!("sys/devices/system/cpu/{cpu}/topology");
        if let Some(siblings) = machine.line(&format!("{topology}/thread_siblings_list")) {
            let count = cpu_list_count(&siblings);
            if count > 0 {
                per_core_counts.insert(count);
                continue;
            }
        }
        if let Some(core) = machine.line(&format!("{topology}/core_id")) {
            let package = machine
                .line(&format!("{topology}/physical_package_id"))
                .unwrap_or_default();
            *by_core.entry((package, core)).or_insert(0) += 1;
        }
    }
    if per_core_counts.is_empty() {
        per_core_counts.extend(by_core.into_values());
    }
    if let (Some(&low), Some(&high)) = (
        per_core_counts.iter().next(),
        per_core_counts.iter().next_back(),
    ) {
        return Some(if low == high {
            low.to_string()
        } else {
            format!("{low}\u{2013}{high}")
        });
    }
    let threads = thread_count(machine, info);
    let cores = total_cores(machine, info)?;
    (cores > 0 && threads > 0).then(|| {
        let low = threads / cores;
        let high = threads.div_ceil(cores);
        if low == high {
            low.to_string()
        } else {
            format!("{low}\u{2013}{high}")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{caches, category, cpu_list_count, errata, frequency, parse_size, CpuInfo};
    use crate::machine::Machine;
    use crate::report::Tone;
    use crate::scratch::{group, row, value, Scratch};
    use seeddesk_app_services::regional;

    const CPUINFO: &str = "\
processor\t: 0
vendor_id\t: AuthenticAMD
cpu family\t: 25
model\t\t: 33
model name\t: AMD Example 9000X 8-Core Processor
stepping\t: 0
microcode\t: 0xa001234
cpu MHz\t\t: 4715.847
cache size\t: 1024 KB
physical id\t: 0
siblings\t: 4
core id\t\t: 0
cpu cores\t: 2
flags\t\t: fpu avx avx2 aes sha_ni hypervisor
bugs\t\t: spectre_v1 spectre_v2
bogomips\t: 7985.12
address sizes\t: 48 bits physical, 48 bits virtual

processor\t: 1
vendor_id\t: AuthenticAMD
model name\t: AMD Example 9000X 8-Core Processor
cpu MHz\t\t: 4200.000
physical id\t: 0
core id\t\t: 0
cpu cores\t: 2

processor\t: 2
vendor_id\t: AuthenticAMD
model name\t: AMD Example 9000X 8-Core Processor
cpu MHz\t\t: 3800.000
physical id\t: 0
core id\t\t: 1
cpu cores\t: 2

processor\t: 3
vendor_id\t: AuthenticAMD
model name\t: AMD Example 9000X 8-Core Processor
cpu MHz\t\t: 3800.000
physical id\t: 0
core id\t\t: 1
cpu cores\t: 2
";

    fn desktop(name: &str) -> Scratch {
        let scratch = Scratch::new(&format!("cpu-{name}"));
        scratch.write_all(&[
            ("proc/cpuinfo", CPUINFO),
            ("sys/devices/system/cpu/online", "0-3\n"),
            ("sys/devices/system/cpu/present", "0-3\n"),
            ("sys/devices/system/cpu/possible", "0-3\n"),
            ("sys/devices/system/cpu/smt/active", "1\n"),
            (
                "sys/devices/system/cpu/vulnerabilities/spectre_v2",
                "Mitigation: Enhanced IBRS\n",
            ),
            (
                "sys/devices/system/cpu/vulnerabilities/meltdown",
                "Not affected\n",
            ),
            (
                "sys/devices/system/cpu/vulnerabilities/retbleed",
                "Vulnerable\n",
            ),
            ("proc/loadavg", "1.24 0.88 0.61 2/1843 998877\n"),
            (
                "proc/stat",
                "cpu  1 2 3\nctxt 123456789\nprocesses 45678\nprocs_running 3\nprocs_blocked 0\n",
            ),
        ]);
        for (cpu, core) in [(0, 0), (1, 0), (2, 1), (3, 1)] {
            let base = format!("sys/devices/system/cpu/cpu{cpu}");
            let core_line = format!("{core}\n");
            let freq = format!("{}\n", 3_800_000 + cpu * 100_000);
            scratch.write_under(
                &base,
                &[
                    ("topology/physical_package_id", "0\n"),
                    ("topology/die_id", "0\n"),
                    ("topology/core_id", &core_line),
                    ("cpufreq/scaling_cur_freq", &freq),
                    ("cpufreq/scaling_driver", "amd-pstate-epp\n"),
                    ("cpufreq/scaling_governor", "powersave\n"),
                    ("cpufreq/cpuinfo_min_freq", "400000\n"),
                    ("cpufreq/cpuinfo_max_freq", "5100000\n"),
                    ("cpufreq/scaling_min_freq", "400000\n"),
                    ("cpufreq/scaling_max_freq", "5100000\n"),
                    ("cache/index0/level", "1\n"),
                    ("cache/index0/type", "Data\n"),
                    ("cache/index0/size", "48K\n"),
                    ("cache/index0/ways_of_associativity", "12\n"),
                    ("cache/index0/coherency_line_size", "64\n"),
                    ("cache/index0/number_of_sets", "64\n"),
                    ("cache/index0/shared_cpu_list", &core_line),
                    ("cache/index3/level", "3\n"),
                    ("cache/index3/type", "Unified\n"),
                    ("cache/index3/size", "32768K\n"),
                    ("cache/index3/shared_cpu_list", "0-3\n"),
                ],
            );
        }
        scratch
    }

    #[test]
    fn cpuinfo_reads_as_one_block_for_each_logical_processor() {
        let info = CpuInfo::parse(CPUINFO);
        assert_eq!(info.processors(), 4);
        assert_eq!(info.field("vendor_id"), Some("AuthenticAMD"));
        assert_eq!(info.field("cpu cores"), Some("2"));
        assert_eq!(info.field("not a field"), None);
        assert_eq!(info.every("cpu mhz").len(), 4);
        assert_eq!(info.distinct("core id"), 2);
    }

    #[test]
    fn the_processor_is_named_counted_and_summarised() {
        let scratch = desktop("named");
        let machine = Machine::at(scratch.path());
        let category = category(&machine, &CpuInfo::read(&machine));
        assert_eq!(category.id, "processor");
        assert_eq!(
            category.summary,
            "AMD Example 9000X 8-Core Processor \u{b7} 4 threads"
        );
        let identity = &category.groups[0];
        assert_eq!(
            value(identity, "Model"),
            "AMD Example 9000X 8-Core Processor"
        );
        assert_eq!(value(identity, "Vendor"), "AuthenticAMD");
        assert_eq!(value(identity, "Family, model, stepping"), "25, 33, 0");
        assert_eq!(value(identity, "Cores"), "2");
        assert_eq!(value(identity, "Threads"), "4");
    }

    #[test]
    fn a_kernel_decimal_is_displayed_in_the_region_without_changing_its_source() {
        let scratch = Scratch::new("cpu-regional-decimal");
        scratch.write("proc/cpuinfo", "processor: 0\nbogomips: 5999.58\n");
        let machine = Machine::at(scratch.path());
        let info = CpuInfo::read(&machine);
        let preferences = regional::Preferences {
            region: Some(regional::Region::Germany),
            ..Default::default()
        };
        regional::with_preferences(&preferences, || {
            assert_eq!(
                value(&super::identity(&machine, &info), "BogoMIPS"),
                "5.999,58"
            );
        });
        assert_eq!(info.field("bogomips"), Some("5999.58"));
    }

    #[test]
    fn the_topology_counts_packages_cores_and_threads_from_sysfs() {
        let scratch = desktop("topology");
        let machine = scratch.machine();
        let category = category(&machine, &CpuInfo::read(&machine));
        let topology = group(&category, "Topology");
        assert_eq!(value(topology, "Packages"), "1");
        assert_eq!(value(topology, "Cores in total"), "2");
        assert_eq!(value(topology, "Threads in total"), "4");
        assert_eq!(value(topology, "Threads per core"), "2");
        assert_eq!(value(topology, "Simultaneous multithreading"), "Active");
    }

    #[test]
    fn dies_with_the_same_id_in_different_packages_are_distinct() {
        let scratch = desktop("package-relative-dies");
        for cpu in [2, 3] {
            scratch.write(
                &format!("sys/devices/system/cpu/cpu{cpu}/topology/physical_package_id"),
                "1\n",
            );
        }
        let machine = Machine::at(scratch.path());
        let topology = super::topology(&machine, &CpuInfo::read(&machine));
        assert_eq!(value(&topology, "Packages"), "2");
        assert_eq!(value(&topology, "Dies"), "2");
    }

    #[test]
    fn the_clock_reads_as_the_spread_across_every_core() {
        let scratch = desktop("clock");
        let machine = Machine::at(scratch.path());
        let group = frequency(&machine, &CpuInfo::read(&machine));
        assert_eq!(value(&group, "Scaling driver"), "amd-pstate-epp");
        assert_eq!(value(&group, "Governor"), "powersave");
        assert_eq!(value(&group, "Hardware range"), "400 MHz to 5.10 GHz");
        assert_eq!(
            value(&group, "Running at"),
            "3.95 GHz on average, 3.80 GHz to 4.10 GHz"
        );
    }

    #[test]
    fn a_machine_with_no_cpufreq_falls_back_to_the_clock_cpuinfo_states() {
        let scratch = Scratch::new("cpu-nofreq");
        scratch.write("proc/cpuinfo", CPUINFO);
        let machine = Machine::at(scratch.path());
        let group = frequency(&machine, &CpuInfo::read(&machine));
        assert_eq!(value(&group, "Running at"), "4.13 GHz");
    }

    #[test]
    fn each_cache_level_is_counted_as_the_instances_the_machine_really_has() {
        let scratch = desktop("caches");
        let machine = Machine::at(scratch.path());
        let group = caches(&machine, &CpuInfo::read(&machine));
        assert_eq!(
            value(&group, "L1 data (CPUs 0)"),
            "48 KiB (12-way, 64-byte lines, 64 sets)"
        );
        assert_eq!(
            value(&group, "L3 unified (CPUs 0-3)"),
            "32 MiB",
            "one shared cache is one cache"
        );
    }

    #[test]
    fn unequal_cache_instances_keep_their_own_sizes_and_geometry() {
        let scratch = desktop("unequal-caches");
        for cpu in [2, 3] {
            let base = format!("sys/devices/system/cpu/cpu{cpu}/cache/index0");
            scratch.write(&format!("{base}/size"), "64K\n");
            scratch.write(&format!("{base}/ways_of_associativity"), "16\n");
        }
        let machine = Machine::at(scratch.path());
        let group = caches(&machine, &CpuInfo::read(&machine));
        assert_eq!(group.rows.len(), 3, "two L1 instances and one shared L3");
        assert_eq!(
            value(&group, "L1 data (CPUs 0)"),
            "48 KiB (12-way, 64-byte lines, 64 sets)"
        );
        assert_eq!(
            value(&group, "L1 data (CPUs 1)"),
            "64 KiB (16-way, 64-byte lines, 64 sets)"
        );
    }

    #[test]
    fn a_cache_size_reads_in_whichever_unit_sysfs_wrote_it() {
        assert_eq!(parse_size("48K"), Some(48 * 1024));
        assert_eq!(parse_size("32768K"), Some(32 * 1024 * 1024));
        assert_eq!(parse_size("2M"), Some(2 * 1024 * 1024));
        assert_eq!(parse_size("512"), Some(512));
        assert_eq!(parse_size("nonsense"), None);
    }

    #[test]
    fn a_vulnerable_processor_is_the_one_reading_coloured_as_a_problem() {
        let scratch = desktop("errata");
        let machine = scratch.machine();
        let group = errata(&machine, &CpuInfo::read(&machine));
        assert_eq!(row(&group, "retbleed").tone, Tone::Bad);
        assert_eq!(row(&group, "meltdown").tone, Tone::Good);
        assert_eq!(row(&group, "spectre v2").tone, Tone::Normal);
        assert_eq!(value(&group, "Known errata"), "spectre_v1, spectre_v2");
    }

    #[test]
    fn the_notable_instruction_sets_are_named_out_of_the_flag_list() {
        let scratch = desktop("instructions");
        let machine = Machine::at(scratch.path());
        let group = super::instructions(&CpuInfo::read(&machine));
        assert_eq!(
            value(&group, "Notable"),
            "AVX, AVX2, AES-NI, SHA-NI, running under a hypervisor"
        );
        assert_eq!(value(&group, "Flags in total"), "6");
    }

    #[test]
    fn the_load_is_read_against_the_threads_the_machine_has() {
        let scratch = desktop("load");
        let machine = Machine::at(scratch.path());
        let group = super::load(&machine, &CpuInfo::read(&machine));
        assert_eq!(value(&group, "Last minute"), "1.24");
        assert_eq!(
            group.rows[0].bar,
            Some(crate::report::Bar {
                fraction: 0.31,
                scale: crate::report::BarScale::Load,
            }),
            "1.24 across four threads"
        );
        assert_eq!(value(&group, "Runnable tasks"), "2/1843");
        assert_eq!(value(&group, "Context switches"), "123,456,789");
    }

    #[test]
    fn hybrid_processors_report_the_full_clock_range_and_mixed_threads_per_core() {
        let scratch = Scratch::new("cpu-hybrid");
        // Two 2-thread P-cores (CPUs 0-1 on core 0, 2-3 on core 1) and two 1-thread E-cores
        // (CPU 4 on core 2, CPU 5 on core 3), with E-cores on a lower clock range than P-cores.
        scratch.write("sys/devices/system/cpu/online", "0-5\n");
        for (cpu, core, siblings, min_khz, max_khz, cur_khz) in [
            (0, 0, "0-1", 800_000, 5_200_000, 4_800_000),
            (1, 0, "0-1", 800_000, 5_200_000, 4_800_000),
            (2, 1, "2-3", 800_000, 5_200_000, 4_600_000),
            (3, 1, "2-3", 800_000, 5_200_000, 4_600_000),
            (4, 2, "4", 400_000, 3_600_000, 2_400_000),
            (5, 3, "5", 400_000, 3_600_000, 2_400_000),
        ] {
            scratch.write_under(
                &format!("sys/devices/system/cpu/cpu{cpu}"),
                &[
                    ("topology/physical_package_id", "0\n"),
                    ("topology/core_id", &format!("{core}\n")),
                    ("topology/thread_siblings_list", &format!("{siblings}\n")),
                    ("cpufreq/cpuinfo_min_freq", &format!("{min_khz}\n")),
                    ("cpufreq/cpuinfo_max_freq", &format!("{max_khz}\n")),
                    ("cpufreq/scaling_min_freq", &format!("{min_khz}\n")),
                    ("cpufreq/scaling_max_freq", &format!("{max_khz}\n")),
                    ("cpufreq/scaling_cur_freq", &format!("{cur_khz}\n")),
                ],
            );
        }
        let machine = Machine::at(scratch.path());
        let info = CpuInfo::default();
        let topology = super::topology(&machine, &info);
        assert_eq!(value(&topology, "Cores in total"), "4");
        assert_eq!(value(&topology, "Threads in total"), "6");
        assert_eq!(value(&topology, "Threads per core"), "1\u{2013}2");

        let clock = frequency(&machine, &info);
        assert_eq!(
            value(&clock, "Hardware range"),
            "400 MHz to 5.20 GHz",
            "spans the slowest E-core minimum to the fastest P-core maximum"
        );
    }

    #[test]
    fn a_processor_list_counts_the_shapes_the_kernel_writes_it_in() {
        assert_eq!(cpu_list_count("0-31"), 32);
        assert_eq!(cpu_list_count("0-3,8-11"), 8);
        assert_eq!(cpu_list_count("2"), 1);
        assert_eq!(cpu_list_count(""), 0);
        assert_eq!(cpu_list_count("nonsense"), 0);
        assert_eq!(
            cpu_list_count("5-1"),
            0,
            "a range that runs backwards is none"
        );
    }
}
