//! What a sealed copy may start, and when.
//!
//! Every sealed test is a fresh copy of its whole test executable, and what it
//! opens — a headless broker with the real desktop generation, or a Mutator
//! window with its chat hosts, agent sandboxes and provider doubles — holds
//! tens to hundreds of megabytes. Previously, a stress run started the test
//! executables by hand, outside any admission: hundreds of sealed copies ran
//! at once in the person's own session, nothing weighed their memory, the
//! machine has no swap, and the kernel's OOM killer took the person's
//! browser, games and agents before the screens went black.
//!
//! So a sealed test starts its copy only
//!
//! - **inside a job the scheduler admitted** ([`check_admitted`]): the
//!   scheduler's supervisor gives every run it starts a lease ([`LEASE_ENV`]),
//!   a byte it holds for as long as the run lasts and a record, written once
//!   before the run starts, that carries the lease's token. A lease whose byte
//!   nobody holds, whose record names another token, or that is missing
//!   refuses the test before it starts anything, and says how to run it
//!   through the scheduler instead. A variable copied from an ended job, or
//!   written by hand, holds nothing.
//! - **once memory allows it** ([`admit_copy`]): the copies one test process
//!   runs at once are bounded by the memory the host has available and, where
//!   it can be read, by the room the process's cgroup ceilings leave, less a
//!   headroom. A copy that is still growing towards its expected footprint is
//!   counted at that footprint. The first copy of a process always starts, so
//!   a process whose copies all ended can never wait for itself; a wait lasts
//!   only as long as copies it started run, is reported while it lasts, and
//!   ends with a failure naming what it waited for after [`ADMISSION_HANG_GUARD`].

use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard};
// Waiting for memory is real time spent by the test runner itself, and the
// seal's hang guard is the one reading of it a test may make.
use crate::hang_guard;
use std::time::{Duration, Instant};

/// Where the scheduler names an admitted job's lease.
/// `leaseHolder` in `sdscheduler/src/host.cpp` holds it.
pub const LEASE_ENV: &str = "SEEDDESK_TEST_WORKER_LEASE";
/// The worker CPUs the scheduler admitted the job with. It reaches a sealed
/// copy so that nothing the copy starts asks the scheduler again.
pub const ADMITTED_ENV: &str = "SEEDDESK_TEST_WORKER_CPUS";
const LEASE_FORMAT_VERSION: &str = "1";

pub const HOW_TO_RUN: &str = "Run it through the scheduler instead: \
     `./scripts/cargo.sh test -p <package> -- <test name>` for a hand run, \
     `make job ID=<job>` for a whole Test Job (`make job ID=<job> ONLY=<test or module> \
     REPEAT=<n>` repeats one test or module), or `make check`. Never start a test \
     executable directly, and never run several at once beside the scheduler";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    byte: u64,
    record: u64,
    size: u64,
    token: String,
    path: PathBuf,
}

impl Lease {
    /// Reads a lease's value: `1:<byte>:<record>:<size>:<token>:<path>`.
    pub fn parse(value: &OsStr) -> Result<Self, String> {
        let bytes = value.as_bytes();
        let mut parts = bytes.splitn(6, |byte| *byte == b':');
        let mut next = || parts.next().unwrap_or_default();
        let (version, byte, record, size, token, path) =
            (next(), next(), next(), next(), next(), next());
        let number = |field: &[u8]| -> Option<u64> {
            if field.is_empty() || !field.iter().all(u8::is_ascii_digit) {
                return None;
            }
            std::str::from_utf8(field).ok()?.parse().ok()
        };
        let malformed = || format!("{LEASE_ENV} is not a lease: {value:?}");
        if version != LEASE_FORMAT_VERSION.as_bytes()
            || token.is_empty()
            || !token.iter().all(u8::is_ascii_alphanumeric)
            || !path.starts_with(b"/")
        {
            return Err(malformed());
        }
        let (Some(byte), Some(record), Some(size)) = (number(byte), number(record), number(size))
        else {
            return Err(malformed());
        };
        if !(8..=1 << 20).contains(&size) {
            return Err(malformed());
        }
        Ok(Self {
            byte,
            record,
            size,
            token: String::from_utf8_lossy(token).into_owned(),
            path: PathBuf::from(OsStr::from_bytes(path)),
        })
    }

