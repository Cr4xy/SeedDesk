//! What the window shows when the scripted footage recorder started it
//! (`docs/agents/reference/FOOTAGE.md`, "The Task Manager").
//!
//! A recording shows SeedDesk, never the machine it was recorded on: the
//! recording machine's processes, their names, numbers and loads, would show
//! who recorded it and differ in every take. So a window the recorder started
//! reads a stand-in instead of `/proc` and the background measurement: a
//! SeedDesk session as it stands on an ordinary computer ([`SESSION`]), every
//! figure a function of the recorder's second alone. Its processes are the
//! programs a real session runs, under the names, arguments, accounts and
//! parents they have there, so the **Tree** arrangement shows how SeedDesk is
//! built. Nothing the window asks to change reaches the machine either:
//! ending, pausing or prioritising one of these processes is answered as a
//! SeedDesk that does not answer ([`refuse`]).
//!
//! The window knows it is in a recording by the recorder's clock
//! ([`recording`]), which only the footage build of the shared toolkit reads;
//! everything here is compiled into every build, tested with the rest of the
//! window, and taken by none but a recording.

use std::collections::VecDeque;
use std::sync::Arc;

use crate::system::{self, Machine, Process, ProcessReading, ProcessTable};
use crate::worker::{Answer, Control, MachinesAnswer, MachinesRequest, SampleRequest, Snapshot};
use crate::{disks, record};

/// Whether the footage recorder started this window: its clock is the one
/// the window reads.
pub fn recording() -> bool {
    seeddesk_app_window::footage::wall().is_some()
}

/// The accounts of the session: the machine's own, the person's, which a
/// recording names `seeddesk` whoever records, and SeedDesk's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Account {
    Root,
    Person,
    /// The account the login's X11 guard drops to.
    X11Guard,
}

