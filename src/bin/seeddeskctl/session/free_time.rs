//! Time the machine was free to run a broker: the clock the supervisor judges
//! a starting broker, and a running desktop's watchdog, on.
//!
//! A broker that starts slowly because the machine is busy is not a broker
//! that hangs, so time the machine spent busy for it must not count against
//! it. The kernel says how much of an interval that was: pressure files
//! (`cpu.pressure`, `io.pressure`, `memory.pressure` of the broker's group,
//! cgroup v2, and the machine's `/proc/pressure`) count the time some task
//! waited for a processor, for the disk or for memory, and `/proc/stat`
//! counts the time a guest's processors were taken by its host ("steal"),
//! which no pressure file sees.
//!
//! An interval's busy time is the sum of its processor, disk and memory
//! waits and its steal, at most the interval: waits that take turns within
//! one look are each real. Each wait is the larger of the group's own figure
//! and the machine's. The group's figure counts its own tasks' stalls even
//! where the rest of the machine is calm; the machine's shows the blocks the
//! group's accounting does not see, such as a lock held by a starved peer or
//! a journal commit done by a kernel thread outside the group. On an idle
//! machine both stay near zero and a broker that hangs is ended on time; on
//! a machine whose stalls fill every interval the clock stands still, and a
//! hung broker is ended only once the machine leaves it free time again.
//! Where neither file exists every moment counts as free, as on a clock, and
//! the supervisor says so once.
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// The kernel's `USER_HZ`, the unit of `/proc/stat`, is 100 on Linux.
const STAT_TICK_MICROS: u64 = 10_000;
const PRESSURE_FILES: [&str; 3] = ["cpu.pressure", "io.pressure", "memory.pressure"];

/// Cumulative busy time in microseconds: the `some` totals of processor, disk
/// and memory pressure of the group and of the machine, each where it exists,
/// and the stolen time of one processor on average.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Busy {
    pub(crate) group: Option<[u64; 3]>,
    pub(crate) machine: Option<[u64; 3]>,
    pub(crate) steal: u64,
}

impl Busy {
    #[cfg(test)]
    pub(crate) fn of_group(totals: [u64; 4]) -> Self {
        Self {
            group: Some([totals[0], totals[1], totals[2]]),
            machine: None,
            steal: totals[3],
        }
    }