    /// Retries on record changes up to LEASE_RECORD_SETTLE while the byte lock is held to survive
    /// in-place rewrites by the old scheduler.
    pub fn standing(&self) -> Result<(), String> {
        let settle = hang_guard::deadline(LEASE_RECORD_SETTLE);
        // Watch for changes before the first read so rewrites between reading and waiting are not
        // missed.
        let rewrites = match seeddesk_wait::Changes::of(&self.path) {
            Ok(rewrites) => rewrites,
            // A lease file that is not there cannot be read either, and the
            // reading says so in its own words.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return self.standing_while(|| false);
            }
            Err(error) => {
                return Err(format!(
                    "the lease file {} cannot be watched for its rewrites: {error}",
                    self.path.display()
                ))
            }
        };
        self.standing_while(|| {
            rewrites
                .wait(&|| hang_guard::remaining(settle))
                .unwrap_or(false)
        })
    }

    fn standing_while(&self, mut wait: impl FnMut() -> bool) -> Result<(), String> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&self.path)
            .map_err(|error| {
                format!(
                    "the lease file {} cannot be opened: {error}",
                    self.path.display()
                )
            })?;
        loop {
            if !byte_held(&file, self.byte)
                .map_err(|error| format!("the lease's byte cannot be asked about: {error}"))?
            {
                return Err(
                    "nothing holds the lease, so the job it was given to has ended".to_owned(),
                );
            }
            if self.record_carries_token(&file) {
                return Ok(());
            }
            if !wait() {
                return Err(
                    "the lease's record names another lease, so the job it was given to has ended"
                        .to_owned(),
                );
            }
        }
    }

    fn record_carries_token(&self, file: &std::fs::File) -> bool {
        let mut length = [0_u8; 4];
        let payload = file
            .read_exact_at(&mut length, self.record)
            .ok()
            .map(|()| u32::from_be_bytes(length) as u64)
            .filter(|length| *length > 0 && *length <= self.size - 4)
            .and_then(|length| {
                let mut payload = vec![0_u8; length as usize];
                file.read_exact_at(&mut payload, self.record + 4)
                    .ok()
                    .map(|()| payload)
            });
        let expected = format!("\"lease\":\"{}\"", self.token);
        payload.is_some_and(|payload| {
            payload
                .windows(expected.len())
                .any(|window| window == expected.as_bytes())
        })
    }
}

pub(crate) fn lease_file() -> Option<PathBuf> {
    Lease::parse(&std::env::var_os(LEASE_ENV)?)
        .ok()
        .map(|lease| lease.path)
}

/// Whether another open file description holds a write lock on `byte`.
fn byte_held(file: &std::fs::File, byte: u64) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    // SAFETY: `flock` is a plain C struct, zero is a valid value for every
    // field, and F_OFD_GETLK only writes into the struct it is handed.
    unsafe {
        let mut request: libc::flock = std::mem::zeroed();
        request.l_type = libc::F_WRLCK as libc::c_short;
        request.l_whence = libc::SEEK_SET as libc::c_short;
        request.l_start = libc::off_t::try_from(byte).map_err(io::Error::other)?;
        request.l_len = 1;
        if libc::fcntl(file.as_raw_fd(), libc::F_OFD_GETLK, &mut request) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(request.l_type != libc::F_UNLCK as libc::c_short)
    }
}

pub fn check_admitted(lease: Option<&OsStr>) -> Result<(), String> {
    let Some(value) = lease.filter(|value| !value.is_empty()) else {
        return Err(format!(
            "{LEASE_ENV} is not set, so this runs in no job the scheduler admitted"
        ));
    };
    Lease::parse(value)?.standing()
}