impl Account {
    const fn name(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Person => "seeddesk",
            Self::X11Guard => "seeddesk-x11-guard",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    pid: i32,
    parent: i32,
    /// What `/proc/PID/comm` holds: at most fifteen bytes of the executable's
    /// name, or the kernel's name for a thread of its own.
    comm: &'static str,
    /// The command line; empty for a kernel thread, which has none.
    command: &'static str,
    account: Account,
    /// Seconds after the machine started; [`OPENED`] for what started with
    /// the window the recording opens.
    started: u64,
    threads: u32,
    /// Resident memory in KiB.
    memory: u64,
    /// The share of one processor the process works at, on average.
    work: f64,
    /// The control group the process stands in, which is what the **Apps**
    /// arrangement groups by and what opens a branch of the **Tree**: one
    /// for each of SeedDesk's parts and each application.
    group: u64,
}

/// A process that started as the window the recording opens did.
const OPENED: u64 = u64::MAX;

const UPTIME_AT_OPEN: u64 = 2 * 3600 + 37 * 60 + 12;

const HISTORY_BEFORE_OPEN: u64 = 120;

const PROCESSORS: usize = 16;
const KIB: u64 = 1024;
const GIB: u64 = 1024 * 1024 * 1024;
const MEMORY_TOTAL: u64 = 32 * GIB;
/// Memory in use beyond the listed processes': the kernel's own and the
/// caches it cannot give back.
const MEMORY_BESIDES: u64 = 2 * GIB + 412 * 1024 * 1024;
const MEMORY_CACHED: u64 = 9 * GIB + 268 * 1024 * 1024;
const DISK: &str = "nvme0n1";
const DISK_SIZE: u64 = 1_000_204_886_016;
const TICKS_PER_SECOND: u64 = 100;

macro_rules! runtime {
    ($path:literal) => {
        concat!("/home/seeddesk/.local/share/seeddesk/runtime/", $path)
    };
}

macro_rules! generation {
    ($path:literal) => {
        concat!(
            runtime!("artifact/active-applications/generation-5d0c1e83a7b2-3f6e9a14-8b2d-4c71-a5e0-7d19c4b6f208/"),
            $path
        )
    };
}

macro_rules! bus_holder {
    ($program:literal) => {
        concat!(
            generation!("session-bus-holder"),
            " --config-file=/run/user/1000/seeddesk/accepted-services/bus.conf",
            " --socket-directory=/run/user/1000/seeddesk/bus --document-services --session-services -- ",
            generation!($program)
        )
    };
}

const APPLICATION_BUS: &str = "/usr/bin/dbus-daemon --nofork --nopidfile --print-address=1 --config-file=/run/user/1000/seeddesk/bus/bus.conf --address=unix:dir=/run/user/1000/seeddesk/bus";

/// An entry of [`SESSION`], every column named.
#[allow(clippy::too_many_arguments)]
const fn entry(
    pid: i32,
    parent: i32,
    comm: &'static str,
    command: &'static str,
    account: Account,
    started: u64,
    threads: u32,
    memory: u64,
    work: f64,
    group: u64,
) -> Entry {
    Entry {
        pid,
        parent,
        comm,
        command,
        account,
        started,
        threads,
        memory,
        work,
        group,
    }
}

use Account::{Person, Root, X11Guard};

/// Stand-in `ps`-ordered session mirroring real SeedDesk spawn sites (services, console login/X11
/// guard, session supervisor, broker, compositor, render daemon, apps behind `session-bus-holder`,
/// Mutator/sdscheduler/sandboxes). Distinct cgroups expand SeedDesk parts in Tree and group each
/// app with its launcher and bus in Apps.
const SESSION: &[Entry] = &[
    entry(1, 0, "systemd", "/sbin/init splash", Root, 0, 1, 14_336, 0.002, 1),
    entry(2, 0, "kthreadd", "", Root, 0, 1, 0, 0.0, 2),
    entry(15, 2, "rcu_preempt", "", Root, 0, 1, 0, 0.004, 2),
    entry(16, 2, "ksoftirqd/0", "", Root, 0, 1, 0, 0.001, 2),
    entry(214, 2, "kworker/u32:2", "", Root, 1, 1, 0, 0.006, 2),
    entry(398, 1, "systemd-journal", "/usr/lib/systemd/systemd-journald", Root, 2, 1, 29_440, 0.001, 10),
    entry(731, 1, "dbus-daemon", "@dbus-daemon --system --address=systemd: --nofork --nopidfile --systemd-activation --syslog-only", Root, 4, 1, 6_144, 0.001, 11),
    entry(742, 1, "systemd-logind", "/usr/lib/systemd/systemd-logind", Root, 4, 1, 8_960, 0.0005, 12),
    entry(760, 1, "python3", "/usr/bin/python3 -I -B /usr/lib/seeddesk/privileged-service.py", Root, 5, 2, 21_504, 0.0005, 20),
    entry(763, 1, "python3", "/usr/bin/python3 -I -B /usr/lib/seeddesk/network-service.py", Root, 5, 2, 23_808, 0.001, 21),
    entry(1104, 1, "seeddesk-spawne", "/usr/lib/seeddesk/spawner/seeddesk-spawner --console-login seeddesk", Root, 21, 1, 9_216, 0.0005, 30),
    entry(1109, 1, "seeddesk-spawne", "/usr/lib/seeddesk/spawner/seeddesk-spawner --background-work-holder", Root, 21, 1, 7_680, 0.0002, 31),
    entry(1131, 1104, "runuser", "/usr/sbin/runuser --login --whitelist-environment SEEDDESK_ACCOUNT_SESSION_DISPATCHED --shell /usr/lib/seeddesk/console-login --command account-v1 -- seeddesk", Root, 22, 1, 5_120, 0.0, 30),
    entry(1140, 1131, "console-login", "/usr/bin/python3 -I /usr/lib/seeddesk/console-login -c account-v1", Person, 22, 1, 11_776, 0.0, 30),
    entry(1146, 1104, "seeddesk-spawne", "/usr/lib/seeddesk/spawner/seeddesk-spawner --console-login seeddesk", X11Guard, 22, 1, 3_072, 0.0, 30),
    entry(1152, 1, "systemd", "/usr/lib/systemd/systemd --user", Person, 22, 1, 12_800, 0.0005, 40),
    entry(1168, 1104, "seeddesk-sessio", "seeddesk-session", Person, 23, 4, 22_528, 0.003, 50),
    entry(1191, 1168, "seeddesk", runtime!("artifact/seeddesk"), Person, 23, 18, 418_816, 0.34, 51),
    entry(1214, 1191, "seeddesk-deskto", runtime!("artifact/seeddesk-desktop"), Person, 24, 9, 262_144, 0.12, 52),
    entry(1220, 1191, "seeddesk-render", concat!(runtime!("artifact/seeddesk-renderer"), " --seeddesk-renderer-fd 41 --seeddesk-ring-fd 42"), Person, 24, 7, 186_368, 0.18, 53),
    entry(1233, 1191, "session-bus-hol", bus_holder!("app-task-manager --seeddesk-background"), Person, 25, 2, 6_400, 0.0, 60),
    entry(1236, 1233, "dbus-daemon", APPLICATION_BUS, Person, 25, 1, 4_352, 0.0, 60),
    entry(1241, 1233, "app-task-manage", generation!("app-task-manager --seeddesk-background"), Person, 25, 3, 31_744, 0.02, 60),
    entry(1250, 1191, "session-bus-hol", bus_holder!("app-stopwatch --seeddesk-background"), Person, 25, 2, 6_272, 0.0, 61),
    entry(1253, 1250, "dbus-daemon", APPLICATION_BUS, Person, 25, 1, 4_224, 0.0, 61),
    entry(1258, 1250, "app-stopwatch", generation!("app-stopwatch --seeddesk-background"), Person, 25, 2, 17_920, 0.001, 61),
    entry(1262, 1191, "session-bus-hol", bus_holder!("app-settings --seeddesk-background"), Person, 25, 2, 6_336, 0.0, 62),
    entry(1265, 1262, "dbus-daemon", APPLICATION_BUS, Person, 25, 1, 4_288, 0.0, 62),
    entry(1270, 1262, "app-settings", generation!("app-settings --seeddesk-background"), Person, 25, 3, 24_064, 0.001, 62),
    entry(1402, 1191, "mutator", generation!("mutator"), Person, 31, 6, 49_152, 0.01, 70),
    entry(1411, 1402, "mutator-ui", generation!("mutator --seeddesk-mutator-frontend"), Person, 31, 14, 327_680, 0.06, 70),
    entry(1418, 1402, "sdscheduler", concat!(runtime!("artifact/sdscheduler"), " --service --repo /home/seeddesk/projects/SeedDesk"), Person, 32, 5, 37_888, 0.01, 71),
    entry(1517, 1191, "merge-manager", generation!("merge-manager"), Person, 33, 5, 43_008, 0.005, 72),
    entry(2204, 1402, "mutator", generation!("mutator --seeddesk-mutator-chat-host"), Person, 412, 8, 65_536, 0.01, 73),
    entry(2209, 2204, "bwrap", "/usr/bin/bwrap --die-with-parent --new-session --unshare-pid --cap-drop ALL -- claude", Person, 412, 1, 1_792, 0.0, 73),
    entry(2211, 2209, "bwrap", "/usr/bin/bwrap --die-with-parent --new-session --unshare-pid --cap-drop ALL -- claude", Person, 412, 1, 1_536, 0.0, 73),
    entry(2215, 2211, "claude", "claude --print --input-format stream-json --output-format stream-json --model claude-opus-5-5", Person, 413, 12, 389_120, 0.08, 73),
    entry(2380, 1402, "mutator", generation!("mutator --seeddesk-mutator-chat-host"), Person, 890, 8, 63_488, 0.01, 74),
    entry(2384, 2380, "bwrap", "/usr/bin/bwrap --die-with-parent --new-session --unshare-pid --cap-drop ALL -- codex app-server", Person, 890, 1, 1_792, 0.0, 74),
    entry(2386, 2384, "bwrap", "/usr/bin/bwrap --die-with-parent --new-session --unshare-pid --cap-drop ALL -- codex app-server", Person, 890, 1, 1_536, 0.0, 74),
    entry(2390, 2386, "codex", "codex app-server", Person, 891, 10, 122_880, 0.02, 74),
    entry(4012, 1191, "session-bus-hol", bus_holder!("app-calculator"), Person, 5210, 2, 6_400, 0.0, 80),
    entry(4015, 4012, "dbus-daemon", APPLICATION_BUS, Person, 5210, 1, 4_352, 0.0, 80),
    entry(4019, 4012, "app-calculator", generation!("app-calculator"), Person, 5210, 4, 94_208, 0.01, 80),
    entry(9417, 1191, "session-bus-hol", bus_holder!("app-task-manager"), Person, OPENED, 2, 6_400, 0.0, 81),
    entry(9420, 9417, "dbus-daemon", APPLICATION_BUS, Person, OPENED, 1, 4_352, 0.0, 81),
    entry(9424, 9417, "app-task-manage", generation!("app-task-manager"), Person, OPENED, 5, 90_112, 0.03, 81),
];

/// A number in `0..1` drawn from `seed` and the second `t`, the same in every
/// recording: SplitMix64's finaliser over both.
fn wobble(seed: u64, t: u64) -> f64 {
    let mut z = seed
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(t.wrapping_mul(0xD1B5_4A32_D192_ED03));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    (z >> 11) as f64 / (1_u64 << 53) as f64
}

#[derive(Default)]
pub struct Stage {
    boot: Option<u64>,
    opened: u64,
    samples: VecDeque<Arc<record::Sample>>,
    newest: Option<u64>,
    revision: u64,
    busiest: Option<String>,
}

impl Stage {
    pub fn sample(&mut self, request: SampleRequest) -> Snapshot {
        self.sample_at(request, record::now_seconds())
    }