    /// Busy microseconds from `self` to `after`: for each resource the larger
    /// increase of the two sources both readings have, summed, plus steal.
    fn lost_until(&self, after: &Self) -> u64 {
        let increase =
            |before: Option<[u64; 3]>, after: Option<[u64; 3]>, index: usize| match (before, after)
            {
                (Some(before), Some(after)) => after[index].saturating_sub(before[index]),
                _ => 0,
            };
        (0..3)
            .map(|index| {
                increase(self.group, after.group, index).max(increase(
                    self.machine,
                    after.machine,
                    index,
                ))
            })
            .fold(after.steal.saturating_sub(self.steal), u64::saturating_add)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    GroupAndMachine,
    Group,
    Machine,
    /// No pressure files at all: all time counts as free.
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Elapsed {
    pub(crate) wall: Duration,
    pub(crate) free: Duration,
}

#[derive(Debug)]
pub(crate) struct FreeTime {
    at: Instant,
    busy: Option<Busy>,
    elapsed: Elapsed,
}

impl FreeTime {
    pub(crate) fn start(at: Instant, busy: Option<Busy>) -> Self {
        Self {
            at,
            busy,
            elapsed: Elapsed::default(),
        }
    }

    /// Advance to `at` with the busy counters read there. The interval's free
    /// time is its wall time less its busy time, never below zero; an
    /// interval without a reading at either end counts as free.
    pub(crate) fn observe(&mut self, at: Instant, busy: Option<Busy>) -> Elapsed {
        let wall = at.saturating_duration_since(self.at);
        let lost = match (&self.busy, &busy) {
            (Some(before), Some(after)) => before.lost_until(after),
            _ => 0,
        };
        self.elapsed.wall += wall;
        self.elapsed.free += wall.saturating_sub(Duration::from_micros(lost));
        self.at = self.at.max(at);
        self.busy = busy;
        self.elapsed
    }

    pub(crate) fn elapsed(&self) -> Elapsed {
        self.elapsed
    }
}

#[derive(Debug)]
pub(crate) struct Reader {
    group: PathBuf,
    system: PathBuf,
    stat: PathBuf,
    said_none: bool,
}

impl Reader {
    pub(crate) fn of_group(group: &Path) -> Self {
        Self::at(group, Path::new("/proc/pressure"), Path::new("/proc/stat"))
    }

    pub(crate) fn at(group: &Path, system: &Path, stat: &Path) -> Self {
        Self {
            group: group.to_owned(),
            system: system.to_owned(),
            stat: stat.to_owned(),
            said_none: false,
        }
    }

    pub(crate) fn read(&mut self) -> (Source, Option<Busy>) {
        let group = pressure_in(&self.group, true);
        let machine = pressure_in(&self.system, false);
        let source = match (group.is_some(), machine.is_some()) {
            (true, true) => Source::GroupAndMachine,
            (true, false) => Source::Group,
            (false, true) => Source::Machine,
            (false, false) => {
                if !std::mem::replace(&mut self.said_none, true) {
                    eprintln!(
                        "seeddesk: this machine reports no pressure (no {} and no {}): a starting broker is judged on all the time that passes, however busy the machine is",
                        self.group.join("cpu.pressure").display(),
                        self.system.join("cpu").display()
                    );
                }
                return (Source::None, None);
            }
        };
        let steal = fs::read_to_string(&self.stat)
            .ok()
            .and_then(|text| steal_per_processor(&text))
            .unwrap_or(0);
        (
            source,
            Some(Busy {
                group,
                machine,
                steal,
            }),
        )
    }
}

fn pressure_in(directory: &Path, group: bool) -> Option<[u64; 3]> {
    let mut totals = [0; 3];
    for (total, file) in totals.iter_mut().zip(PRESSURE_FILES) {
        let name = if group {
            file
        } else {
            file.trim_end_matches(".pressure")
        };
        *total = some_total(&fs::read_to_string(directory.join(name)).ok()?)?;
    }
    Some(totals)
}

pub(crate) fn some_total(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix("some "))?
        .split_whitespace()
        .find_map(|field| field.strip_prefix("total="))?
        .parse()
        .ok()
}

/// Stolen time of `/proc/stat`'s `cpu` line, divided by the processors it
/// sums, in microseconds.
pub(crate) fn steal_per_processor(stat: &str) -> Option<u64> {
    let mut lines = stat.lines();
    let total = lines.next()?.strip_prefix("cpu ")?;
    let steal: u64 = total.split_whitespace().nth(7)?.parse().ok()?;
    let processors = lines
        .filter(|line| {
            line.strip_prefix("cpu")
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        })
        .count()
        .max(1) as u64;
    Some(steal * STAT_TICK_MICROS / processors)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn busy(cpu: u64, io: u64, memory: u64, steal: u64) -> Option<Busy> {
        Some(Busy::of_group([cpu, io, memory, steal]))
    }

    #[test]
    fn an_interval_counts_its_wall_time_less_all_its_waits_for_the_machine() {
        let start = seeddesk::clock::measurement();
        let mut clock = FreeTime::start(start, busy(0, 0, 0, 0));
        let elapsed = clock.observe(
            start + Duration::from_secs(10),
            busy(4_000_000, 6_000_000, 0, 0),
        );
        assert_eq!(elapsed.wall, Duration::from_secs(10));
        assert_eq!(elapsed.free, Duration::ZERO);
        let elapsed = clock.observe(
            start + Duration::from_secs(20),
            busy(4_000_000, 6_000_000, 0, 7_000_000),
        );
        assert_eq!(elapsed.free, Duration::from_secs(3));
        // A wait longer than the interval (counters of several processes)
        // makes the interval wholly busy, never negative.
        let elapsed = clock.observe(
            start + Duration::from_secs(21),
            busy(9_000_000, 6_000_000, 0, 7_000_000),
        );
        assert_eq!(elapsed.free, Duration::from_secs(3));
        assert_eq!(elapsed.wall, Duration::from_secs(21));
    }

    #[test]
    fn without_readings_all_time_is_free() {
        let start = seeddesk::clock::measurement();
        let mut clock = FreeTime::start(start, None);
        assert_eq!(
            clock.observe(start + Duration::from_secs(5), None).free,
            Duration::from_secs(5)
        );
        assert_eq!(
            clock
                .observe(start + Duration::from_secs(6), busy(1, 1, 1, 1))
                .free,
            Duration::from_secs(6)
        );
        assert_eq!(
            clock
                .observe(start + Duration::from_secs(7), busy(500_001, 1, 1, 1))
                .free,
            Duration::from_micros(6_500_000)
        );
    }

    #[test]
    fn the_group_and_the_machine_are_read_each_where_it_exists() {
        let root = tempfile::tempdir().unwrap();
        let group = root.path().join("group");
        let system = root.path().join("pressure");
        let stat = root.path().join("stat");
        fs::create_dir_all(&group).unwrap();
        fs::create_dir_all(&system).unwrap();
        seeddesk_atomic_file::write(
            &stat,
            "cpu  10 0 5 100 1 0 0 300 0 0\ncpu0 5 0 2 50 0 0 0 150 0 0\ncpu1 5 0 3 50 1 0 0 150 0 0\nintr 1\n",
        )
        .unwrap();
        let file = |some: u64| {
            format!(
                "some avg10=0.00 avg60=0.00 avg300=0.00 total={some}\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n"
            )
        };
        for (name, value) in [("cpu", 1), ("io", 2), ("memory", 3)] {
            seeddesk_atomic_file::write(system.join(name), file(value)).unwrap();
        }
        let mut reader = Reader::at(&group, &system, &stat);
        let read = |group, machine| {
            Some(Busy {
                group,
                machine,
                steal: 1_500_000,
            })
        };
        assert_eq!(
            reader.read(),
            (Source::Machine, read(None, Some([1, 2, 3])))
        );
        for (name, value) in [("cpu", 7), ("io", 8), ("memory", 9)] {
            seeddesk_atomic_file::write(group.join(format!("{name}.pressure")), file(value))
                .unwrap();
        }
        assert_eq!(
            reader.read(),
            (
                Source::GroupAndMachine,
                read(Some([7, 8, 9]), Some([1, 2, 3]))
            )
        );
        let mut group_only = Reader::at(&group, &root.path().join("none"), &stat);
        assert_eq!(
            group_only.read(),
            (Source::Group, read(Some([7, 8, 9]), None))
        );
        let mut bare = Reader::at(&root.path().join("none"), &root.path().join("none"), &stat);
        assert_eq!(bare.read(), (Source::None, None));
        assert!(bare.said_none);
    }

    struct Machine {
        _root: tempfile::TempDir,
        group: PathBuf,
        system: PathBuf,
        stat: PathBuf,
        /// Cumulative microseconds: the group's cpu, io, memory `some`
        /// totals, the machine's three, and the host's steal of the guest.
        totals: [u64; 7],
    }

    impl Machine {
        fn new(group_files: bool, machine_files: bool) -> Self {
            let root = tempfile::tempdir().unwrap();
            let group = root.path().join("group");
            let system = root.path().join("pressure");
            let stat = root.path().join("stat");
            if group_files {
                fs::create_dir_all(&group).unwrap();
            }
            if machine_files {
                fs::create_dir_all(&system).unwrap();
            }
            let machine = Self {
                group,
                system,
                stat,
                _root: root,
                totals: [0; 7],
            };
            machine.write();
            machine
        }

        fn write(&self) {
            let file = |some: u64| {
                format!(
                    "some avg10=0.00 avg60=0.00 avg300=0.00 total={some}\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n"
                )
            };
            for (index, name) in ["cpu", "io", "memory"].into_iter().enumerate() {
                if self.group.is_dir() {
                    seeddesk_atomic_file::write(
                        self.group.join(format!("{name}.pressure")),
                        file(self.totals[index]),
                    )
                    .unwrap();
                }
                if self.system.is_dir() {
                    seeddesk_atomic_file::write(
                        self.system.join(name),
                        file(self.totals[3 + index]),
                    )
                    .unwrap();
                }
            }
            // One processor: its steal in USER_HZ ticks.
            seeddesk_atomic_file::write(
                &self.stat,
                format!(
                    "cpu  0 0 0 0 0 0 0 {steal} 0 0\ncpu0 0 0 0 0 0 0 0 {steal} 0 0\n",
                    steal = self.totals[6] / STAT_TICK_MICROS
                ),
            )
            .unwrap();
        }

        /// Steps a starting broker's clock for `seconds`, adding `waits` milliseconds per second
        /// (group cpu/io/memory, machine cpu/io/memory, steal), and returns per-second `Elapsed`
        /// readings.
        fn judge(&mut self, seconds: u64, waits: [u64; 7]) -> Vec<Elapsed> {
            let mut reader = Reader::at(&self.group, &self.system, &self.stat);
            let start = seeddesk::clock::measurement();
            let mut clock = FreeTime::start(start, reader.read().1);
            (1..=seconds)
                .map(|second| {
                    for (total, wait) in self.totals.iter_mut().zip(waits) {
                        *total += wait * 1000;
                    }
                    self.write();
                    clock.observe(start + Duration::from_secs(second), reader.read().1)
                })
                .collect()
        }
    }

    /// The broker's start limit (`account.rs` `READY_TIMEOUT`).
    const READY: Duration = Duration::from_secs(20);

    #[test]
    fn a_broker_whose_group_waits_in_turn_for_a_processor_and_the_disk_on_a_starved_machine_is_not_ended(
    ) {
        // Under mixed CPU/disk pressure (e.g. 93% CPU, 61% disk `/proc/pressure` from spinners and
        // direct I/O), alternating waits plus uncounted thread blocks make a max-only clock
        // overcount free time.
        let mut machine = Machine::new(true, true);
        let seen = machine.judge(50, [550, 450, 0, 930, 610, 0, 0]);
        assert!(
            seen.iter().all(|elapsed| elapsed.free < READY),
            "a broker the machine held back ran out of free time: {:?}",
            seen.last()
        );
        assert_eq!(seen.last().unwrap().free, Duration::ZERO);
    }

    #[test]
    fn a_wait_the_groups_own_figures_miss_shows_in_the_machines() {
        // A lock held by a starved peer, or ext4's journal commit done by a
        // kernel thread outside the group: the group's figures stay low while
        // the machine's are high, and the machine's count.
        let mut machine = Machine::new(true, true);
        let seen = machine.judge(50, [100, 0, 0, 930, 0, 0, 0]);
        assert_eq!(seen.last().unwrap().free, Duration::from_millis(50 * 70));
        // Processor and disk waits that alternate within one look are both
        // counted, for the group alone too.
        let mut group_only = Machine::new(true, false);
        let seen = group_only.judge(50, [500, 400, 0, 0, 0, 0, 0]);
        assert_eq!(seen.last().unwrap().free, Duration::from_millis(50 * 100));
    }

    #[test]
    fn a_deadlocked_broker_on_an_idle_machine_is_still_ended_after_twenty_seconds() {
        let mut machine = Machine::new(true, true);
        let seen = machine.judge(20, [0; 7]);
        assert!(seen[..19].iter().all(|elapsed| elapsed.free < READY));
        assert_eq!(seen[19].free, READY);
        assert_eq!(seen[19].wall, READY);
    }

    #[test]
    fn stolen_time_is_busy_time() {
        let mut machine = Machine::new(true, true);
        let seen = machine.judge(50, [0, 0, 0, 0, 0, 0, 900]);
        assert_eq!(seen.last().unwrap().free, Duration::from_secs(5));
    }

    #[test]
    fn pressure_and_steal_are_read_from_the_kernels_formats() {
        assert_eq!(
            some_total("some avg10=3.09 avg60=4.39 avg300=4.07 total=7331911990\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n"),
            Some(7_331_911_990)
        );
        assert_eq!(some_total("full avg10=0.00 total=5\n"), None);
        assert_eq!(
            steal_per_processor("cpu  1 2 3 4 5 6 7 8 9 10\n"),
            Some(80_000)
        );
        assert_eq!(steal_per_processor("intr 1\n"), None);
    }
}