pub fn refusal(name: &str, reason: &str) -> String {
    format!(
        "{name} is a sealed test and requires admission by the scheduler: {reason}. \
         The scheduler controls concurrent tests to avoid exhausting available memory. {HOW_TO_RUN}."
    )
}

/// Peak per-copy memory budget based on scheduler measurements: 34-46 MiB headless, 55-122 MiB
/// Mutator window, 77-90 MiB hosted window (up to 45 processes), plus ~290 MiB for bundled CJK font
/// parsing (447 MiB peak).
pub const COPY_ESTIMATE_BYTES: u64 = 512 * MIB;
/// Memory kept free beyond every copy's expected footprint: the desktop's own
/// growth, and the scheduler's other jobs'.
pub const HEADROOM_BYTES: u64 = 4 * GIB;
/// How long a copy waits for memory before its test fails as hung. A copy
/// waits only while copies its own process started run, each of them bounded
/// by its own test's hang guards, so a wait this long means one of them hung.
pub const ADMISSION_HANG_GUARD: Duration = Duration::from_secs(30 * 60);
/// Grace window for a lease record to appear absent, torn, or foreign while its byte lock is held,
/// outlasting scheduler descheduling mid-rewrite on loaded hosts.
pub const LEASE_RECORD_SETTLE: Duration = Duration::from_secs(10);
const WAIT_REPORT_INTERVAL: Duration = Duration::from_secs(30);
const WAIT_TICK: Duration = Duration::from_millis(250);
/// How long one reading of the running copies' memory stands for all of the
/// decisions taken meanwhile.
const READING_LIFETIME: Duration = Duration::from_millis(200);

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Room {
    pub available: u64,
    /// The least room any cgroup this process runs in leaves below its
    /// ceiling (`memory.high` or `memory.max`), where one is readable.
    pub cgroup: Option<u64>,
}