    pub(crate) fn sample_at(&mut self, request: SampleRequest, now: u64) -> Snapshot {
        let first = self.boot.is_none();
        let boot = *self.boot.get_or_insert_with(|| {
            self.opened = now;
            now.saturating_sub(UPTIME_AT_OPEN)
        });
        let base = self.revision;
        self.revision = self.revision.wrapping_add(1);
        let mut history = record::HistoryChange {
            base,
            revision: self.revision,
            reset: false,
            appended: Vec::new(),
            evicted: Vec::new(),
        };
        let from = self
            .newest
            .map_or(now.saturating_sub(HISTORY_BEFORE_OPEN), |newest| newest + 1)
            .max(now.saturating_sub(record::RETAINED_SAMPLES as u64 - 1));
        for t in from..=now {
            let table = self.table_at(boot, t);
            let sample = Arc::new(record::sample_of(
                &self.machine_at(boot, t, &table),
                &table.rows,
                &[],
                false,
                t,
            ));
            self.samples.push_back(sample.clone());
            history.appended.push(sample);
            if self.samples.len() > record::RETAINED_SAMPLES {
                history.evicted.extend(self.samples.pop_front());
            }
            self.newest = Some(t);
        }
        let table = self.table_at(boot, now);
        let machine = self.machine_at(boot, now, &table);
        let machines = answer(&request.machines);
        let mut snapshot = crate::worker::finish(
            request,
            first,
            Some(machine),
            Some(now),
            history,
            &self.samples,
            self.busiest.as_deref(),
            table,
        );
        self.busiest = snapshot
            .busiest
            .and_then(|index| Some(snapshot.machine.as_ref()?.disks.get(index)?.name.clone()));
        snapshot.table_available = true;
        snapshot.machines = machines;
        snapshot
    }