impl Room {
    fn least(&self) -> u64 {
        self.cgroup
            .map_or(self.available, |cgroup| cgroup.min(self.available))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryWait {
    pub needed: u64,
    pub room: u64,
    pub running: usize,
}

impl MemoryWait {
    pub fn describe(&self) -> String {
        format!(
            "a sealed copy expects to need {} MiB beside the {} still growing towards their own \
             and a {} MiB headroom, and only {} MiB are free for it",
            self.needed / MIB,
            match self.running {
                1 => "1 copy this test process runs".to_owned(),
                count => format!("{count} copies this test process runs"),
            },
            HEADROOM_BYTES / MIB,
            self.room / MIB,
        )
    }
}

/// Whether a copy expected to hold `estimate` may start beside the running
/// copies of this process, each holding `running_use` now and expected to
/// grow to `estimate`, in `room`. The first copy always starts.
pub fn decide(estimate: u64, running_use: &[u64], room: Room) -> Result<(), MemoryWait> {
    if running_use.is_empty() {
        return Ok(());
    }
    let growth: u64 = running_use
        .iter()
        .map(|used| estimate.saturating_sub(*used))
        .sum();
    let needed = estimate + growth;
    let room = room.least();
    if needed.saturating_add(HEADROOM_BYTES) <= room {
        Ok(())
    } else {
        Err(MemoryWait {
            needed,
            room,
            running: running_use.len(),
        })
    }
}

pub fn mem_available(meminfo: &str) -> Option<u64> {
    meminfo.lines().find_map(|line| {
        let value = line.strip_prefix("MemAvailable:")?;
        let kib: u64 = value.trim().strip_suffix("kB")?.trim().parse().ok()?;
        Some(kib * 1024)
    })
}

/// Test's own cgroup from rust_test_runtime.py; excluded from cgroup_room so its per-test limit
/// does not block a second copy.
pub const OWN_CGROUP_ENV: &str = "SEEDDESK_TEST_OWN_CGROUP";

/// Minimum headroom below `memory.high` or `memory.max` from `own` up to cgroup `root`, skipping
/// `exempt` ([`OWN_CGROUP_ENV`]) and counting anon+shared memory like the scheduler; `None` if
/// unreadable (e.g. hidden namespace).
pub fn cgroup_room(root: &Path, own: &str, exempt: Option<&Path>) -> Option<u64> {
    let mut least: Option<u64> = None;
    let mut directory = root.join(own.trim_start_matches('/'));
    loop {
        let ceiling = ["memory.high", "memory.max"]
            .iter()
            .filter(|_| exempt != Some(directory.as_path()))
            .filter_map(|file| std::fs::read_to_string(directory.join(file)).ok())
            .filter_map(|value| value.trim().parse::<u64>().ok())
            .min();
        if let Some(ceiling) = ceiling {
            let used = std::fs::read_to_string(directory.join("memory.stat"))
                .ok()
                .map(|statistics| {
                    statistics
                        .lines()
                        .filter_map(|line| line.split_once(' '))
                        .filter(|(name, _)| matches!(*name, "anon" | "shmem"))
                        .filter_map(|(_, value)| value.trim().parse::<u64>().ok())
                        .sum::<u64>()
                });
            if let Some(used) = used {
                let room = ceiling.saturating_sub(used);
                least = Some(least.map_or(room, |least| least.min(room)));
            }
        }
        if directory == root || !directory.pop() || !directory.starts_with(root) {
            return least;
        }
    }
}

fn host_room() -> Room {
    let available = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .as_deref()
        .and_then(mem_available)
        .unwrap_or(0);
    let cgroup = std::fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("0::").map(str::to_owned))
        })
        .and_then(|own| {
            let exempt = std::env::var_os(OWN_CGROUP_ENV).map(PathBuf::from);
            cgroup_room(Path::new("/sys/fs/cgroup"), &own, exempt.as_deref())
        });
    Room { available, cgroup }
}

/// The copies this process runs: each the process `Command` started, which
/// the seal's reaper runs below, once it has started.
struct Copies {
    next: u64,
    running: Vec<(u64, Option<u32>)>,
    /// The most any one copy of this process was seen holding.
    largest: u64,
    reading: Option<(Instant, Vec<u64>)>,
    reported: Option<Instant>,
}

static COPIES: Mutex<Copies> = Mutex::new(Copies {
    next: 0,
    running: Vec::new(),
    largest: 0,
    reading: None,
    reported: None,
});
static COPY_ENDED: Condvar = Condvar::new();

fn copies() -> MutexGuard<'static, Copies> {
    COPIES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub struct CopyTicket {
    id: u64,
}

impl CopyTicket {
    pub fn started(&self, pid: u32) {
        let mut copies = copies();
        if let Some(entry) = copies.running.iter_mut().find(|(id, _)| *id == self.id) {
            entry.1 = Some(pid);
        }
        copies.reading = None;
    }
}

impl Drop for CopyTicket {
    fn drop(&mut self) {
        let mut copies = copies();
        copies.running.retain(|(id, _)| *id != self.id);
        copies.reading = None;
        drop(copies);
        COPY_ENDED.notify_all();
    }
}