    /// When `entry` started, in seconds since the epoch.
    fn started(&self, boot: u64, entry: &Entry) -> u64 {
        if entry.started == OPENED {
            self.opened
        } else {
            boot + entry.started
        }
    }

    fn table_at(&self, boot: u64, t: u64) -> ProcessTable {
        let rows: Vec<ProcessReading> = SESSION
            .iter()
            .filter(|entry| self.started(boot, entry) <= t)
            .map(|entry| {
                let started = self.started(boot, entry);
                let seed = entry.pid as u64;
                let load = entry.work * (0.55 + 0.9 * wobble(seed, t)) / PROCESSORS as f64;
                let ran = t.saturating_sub(started);
                let memory = entry.memory * KIB;
                ProcessReading {
                    process: Process {
                        pid: entry.pid,
                        parent: entry.parent,
                        name: system::process_name(
                            entry.comm,
                            &arguments(entry.command),
                            entry.command.is_empty(),
                        ),
                        command: if entry.command.is_empty() {
                            format!("[{}]", entry.comm)
                        } else {
                            entry.command.to_owned()
                        },
                        kernel_thread: entry.command.is_empty(),
                        state: if load > 0.02 {
                            system::State::Running
                        } else if entry.command.is_empty() {
                            system::State::Idle
                        } else {
                            system::State::Sleeping
                        },
                        cpu_ticks: (entry.work * (ran * TICKS_PER_SECOND) as f64) as u64,
                        nice: 0,
                        start_ticks: started.saturating_sub(boot) * TICKS_PER_SECOND,
                        started_at: i64::try_from(started).ok(),
                        threads: entry.threads,
                        memory: memory
                            + (memory / 200) * (wobble(seed ^ 0x5eed, t) * load * 40.0) as u64,
                        user: entry.account.name().to_owned(),
                    },
                    load: Some(load.clamp(0.0, 1.0)),
                    gpu: None,
                    vram: None,
                    // Traffic is counted by control group, and stands in the
                    // row of one process of it.
                    network: SESSION
                        .iter()
                        .find(|each| each.group == entry.group)
                        .filter(|first| first.pid == entry.pid)
                        .map(|_| system::ProcessNetwork {
                            received_per_second: (load * wobble(seed ^ 0xAE7, t) * 4.0e5) as u64,
                            sent_per_second: (load * wobble(seed ^ 0x5E7, t) * 1.0e5) as u64,
                        }),
                    network_cgroup: Some(entry.group),
                    dedicated_cores: false,
                    dedicated_core_count: None,
                    disk: Some(system::ProcessDisk {
                        read_per_second: (load * wobble(seed ^ 0x4EAD, t) * 4.0e6) as u64,
                        written_per_second: (load * wobble(seed ^ 0xD15C, t) * 1.2e7) as u64,
                        waited: Some(0.0),
                    }),
                }
            })
            .collect();
        let threads = rows.iter().map(|row| u64::from(row.process.threads)).sum();
        ProcessTable {
            rows,
            recent_network: Vec::new(),
            threads,
            network_recorded: true,
            disk_stale: None,
        }
    }