pub fn admit_copy(name: &str) -> CopyTicket {
    let began = hang_guard::now();
    let mut copies = copies();
    loop {
        let running_use = running_use(&mut copies);
        let estimate = COPY_ESTIMATE_BYTES.max(copies.largest);
        match decide(estimate, &running_use, host_room()) {
            Ok(()) => {
                let id = copies.next;
                copies.next += 1;
                copies.running.push((id, None));
                copies.reading = None;
                return CopyTicket { id };
            }
            Err(wait) => {
                let waited = hang_guard::since(began);
                assert!(
                    waited < ADMISSION_HANG_GUARD,
                    "the sealed copy of {name} waited {} minutes for memory and gave up: {}. \
                     The copies this process runs have not ended in that time, so one of them \
                     is hung",
                    waited.as_secs() / 60,
                    wait.describe()
                );
                let now = hang_guard::now();
                if copies
                    .reported
                    .is_none_or(|reported| now.duration_since(reported) >= WAIT_REPORT_INTERVAL)
                    && waited >= WAIT_REPORT_INTERVAL
                {
                    copies.reported = Some(now);
                    // Straight to the process's own standard error, past the
                    // harness's capture, so a job's log shows the wait.
                    let _ = writeln!(
                        io::stderr(),
                        "The sealed copy of {name} has waited {} seconds for memory: {}. It \
                         starts once copies of this test process end.",
                        waited.as_secs(),
                        wait.describe()
                    );
                }
                copies = seeddesk_wait::wait_condvar_until(
                    &COPY_ENDED,
                    copies,
                    &seeddesk_wait::Once::after(WAIT_TICK),
                    |_| false,
                )
                .0;
            }
        }
    }
}

/// Sums unreclaimable memory below the seal's reaper only, excluding the parent-sharing fork
/// wrappers above it.
fn running_use(copies: &mut Copies) -> Vec<u64> {
    if copies.running.is_empty() {
        return Vec::new();
    }
    if let Some((taken, reading)) = &copies.reading {
        if hang_guard::since(*taken) < READING_LIFETIME && reading.len() == copies.running.len() {
            return reading.clone();
        }
    }
    let children = process_children();
    let reading: Vec<u64> = copies
        .running
        .iter()
        .map(|(_, pid)| pid.map_or(0, |pid| copy_memory(&children, pid)))
        .collect();
    copies.largest = reading
        .iter()
        .copied()
        .max()
        .unwrap_or(0)
        .max(copies.largest);
    copies.reading = Some((hang_guard::now(), reading.clone()));
    reading
}

fn process_children() -> std::collections::HashMap<u32, Vec<u32>> {
    let mut children: std::collections::HashMap<u32, Vec<u32>> = Default::default();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return children;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read(entry.path().join("stat")) else {
            continue;
        };
        let parent = stat
            .rsplitn(2, |byte| *byte == b')')
            .next()
            .and_then(|rest| std::str::from_utf8(rest).ok())
            .and_then(|rest| rest.split_whitespace().nth(1))
            .and_then(|parent| parent.parse::<u32>().ok());
        if let Some(parent) = parent {
            children.entry(parent).or_default().push(pid);
        }
    }
    children
}

/// The memory of everything below the reaper of the copy `Command` started
/// as `pid`: the copy, what it started and the orphans the reaper adopted.
fn copy_memory(children: &std::collections::HashMap<u32, Vec<u32>>, pid: u32) -> u64 {
    let reapers = children.get(&pid).cloned().unwrap_or_default();
    let mut pending: Vec<u32> = reapers
        .iter()
        .flat_map(|reaper| children.get(reaper).cloned().unwrap_or_default())
        .collect();
    let mut seen = std::collections::HashSet::new();
    let mut total = 0;
    while let Some(process) = pending.pop() {
        if !seen.insert(process) {
            continue;
        }
        pending.extend(children.get(&process).cloned().unwrap_or_default());
        total += process_memory(process);
    }
    total
}

fn process_memory(pid: u32) -> u64 {
    let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
        return 0;
    };
    status
        .lines()
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            matches!(name, "RssAnon" | "RssShmem").then_some(value)
        })
        .filter_map(|value| value.trim().strip_suffix("kB")?.trim().parse::<u64>().ok())
        .sum::<u64>()
        * 1024
}

pub(crate) fn require_admission(name: &str) {
    let lease: Option<OsString> = std::env::var_os(LEASE_ENV);
    if let Err(reason) = check_admitted(lease.as_deref()) {
        panic!("{}", refusal(name, &reason));
    }
}

#[cfg(test)]
mod tests;