    fn machine_at(&self, boot: u64, t: u64, table: &ProcessTable) -> Machine {
        let work: f64 = table.rows.iter().filter_map(|row| row.load).sum();
        let core_load: Vec<Option<f64>> = (0..PROCESSORS as u64)
            .map(|core| {
                let share = work * (0.4 + 1.2 * wobble(0xC0DE + core, t)) + 0.01;
                Some(share.clamp(0.0, 1.0))
            })
            .collect();
        let cpu_load = core_load.iter().flatten().sum::<f64>() / PROCESSORS as f64;
        let used = table.rows.iter().map(|row| row.process.memory).sum::<u64>() + MEMORY_BESIDES;
        let available = MEMORY_TOTAL.saturating_sub(used);
        let uptime = t.saturating_sub(boot);
        let received = 18_000 + (wobble(0xAE7, t) * 160_000.0) as u64;
        let sent = 4_000 + (wobble(0x5E7, t) * 36_000.0) as u64;
        let written = (wobble(0xD15C, t) * 2_400_000.0) as u64;
        Machine {
            uptime,
            load_average: [
                cpu_load * PROCESSORS as f64 * 1.1,
                cpu_load * PROCESSORS as f64 * 0.9 + 0.2,
                cpu_load * PROCESSORS as f64 * 0.8 + 0.3,
            ],
            busy_ticks: (cpu_load * (uptime * TICKS_PER_SECOND * PROCESSORS as u64) as f64) as u64,
            running: 1 + (wobble(0x2E4, t) * 3.0) as u64,
            memory: system::Memory {
                total: MEMORY_TOTAL,
                available,
                free: available.saturating_sub(MEMORY_CACHED),
                buffers: 312 * 1024 * 1024,
                cached: MEMORY_CACHED,
                swap_total: 8 * GIB,
                swap_free: 8 * GIB,
            },
            graphics: system::Graphics::default(),
            network: system::Network {
                interfaces: 1,
                received_per_second: Some(received),
                sent_per_second: Some(sent),
            },
            solid_state_drives: None,
            storage_freshness: crate::storage::StorageFreshness::default(),
            disks: vec![disks::Disk {
                name: DISK.to_owned(),
                model: None,
                size: DISK_SIZE,
                rotational: Some(false),
                busy: Some((written as f64 / 120_000_000.0).clamp(0.0, 1.0)),
                read_per_second: Some((wobble(0x4EAD, t) * 400_000.0) as u64),
                written_per_second: Some(written),
            }],
            io_pressure: Some(0.0),
            cpu_load: Some(cpu_load.clamp(0.0, 1.0)),
            core_load,
            core_ids: Vec::new(),
        }
    }
}

fn arguments(command: &str) -> Vec<String> {
    command
        .split(' ')
        .filter(|argument| !argument.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The machine list of a recording, which is the recording's own home's:
/// nothing, and nothing kept.
fn answer(request: &MachinesRequest) -> MachinesAnswer {
    MachinesAnswer {
        list: (request.load || request.save.is_some()).then(Vec::new),
        saved: request.save.clone().map(|list| (list, Ok(()))),
        suggestions: request.suggest.then(Vec::new),
    }
}

/// A recording changes nothing on the machine it runs on: the processes the
/// window lists are not that machine's. Every change is answered as SeedDesk
/// answers when it does not answer at all.
pub fn refuse(job: Control) -> Answer {
    let refused = || crate::locale::error("SeedDesk did not answer.", &[]);
    match job {
        Control::Cores { menu, pid, ticks } => Answer::Cores {
            menu,
            pid,
            ticks,
            outcome: Err(refused()),
        },
        Control::Change { operation, change } => Answer::Change {
            operation,
            change,
            outcome: Err(refused()),
        },
        Control::Suspend { operation, change } => Answer::Suspend {
            operation,
            change,
            outcome: Err(refused()),
        },
        Control::End { operation, change } => Answer::End {
            operation,
            change,
            outcome: Err(refused()),
        },
        Control::EndBranch { operation, change } => Answer::EndBranch {
            operation,
            change,
            outcome: Err(refused()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, Arrangement};
    use crate::test_support::empty_app;
    use seeddesk_app_window::shell::{test::TestWindow, BTN_RIGHT};
    use std::collections::{BTreeMap, BTreeSet};

    /// A recording's first second: the session's start, `2026-01-01 12:00 UTC`, and
    /// the lead-in before the first kept frame.
    const OPENED_AT: u64 = 1_767_268_801;

    fn request(app: &mut App) -> SampleRequest {
        app.refresh();
        app.take_sample().expect("the window asks for a reading")
    }

    fn watched(seconds: u64) -> App {
        let mut app = empty_app();
        let mut stage = Stage::default();
        for t in OPENED_AT..=OPENED_AT + seconds {
            let request = request(&mut app);
            app.sample_finished(stage.sample_at(request, t));
        }
        app
    }

    #[test]
    fn every_take_reads_the_same_session() {
        let take = || {
            let mut app = empty_app();
            let mut stage = Stage::default();
            (OPENED_AT..OPENED_AT + 6)
                .map(|t| {
                    let request = request(&mut app);
                    let snapshot = stage.sample_at(request, t);
                    let reading = (
                        snapshot.machine.clone(),
                        snapshot.table.clone(),
                        snapshot.taken,
                        snapshot.history.reset,
                        snapshot
                            .history
                            .appended
                            .iter()
                            .map(|sample| (**sample).clone())
                            .collect::<Vec<_>>(),
                    );
                    app.sample_finished(snapshot);
                    reading
                })
                .collect::<Vec<_>>()
        };
        let first = take();
        assert_eq!(first, take());
        assert_ne!(first[1].0, first[2].0);
        assert_ne!(first[1].1, first[2].1);
    }

    #[test]
    fn the_window_opens_on_recorded_history_and_follows_it_a_second_at_a_time() {
        let mut app = empty_app();
        let mut stage = Stage::default();
        let opened = stage.sample_at(request(&mut app), OPENED_AT);
        assert!(opened.history.reset);
        assert_eq!(
            opened.history.appended.len() as u64,
            HISTORY_BEFORE_OPEN + 1
        );
        let revision = opened.history.revision;
        app.sample_finished(opened);
        let again = stage.sample_at(request(&mut app), OPENED_AT);
        assert!(!again.history.reset, "the window kept up");
        assert_eq!(again.history.base, revision);
        assert!(again.history.appended.is_empty());
        app.sample_finished(again);
        let later = stage.sample_at(request(&mut app), OPENED_AT + 2);
        assert!(!later.history.reset);
        assert_eq!(
            later
                .history
                .appended
                .iter()
                .map(|sample| sample.taken)
                .collect::<Vec<_>>(),
            [OPENED_AT + 1, OPENED_AT + 2]
        );
        app.sample_finished(later);
        assert_eq!(app.reading.machine.uptime, UPTIME_AT_OPEN + 2);
    }

    #[test]
    fn every_reading_is_one_a_machine_could_give() {
        let mut stage = Stage::default();
        let mut app = empty_app();
        for t in OPENED_AT..OPENED_AT + 600 {
            let snapshot = stage.sample_at(request(&mut app), t);
            let machine = snapshot.machine.as_ref().expect("a machine");
            assert!(machine.plausible(), "at {t}: {machine:?}");
            assert_eq!(machine.processors(), PROCESSORS);
            for row in &snapshot.table.rows {
                let load = row.load.expect("a load");
                assert!((0.0..=1.0).contains(&load), "{row:?}");
            }
            app.sample_finished(snapshot);
        }
    }

    #[test]
    fn the_session_is_a_consistent_process_tree() {
        let pids: BTreeSet<i32> = SESSION.iter().map(|entry| entry.pid).collect();
        assert_eq!(pids.len(), SESSION.len(), "every number once");
        let by_pid: BTreeMap<i32, &Entry> =
            SESSION.iter().map(|entry| (entry.pid, entry)).collect();
        for entry in SESSION {
            assert!(entry.comm.len() <= 15, "{entry:?}: comm holds 15 bytes");
            assert!(entry.memory > 0 || entry.command.is_empty(), "{entry:?}");
            match by_pid.get(&entry.parent) {
                None => assert!(entry.pid <= 2 && entry.parent == 0, "{entry:?}"),
                Some(parent) => {
                    assert!(
                        parent.started <= entry.started,
                        "{entry:?} before {parent:?}"
                    );
                    // The person's account never runs under the machine's
                    // but where the login hands it over.
                    if parent.account == Account::Person {
                        assert_eq!(entry.account, Account::Person, "{entry:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn nothing_shown_comes_from_the_recording_machine() {
        let app = watched(1);
        assert!(!app.reading.processes.is_empty());
        for row in &app.reading.processes {
            let process = &row.process;
            assert!(
                matches!(
                    process.user.as_str(),
                    "root" | "seeddesk" | "seeddesk-x11-guard"
                ),
                "{process:?}"
            );
            let homes = process.command.matches("/home/").count();
            assert_eq!(
                homes,
                process.command.matches("/home/seeddesk/").count(),
                "{process:?}"
            );
            for private in ["/tmp/", "/media/", "/mnt/"] {
                assert!(!process.command.contains(private), "{process:?}");
            }
            // The numbers are the stage's, not this machine's.
            assert!(SESSION.iter().any(|entry| entry.pid == process.pid));
        }
    }

    #[test]
    fn the_tree_shows_how_seeddesk_is_built_without_a_click() {
        let mut app = watched(1);
        app.arrange(Arrangement::Tree);
        let shown: Vec<(i32, &str, usize)> = app
            .view
            .iter()
            .zip(&app.shapes)
            .map(|(row, shape)| (row.process.pid, row.process.name.as_str(), shape.depth))
            .collect();
        let row = |pid: i32| {
            *shown
                .iter()
                .find(|row| row.0 == pid)
                .unwrap_or_else(|| panic!("{pid} is not in sight: {shown:?}"))
        };
        // From the machine's first process to the person's windows, each
        // part stands under the one that started it, in sight.
        for (child, parent, name) in [
            (1104, 1, "seeddesk-spawner"),
            (1168, 1104, "seeddesk-session"),
            (1191, 1168, "seeddesk"),
            (1214, 1191, "seeddesk-desktop"),
            (1220, 1191, "seeddesk-renderer"),
            (1233, 1191, "session-bus-holder"),
            (1402, 1191, "mutator"),
            (1411, 1402, "mutator"),
            (1418, 1402, "sdscheduler"),
            (2204, 1402, "mutator"),
            (1517, 1191, "merge-manager"),
            (4012, 1191, "session-bus-holder"),
            (9417, 1191, "session-bus-holder"),
        ] {
            assert_eq!(row(child).1, name, "{shown:?}");
            assert_eq!(
                row(child).2,
                row(parent).2 + 1,
                "{child} under {parent}: {shown:?}"
            );
        }
        // An application's own processes stay folded under its launcher.
        assert!(shown.iter().all(|row| row.0 != 4019), "{shown:?}");
        assert_eq!(row(1).2, 0);
    }

    #[test]
    fn the_apps_list_names_each_app_and_asks_before_ending_one() {
        use crate::app::{MenuItem, RowId, Tab};
        use crate::layout;
        use crate::test_support::open_window;
        let mut app = watched(1);
        app.titles_learned(crate::titles::titles(&[
            ("calculator", "Calculator"),
            ("mutator", "SeedDesk Mutator"),
            ("settings", "Settings"),
            ("stopwatch", "Stopwatch"),
            ("task-manager", "Task Manager"),
        ]));
        app.own_pid = 9424;
        app.arrange(Arrangement::Apps);
        assert_eq!(app.tab, Tab::Processes);
        // Every app stands under a helper SeedDesk starts it with, and none is
        // called by that one's name.
        assert!(app
            .view
            .iter()
            .all(|row| row.process.name != "session-bus-holder"));
        let calculator = app.index_of(RowId::App(4012)).expect("Calculator's row");
        assert_eq!(app.view[calculator].process.name, "Calculator");

        let mut window = open_window(1000, 760, app);
        let place = |window: &TestWindow<crate::TaskManager>, row| {
            let app = &window.app().app;
            let index = app.index_of(row).expect("a row");
            (index, layout::processes(app).table)
        };
        let (index, table) = place(&window, RowId::App(4012));
        let arrow = layout::disclosure(&window.app().app, &table, index).expect("its arrow");
        window.click_in(arrow);
        assert_eq!(
            place(&window, RowId::App(4012)).0,
            index,
            "it opens where it stands"
        );
        let shown: Vec<String> = window
            .shown_lines()
            .into_iter()
            .map(|(line, _)| line)
            .collect();
        for line in [
            "Calculator",
            "3 processes",
            "app-calculator",
            "session-bus-holder",
        ] {
            assert!(shown.iter().any(|shown| shown == line), "{line}: {shown:?}");
        }

        for (row, buttons) in [(4012, 5), (9417, 3)] {
            let (index, table) = place(&window, RowId::App(row));
            window
                .hover(table.row(index))
                .press(BTN_RIGHT)
                .release(BTN_RIGHT);
            let (_, end) = layout::process_menu(&window.app().app)
                .expect("a menu")
                .items()
                .into_iter()
                .find(|(item, _)| *item == MenuItem::EndTask)
                .expect("End task…");
            window.click_in(end);
            let question = window.app().app.question.clone().expect("a question");
            assert_eq!(question.view.choices().len(), buttons, "{row}");
            window.press_key(crate::app::Key::Escape);
        }
    }

    #[test]
    fn a_script_finds_the_arrangements_and_the_rows_by_name() {
        let mut app = watched(1);
        app.resized(crate::theme::INITIAL_WIDTH, crate::theme::INITIAL_HEIGHT);
        for arrangement in [Arrangement::List, Arrangement::Tree] {
            app.arrange(arrangement);
            let inventory = crate::inspect::inventory(&app, 128);
            assert!(inventory.is_available());
            crate::inspect::within_the_text_contract(&inventory);
            let named = |role: &str, label: &str| {
                inventory
                    .nodes
                    .iter()
                    .any(|node| node.role == role && node.label == label)
            };
            for choice in ["List", "Tree", "Apps"] {
                assert!(named("radio_button", choice), "{arrangement:?}: {choice}");
            }
            assert!(named("list-item", "seeddesk (1191)"), "{arrangement:?}");
        }
    }

    #[test]
    fn a_recording_changes_nothing_on_the_machine() {
        let Answer::Cores { outcome, .. } = refuse(Control::Cores {
            menu: 1,
            pid: 1,
            ticks: 0,
        }) else {
            panic!("a cores answer");
        };
        assert!(outcome.is_err());
        let Answer::End { outcome, .. } = refuse(Control::End {
            operation: 1,
            change: crate::app::ProcessEnd {
                pid: 1,
                start_ticks: 0,
                name: "systemd".into(),
                ending: crate::ending::Ending::Forced,
            },
        }) else {
            panic!("an answer for the end");
        };
        assert!(outcome.is_err());
    }
}
