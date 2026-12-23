//! The measurement that runs whether or not this window is open.
//!
//! A task manager that only measures while somebody is looking at it can never
//! answer the question people open one for: *what was this machine doing a
//! minute ago, when it went slow?* A processor load is a change between two
//! readings, so a window that starts measuring when it opens has nothing to
//! show for the first second and nothing at all to say about the minutes
//! before that.
//!
//! So the measuring is not in the window. It is a process of its own — this
//! same executable, started with [`RECORD_ARGUMENT`] — which reads the machine
//! once a second and publishes what it read. SeedDesk starts it as the session
//! starts, because this app's manifest declares a background half, so by the
//! time anybody opens the window the minutes it is opened to ask about have
//! already been measured. A window that finds none running starts one itself,
//! which is what a session that is not SeedDesk gets; either way it outlives
//! the window and keeps measuring with nothing open at all. The window is the
//! frontend of that measurement and takes none of its own: everything it says
//! about the machine as a whole and the processes responsible for each graph
//! column is what the recorder published. The window still reads the fuller
//! process table for its Processes page, because commands, accounts, states,
//! and launch times are useful now but do not belong in history.
//!
//! Three files are the whole of the interface. The first two say what is true
//! now and stand in memory, in [`live_directory`], because one of them is
//! replaced every second for as long as the session lasts; the past stands on
//! the disk, in [`state_directory`]:
//!
//! - `recorder-v15.lock` is the exclusion. One machine has one measurement, and
//!   the kernel's own lock is what says so — a recorder that cannot take it
//!   exits rather than becoming a second one, and so does one whose lock is no
//!   longer the file a window would ask. A window asks the same lock whether a
//!   recorder is there at all.
//! - `measurement-v15.json` is the present: the newest reading of the machine,
//!   replaced whole by writing a temporary file beside it and renaming it into
//!   place, so a window never reads half a document.
//! - `history-v15.log` is the past: one line per reading, appended as it is taken.
//!   It is appended rather than rewritten because rewriting nearly three
//!   hours of samples once a second is needless writing, and it is compacted
//!   whenever it has grown to twice what is kept so it cannot grow without
//!   bound.
//!
//! Process history is deliberately narrow and short-lived. It keeps a process's
//! display name and PID only when that process was among the ten largest CPU,
//! resident-memory, GPU, graphics-memory, or network users in a
//! sample, for the same nearly three hours as the graph.
//! It never stores command lines, paths, accounts, window titles, or any process
//! outside those bounded contributor sets.
//!
//! Disk history is kept per physical disk by its kernel name — `nvme0n1`,
//! never a path — beside the machine's I/O pressure, so a window can draw any
//! disk's busy time and work out which disk was busiest from the history
//! alone.

use seeddesk_app_storage::homes::Home;
use seeddesk_app_storage::lock::{HeldLock, LockPurpose};
use seeddesk_app_storage::saved::{self, Format, Saved};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use serde::{Deserialize, Serialize};

pub(crate) use crate::history::{include_in_gpu_breakdown, sample_of};
use crate::history::{parse_sample, Names, MAX_HISTORY_BYTES, MAX_SAMPLE_BYTES};
#[cfg(test)]
use crate::history::{process_history, ProcessHistory};
#[cfg(test)]
use crate::history::{
    write_sample, COMPACT_AT_LINES, MAX_PROCESS_NAME_BYTES, MAX_RECORDED_PROCESSES,
};
pub use crate::history::{
    HistoricalProcess, HistoryLog, Sample, INTERVAL, PROCESS_SAMPLE_LIMIT, RETAINED_SAMPLES,
};
use crate::system::{Machine, MachineMonitor, Monitor, ProcessReading, RecentNetworkProcess};

/// Current epoch seconds for stamping and aging readings; uses the footage recorder's fixed wall
/// clock when active (`docs/agents/reference/FOOTAGE.md`) so recorded readings keep the same age
/// across takes.
pub fn now_seconds() -> u64 {
    seeddesk_app_window::footage::wall().map_or_else(crate::history::now_seconds, |wall| {
        wall.duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs())
    })
}

/// Contract flag passed by SeedDesk when the app manifest sets background = true; do not rename.
pub const RECORD_ARGUMENT: &str = "--seeddesk-background";

const SCHEMA: u32 = 15;

const DIRECTORY: &str = "seeddesk-task-manager";
// Versioned names let this recorder start during an app-only preview while an
// older background process still holds the previous lock. The two never write
// the same files, and the old one disappears at the next session start.
const MEASUREMENT: &str = "measurement-v15.json";
const HISTORY: &str = "history-v15.log";
const LOCK: &str = "recorder-v15.lock";
const RECORDING: LockPurpose = LockPurpose::named("task_manager_recorder");
const RECORDER_PROBE: LockPurpose = LockPurpose::named("task_manager_recorder_probe");

/// Read cap on the measurement file; real recorder documents are much smaller, so this only guards
/// against foreign files.
const MAX_MEASUREMENT_BYTES: u64 = 64 * 1024;
/// Missed-interval multiplier before a reading is treated as stopped rather than slow under load.
const STALE_INTERVALS: u64 = 5;

/// Current machine snapshot; closed schema (`deny_unknown_fields`) rejects unknown fields or
/// mismatched schema versions whole.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    interval_ms: u64,
    /// When it was read, in seconds since the Unix epoch.
    taken: u64,
    /// The same moment on the clock nobody sets, in milliseconds, which is what
    /// its age is told by.
    taken_monotonic_ms: u64,
    machine: Machine,
}

impl Saved for Document {
    const FORMAT: Format = Format::versioned("schema", SCHEMA, MAX_MEASUREMENT_BYTES)
        .compact()
        .owner_only()
        .expendable();
}

#[derive(Clone, Debug, PartialEq)]
pub struct Published {
    pub machine: Machine,
    /// When the reading above was taken, in seconds since the Unix epoch.
    pub taken: u64,
    pub taken_monotonic_ms: u64,
    pub interval_ms: u64,
    /// The graph readings and their process attribution, oldest first.
    pub history: Vec<Sample>,
}

impl Published {
    /// Whether so many readings have been missed by `now` that the recorder
    /// has stopped. The monotonic clock says so, which no time server moves
    /// and which stands still while the machine sleeps. A reading from later
    /// on that clock than now was taken before the machine started, and only
    /// the time of day says how old it is.
    #[must_use]
    pub fn stale_at(&self, now: Moment) -> bool {
        let age = now
            .monotonic_ms
            .checked_sub(self.taken_monotonic_ms)
            .unwrap_or_else(|| now.wall.saturating_sub(self.taken).saturating_mul(1000));
        // Either clock was read a moment after the machine was: allow for the
        // part of a second between them.
        let allowed = self
            .interval_ms
            .max(1)
            .saturating_mul(STALE_INTERVALS)
            .max(1000)
            .saturating_add(999);
        age > allowed
    }
}

/// One moment on both of the clocks a reading is stamped with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moment {
    /// Seconds since the Unix epoch.
    pub wall: u64,
    pub monotonic_ms: u64,
}

impl Moment {
    #[must_use]
    pub fn now() -> Self {
        Self {
            wall: now_seconds(),
            monotonic_ms: monotonic_ms(),
        }
    }
}

fn monotonic_ms() -> u64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let seconds = u64::try_from(now.tv_sec).unwrap_or(0);
    let nanoseconds = u64::try_from(now.tv_nsec).unwrap_or(0);
    seconds
        .saturating_mul(1000)
        .saturating_add(nanoseconds / 1_000_000)
}

/// Session state directory; honors `XDG_STATE_HOME` because only this app reads it, unlike
/// SeedDesk's home-relative warning document.
pub(crate) fn state_directory() -> Option<PathBuf> {
    Home::State.app_directory(DIRECTORY)
}

/// Where what is true only now is kept: the account's runtime directory, which
/// is in memory. It is named by the account and not by `XDG_RUNTIME_DIR`,
/// because SeedDesk gives every launch a runtime directory of its own and the
/// recorder and the windows are different launches. An account without one
/// keeps it with the history.
pub(crate) fn live_directory() -> Option<PathBuf> {
    fs::metadata("/proc/self")
        .ok()
        .and_then(|process| live_directory_of(Path::new("/run/user"), process.uid()))
        .or_else(state_directory)
}

fn live_directory_of(accounts: &Path, uid: u32) -> Option<PathBuf> {
    let directory = accounts.join(uid.to_string());
    let found = fs::symlink_metadata(&directory).ok()?;
    let private = found.is_dir() && found.uid() == uid && found.mode() & 0o077 == 0;
    private.then(|| directory.join(DIRECTORY))
}

/// The two directories the recorder and the windows meet in.
#[derive(Clone, Debug)]
struct Places {
    /// The lock and the newest reading.
    live: PathBuf,
    history: PathBuf,
}

impl Places {
    fn of_session() -> Option<Self> {
        Some(Self {
            live: live_directory()?,
            history: state_directory()?,
        })
    }

    #[cfg(test)]
    fn together(directory: PathBuf) -> Self {
        Self {
            live: directory.clone(),
            history: directory,
        }
    }

    fn create(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.history)?;
        fs::create_dir_all(&self.live)
    }
}

pub struct Record {
    places: Option<Places>,
    /// Executable launched in background mode for the recorder; `None` if this process cannot
    /// resolve its own path.
    program: Option<PathBuf>,
    /// A recorder this window started, held only so that one which failed
    /// immediately is noticed and collected rather than left standing as a
    /// dead entry in the very list this window draws.
    started: Option<Child>,
}

impl Record {
    #[must_use]
    pub fn new() -> Self {
        Self {
            places: Places::of_session(),
            program: std::env::current_exe().ok(),
            started: None,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn at(directory: PathBuf, program: Option<PathBuf>) -> Self {
        Self {
            places: Some(Places::together(directory)),
            program,
            started: None,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn unmeasured() -> Self {
        Self {
            places: None,
            program: None,
            started: None,
        }
    }

    #[must_use]
    pub fn read_current(&self) -> Option<Published> {
        let places = self.places.as_ref()?;
        let document = saved::Document::<Document>::in_directory(&places.live, MEASUREMENT)
            .load()
            .ok()??;
        if document.interval_ms == 0 || !document.machine.plausible() {
            return None;
        }
        let samples = Vec::new();
        Some(Published {
            machine: document.machine,
            taken: document.taken,
            taken_monotonic_ms: document.taken_monotonic_ms,
            interval_ms: document.interval_ms,
            history: samples,
        })
    }

    #[cfg(test)]
    pub fn read(&self) -> Option<Published> {
        let mut published = self.read_current()?;
        published.history = read_history(&self.places.as_ref()?.history.join(HISTORY));
        Some(published)
    }

    pub fn read_appended(&self, cursor: &mut HistoryReader) -> HistoryChange {
        cursor.read(
            self.places
                .as_ref()
                .map(|places| places.history.join(HISTORY))
                .as_deref(),
        )
    }

    fn recorder_holds_the_lock(directory: &Path) -> Option<bool> {
        let lock = open_lock_file(directory).ok()?;
        // Taking it says only that nobody held it; the lock is let go again
        // immediately, because the recorder is what holds it.
        HeldLock::is_held_elsewhere_for(lock, RECORDER_PROBE).ok()
    }

    pub fn ensure_running(&mut self) -> Result<(), String> {
        // Short-circuit while our spawned child is still alive (before it acquires the lock) and
        // reap zombies.
        if let Some(started) = &mut self.started {
            if matches!(started.try_wait(), Ok(None)) {
                return Ok(());
            }
            self.started = None;
        }
        let places = self
            .places
            .as_ref()
            .ok_or("this session has no home directory to keep the measurement in")?;
        places
            .create()
            .map_err(|error| format!("cannot keep the measurement in {DIRECTORY}: {error}"))?;
        match Self::recorder_holds_the_lock(&places.live) {
            Some(true) => return Ok(()),
            Some(false) => {}
            None => return Err("cannot tell whether the measurement is running".to_owned()),
        }
        let program = self
            .program
            .as_ref()
            .ok_or("this window cannot name its own program, so it cannot start the measurement")?;
        // The measurement outlives the window that started it, so it stands in
        // a process group of its own rather than in this window's: closing the
        // window, however it is closed, is nothing at all to the measurement.
        let started = Command::new(program)
            .arg(RECORD_ARGUMENT)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|error| format!("cannot start the measurement: {error}"))?;
        self.started = Some(started);
        Ok(())
    }
}

impl Default for Record {
    fn default() -> Self {
        Self::new()
    }
}

/// Background recorder entry point (1 Hz for the session); exits 0 immediately when another
/// recorder already holds the lock.
pub fn record() -> i32 {
    match measure() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("task-manager: {error}");
            1
        }
    }
}

fn open_lock_file(directory: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(directory.join(LOCK))
}

/// Which file this is, whatever it is called.
fn identity(metadata: &std::io::Result<fs::Metadata>) -> Option<(u64, u64)> {
    metadata
        .as_ref()
        .ok()
        .map(|metadata| (metadata.dev(), metadata.ino()))
}

fn measure() -> Result<(), String> {
    let places = Places::of_session()
        .ok_or("this session has no home directory to keep the measurement in")?;
    places
        .create()
        .map_err(|error| format!("cannot keep the measurement in {DIRECTORY}: {error}"))?;
    // Held for exactly as long as this process measures: it is what makes this
    // recorder the one measurement of this machine.
    let lock = open_lock_file(&places.live)
        .map_err(|error| format!("cannot open the measurement's lock: {error}"))?;
    let taken_in = identity(&lock.metadata())
        .ok_or_else(|| "cannot tell the measurement's lock from another".to_owned())?;
    let _lock = match HeldLock::try_exclusive_for(lock, RECORDING) {
        Ok(Ok(lock)) => lock,
        // One machine has one measurement. A second recorder is not a fault
        // and says nothing: it simply is not needed.
        Ok(Err(_held_elsewhere)) => return Ok(()),
        Err(error) => return Err(format!("cannot lock the measurement: {error}")),
    };

    // A recorder from an earlier app-only preview may still own the previous
    // receiver. Versioned recorder locks and sockets let this process publish
    // the expanded measurement and receive the current frame-stall schema.
    let mut stalls = match crate::stalls::Service::new(places.history.clone()) {
        Ok(service) => Some(service),
        Err(error) => {
            eprintln!("task-manager: {error}");
            None
        }
    };
    let lock_path = places.live.join(LOCK);
    let mut log = Log::of(places);
    let mut machine_monitor =
        MachineMonitor::new(crate::storage::Monitor::new(crate::udisks::collect));
    let mut process_monitor = Monitor::new();
    let mut due = Instant::now();
    loop {
        // The runtime directory goes when the account's last session does. A
        // recorder that outlived it holds a lock nobody can ask, and the next
        // session's recorder writes the same history.
        if identity(&fs::metadata(&lock_path)) != Some(taken_in) {
            return Ok(());
        }
        let machine = machine_monitor.refresh();
        let processes = process_monitor
            .refresh_with_graphics(machine.processors(), machine_monitor.graphics_processes());
        let taken = Moment::now();
        if let Some(stalls) = &mut stalls {
            stalls.poll();
        }
        log.publish(
            machine,
            &processes.rows,
            &processes.recent_network,
            processes.network_recorded,
            taken,
        );
        due += INTERVAL;
        let now = Instant::now();
        // A machine that stopped this process for a while has missed those
        // readings; taking them all at once would draw a burst of samples that
        // no time passed between, so the interval starts again from here.
        if due <= now {
            due = now + INTERVAL;
        }
        // Until the next reading is due, sleep — but wake the moment a
        // component reports or a window asks something, so a stall is on
        // record and a request answered without waiting for the reading.
        loop {
            let remaining = due.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match &mut stalls {
                Some(receiver) => {
                    if receiver.wait(remaining) {
                        receiver.poll();
                    }
                }
                #[allow(clippy::disallowed_methods)]
                // sleep: exempt with no receiver standing, the only thing left
                // to wait for is the next reading, which is due at a set
                // interval of wall time that nothing announces
                None => std::thread::sleep(remaining),
            }
        }
    }
}

pub struct Log {
    live: PathBuf,
    history: HistoryLog,
}

impl Log {
    fn of(places: Places) -> Self {
        Self {
            history: HistoryLog::new(places.history.join(HISTORY)),
            live: places.live,
        }
    }

    #[cfg(test)]
    pub fn new(directory: PathBuf) -> Self {
        Self::of(Places::together(directory))
    }

    pub fn publish(
        &mut self,
        machine: Machine,
        processes: &[ProcessReading],
        recent_network: &[RecentNetworkProcess],
        network_recorded: bool,
        taken: Moment,
    ) {
        self.history.push(sample_of(
            &machine,
            processes,
            recent_network,
            network_recorded,
            taken.wall,
        ));
        let document = Document {
            interval_ms: u64::try_from(INTERVAL.as_millis()).unwrap_or(u64::MAX),
            taken: taken.wall,
            taken_monotonic_ms: taken.monotonic_ms,
            machine,
        };
        let _ = saved::Document::in_directory(&self.live, MEASUREMENT).save(&document);
    }
}

/// The readings the log holds, oldest first, and at most as many as are kept.
#[cfg(test)]
fn read_history(path: &Path) -> Vec<Sample> {
    read_history_with_limit(path, MAX_HISTORY_BYTES)
}

/// One ordered update. Shared samples have one owned process payload even
/// while the reader, a reply and the displayed graph all refer to it.
pub struct HistoryChange {
    pub base: u64,
    pub revision: u64,
    pub reset: bool,
    pub appended: Vec<Arc<Sample>>,
    pub evicted: Vec<Arc<Sample>>,
}

#[derive(Default)]
pub struct HistoryReader {
    source: Option<(u64, u64)>,
    offset: u64,
    modified: Option<SystemTime>,
    anchor: Vec<u8>,
    partial: Vec<u8>,
    skipping: bool,
    pub samples: VecDeque<Arc<Sample>>,
    names: Names,
    revision: u64,
    #[cfg(test)]
    parsed: usize,
}

impl HistoryReader {
    pub fn invalidate(&mut self) {
        self.source = None;
    }

    /// The history as it was read last, with nothing new in it: for a recorder
    /// that has gone quiet.
    pub fn unchanged(&mut self) -> HistoryChange {
        let base = self.revision;
        self.revision = self.revision.wrapping_add(1);
        HistoryChange {
            base,
            revision: self.revision,
            reset: false,
            appended: Vec::new(),
            evicted: Vec::new(),
        }
    }

    pub fn read(&mut self, path: Option<&Path>) -> HistoryChange {
        let mut change = self.unchanged();
        let opened = path
            .and_then(|path| File::open(path).ok())
            .and_then(|file| {
                file.metadata()
                    .ok()
                    .filter(|metadata| metadata.is_file())
                    .map(|metadata| (file, metadata))
            });
        let Some((mut file, metadata)) = opened else {
            self.source = None;
            self.samples.clear();
            self.partial.clear();
            self.skipping = false;
            self.offset = 0;
            change.reset = true;
            return change;
        };
        let source = (metadata.dev(), metadata.ino());
        let modified = metadata.modified().ok();
        let overwritten = self.source == Some(source)
            && metadata.len() >= self.offset
            && !self.anchor.is_empty()
            && {
                let mut previous = vec![0; self.anchor.len()];
                file.seek(SeekFrom::Start(self.offset - self.anchor.len() as u64))
                    .is_err()
                    || file.read_exact(&mut previous).is_err()
                    || previous != self.anchor
            };
        change.reset = overwritten
            || self.source != Some(source)
            || metadata.len() < self.offset
            || (metadata.len() == self.offset && self.modified != modified)
            || metadata.len().saturating_sub(self.offset) > MAX_HISTORY_BYTES;
        if change.reset {
            self.samples.clear();
            self.partial.clear();
            self.anchor.clear();
            self.offset = metadata.len().saturating_sub(MAX_HISTORY_BYTES);
            self.skipping = self.offset > 0;
        }
        self.source = Some(source);
        self.modified = modified;
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            self.invalidate();
            change.reset = true;
            self.samples.clear();
            return change;
        }
        // A fixed-size read buffer and a bounded unfinished line avoid holding
        // a second copy of the whole multi-hour log during reset.
        let mut reader = BufReader::new(file.take(metadata.len().saturating_sub(self.offset)));
        loop {
            let bytes = match reader.fill_buf() {
                Ok(bytes) if !bytes.is_empty() => bytes,
                _ => break,
            };
            let length = bytes.len();
            for byte in bytes {
                if *byte == b'\n' {
                    if !self.skipping {
                        #[cfg(test)]
                        {
                            self.parsed += 1;
                        }
                        if let Some(sample) =
                            parse_sample(&String::from_utf8_lossy(&self.partial), &mut self.names)
                        {
                            let sample = Arc::new(sample);
                            self.samples.push_back(sample.clone());
                            if !change.reset {
                                change.appended.push(sample);
                            }
                            if self.samples.len() > RETAINED_SAMPLES {
                                let old = self.samples.pop_front().unwrap();
                                if !change.reset {
                                    change.evicted.push(old);
                                }
                            }
                        }
                    }
                    self.partial.clear();
                    self.skipping = false;
                } else if !self.skipping {
                    if self.partial.len() >= MAX_SAMPLE_BYTES {
                        self.partial.clear();
                        self.skipping = true;
                    } else {
                        self.partial.push(*byte);
                    }
                }
            }
            if length >= 64 {
                self.anchor = bytes[length - 64..].to_vec();
            } else {
                let excess = (self.anchor.len() + length).saturating_sub(64);
                self.anchor.drain(..excess);
                self.anchor.extend_from_slice(bytes);
            }
            reader.consume(length);
            self.offset += length as u64;
        }
        if change.appended.len() > RETAINED_SAMPLES {
            change.reset = true;
            change.evicted.clear();
        }
        if change.reset {
            change.appended = self.samples.iter().cloned().collect();
        }
        change
    }
}

/// Read history through an explicit byte bound so the oversized-file behavior
/// can be exercised without manufacturing a file as large as the production
/// safety limit.
#[cfg(test)]
fn read_history_with_limit(path: &Path, limit: u64) -> Vec<Sample> {
    let Some(text) = read_tail(path, limit) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&text);
    let mut names = Names::default();
    let mut samples: Vec<Sample> = text
        .lines()
        .filter_map(|line| parse_sample(line, &mut names))
        .collect();
    if samples.len() > RETAINED_SAMPLES {
        samples.drain(..samples.len() - RETAINED_SAMPLES);
    }
    samples
}

/// The last `limit` bytes of a file, starting at a line boundary. A log longer
/// than anything the recorder writes is read from its end rather than refused:
/// the newest readings are the ones a graph is drawn from.
#[cfg(test)]
fn read_tail(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let cut = length > limit;
    if cut {
        file.seek(SeekFrom::Start(length - limit)).ok()?;
    }
    let mut contents = Vec::new();
    file.read_to_end(&mut contents).ok()?;
    if cut {
        let start = contents.iter().position(|byte| *byte == b'\n')?;
        contents.drain(..=start);
    }
    Some(contents)
}

#[cfg(test)]
mod tests {
    #[test]
    fn republishing_a_machine_never_refreshes_the_storage_timestamp_and_v13_is_untouched() {
        let scratch = Directory::new("storage-age-record");
        let old = scratch.join("measurement-v13.json");
        seeddesk_atomic_file::write(&old, b"old-format fixture").unwrap();
        let mut log = Log::new(scratch.path.as_path().to_owned());
        let machine = Machine {
            solid_state_drives: Some(Vec::new()),
            storage_freshness: crate::storage::StorageFreshness {
                stopped_at: None,
                last_success: Some(100),
                failed_since: Some(200),
                state: crate::storage::FreshnessState::CollectionFailed,
            },
            ..Machine::default()
        };
        assert!(machine.plausible());
        log.publish(machine, &[], &[], false, at(900, 1));
        let published = Record::at(scratch.path.as_path().to_owned(), None)
            .read()
            .unwrap();
        assert_eq!(published.taken, 900);
        assert_eq!(published.machine.storage_freshness.last_success, Some(100));
        assert_eq!(published.machine.storage_freshness.failed_since, Some(200));
        assert_eq!(std::fs::read_to_string(old).unwrap(), "old-format fixture");
        assert_eq!(SCHEMA, 15);
        assert_eq!(HISTORY, "history-v15.log");
        assert_eq!(LOCK, "recorder-v15.lock");
    }

    /// An opt-in measurement, not an acceptance budget. Separate processes
    /// make Linux's maximum-resident counter comparable for the two readers.
    #[test]
    #[ignore = "opt-in history memory workload; subprocess entry invoked by its parent measurement"]
    fn history_reader_memory_peak() {
        const MODE: &str = "SEEDDESK_HISTORY_MEMORY_MODE";
        const PATH: &str = "SEEDDESK_HISTORY_MEMORY_FIXTURE";
        if let Ok(mode) = std::env::var(MODE) {
            let path = std::path::PathBuf::from(std::env::var_os(PATH).unwrap());
            let line = write_sample(&Sample {
                memory: 0.5,
                ..Sample::default()
            });
            use std::io::Write;
            if mode == "bulk" {
                let displayed = read_history(&path);
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap()
                    .write_all(line.as_bytes())
                    .unwrap();
                let next = read_history(&path);
                std::hint::black_box((&displayed, &next));
            } else {
                let mut cursor = super::HistoryReader::default();
                let displayed = cursor.read(Some(&path));
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap()
                    .write_all(line.as_bytes())
                    .unwrap();
                let next = cursor.read(Some(&path));
                std::hint::black_box((&displayed, &next, &cursor));
                assert!(next.appended.iter().all(|sample| cursor
                    .samples
                    .iter()
                    .any(|held| std::sync::Arc::ptr_eq(sample, held))));
            }
            let status = std::fs::read_to_string("/proc/self/status").unwrap();
            let peak = status
                .lines()
                .find(|line| line.starts_with("VmHWM:"))
                .unwrap();
            println!("HISTORY_MEMORY {mode} {peak}");
            return;
        }
        let scratch = Directory::new("history-memory");
        let sample = Sample {
            memory: 0.5,
            processes: Some(ProcessHistory {
                total: MAX_RECORDED_PROCESSES as u32,
                processes: (1..=MAX_RECORDED_PROCESSES)
                    .map(|pid| HistoricalProcess {
                        pid: pid as i32,
                        name: "n".repeat(MAX_PROCESS_NAME_BYTES).into(),
                        memory: 1000,
                        ..HistoricalProcess::default()
                    })
                    .collect(),
                ..ProcessHistory::default()
            }),
            ..Sample::default()
        };
        let line = write_sample(&sample);
        for mode in ["bulk", "cursor"] {
            let path = scratch.join(mode);
            seeddesk_atomic_file::write(&path, line.repeat(COMPACT_AT_LINES).as_bytes()).unwrap();
            let outcome = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "record::tests::history_reader_memory_peak",
                    "--ignored",
                    "--nocapture",
                ])
                .env(MODE, mode)
                .env(PATH, &path)
                .output()
                .unwrap();
            assert!(
                outcome.status.success(),
                "{}",
                String::from_utf8_lossy(&outcome.stderr)
            );
            for line in String::from_utf8_lossy(&outcome.stdout)
                .lines()
                .filter(|line| line.starts_with("HISTORY_MEMORY"))
            {
                println!("{line}");
            }
        }
    }

    #[test]
    fn the_history_cursor_parses_only_complete_appends_and_resets_by_file_identity() {
        use std::io::Write;
        let scratch = Directory::new("history-cursor");
        let path = scratch.join(HISTORY);
        let a = write_sample(&Sample {
            taken: 40,
            memory: 0.2,
            ..Sample::default()
        });
        let b = write_sample(&Sample {
            taken: 40,
            memory: 0.7,
            ..Sample::default()
        });
        seeddesk_atomic_file::write(&path, a.as_bytes()).unwrap();
        let mut cursor = super::HistoryReader::default();
        let first = cursor.read(Some(&path));
        assert!(first.reset);
        assert_eq!(cursor.parsed, 1);
        assert_eq!(first.appended[0].memory, 0.2);
        let unchanged = cursor.read(Some(&path));
        assert!(!unchanged.reset);
        assert!(unchanged.appended.is_empty());
        assert_eq!(cursor.parsed, 1);
        let mut writer = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        let split = b.len() / 2;
        writer.write_all(&b.as_bytes()[..split]).unwrap();
        let partial = cursor.read(Some(&path));
        assert!(partial.appended.is_empty());
        writer.write_all(&b.as_bytes()[split..]).unwrap();
        let appended = cursor.read(Some(&path));
        assert!(!appended.reset);
        assert_eq!(
            appended.appended[0].taken, 40,
            "equal clocks do not deduplicate records"
        );
        assert_eq!(appended.appended[0].memory, 0.7);
        assert_eq!(cursor.parsed, 2);
        assert_eq!(cursor.samples.len(), 2);
        assert!(
            std::sync::Arc::ptr_eq(cursor.samples.back().unwrap(), &appended.appended[0]),
            "the reply shares the process payload"
        );
        let replacement = scratch.join("replacement");
        seeddesk_atomic_file::write(&replacement, b.as_bytes()).unwrap();
        std::fs::rename(replacement, &path).unwrap();
        assert!(cursor.read(Some(&path)).reset);
        assert_eq!(cursor.samples.len(), 1);
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt an in-place rewrite fixture that must preserve the file identity
        std::fs::write(&path, a.repeat(3)).unwrap();
        // Simulate a kernel whose timestamp does not distinguish the rewrite
        // from the last reading. The bytes before the cursor still changed.
        cursor.modified = std::fs::metadata(&path).unwrap().modified().ok();
        assert!(
            cursor.read(Some(&path)).reset,
            "an in-place rewrite that grew is not an append"
        );
        assert_eq!(cursor.samples.len(), 3);
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt a truncation fixture that must preserve the file identity
        std::fs::write(&path, "").unwrap();
        assert!(cursor.read(Some(&path)).reset);
        assert!(cursor.samples.is_empty());
        std::fs::remove_file(&path).unwrap();
        assert!(cursor.read(Some(&path)).reset);
        seeddesk_atomic_file::write(&path, a.as_bytes()).unwrap();
        assert!(cursor.read(Some(&path)).reset);
        assert_eq!(cursor.samples.len(), 1);
    }

    #[test]
    fn history_resets_bound_retention_while_parsing_and_discard_oversized_partial_lines() {
        let scratch = Directory::new("history-cursor-bounds");
        let path = scratch.join(HISTORY);
        let line = write_sample(&Sample {
            memory: 0.2,
            ..Sample::default()
        });
        seeddesk_atomic_file::write(&path, line.repeat(COMPACT_AT_LINES).as_bytes()).unwrap();
        let mut cursor = super::HistoryReader::default();
        let reset = cursor.read(Some(&path));
        assert_eq!(cursor.samples.len(), RETAINED_SAMPLES);
        assert_eq!(reset.appended.len(), RETAINED_SAMPLES);
        assert_eq!(cursor.parsed, COMPACT_AT_LINES);
        use std::io::Write;
        let mut writer = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writer.write_all(&vec![b'x'; MAX_SAMPLE_BYTES + 1]).unwrap();
        assert!(cursor.read(Some(&path)).appended.is_empty());
        assert!(cursor.partial.len() <= MAX_SAMPLE_BYTES);
        writer.write_all(format!("\n{line}").as_bytes()).unwrap();
        let delta = cursor.read(Some(&path));
        assert_eq!(delta.appended.len(), 1);
        assert_eq!(delta.evicted.len(), 1);
        assert_eq!(cursor.samples.len(), RETAINED_SAMPLES);
    }

    use super::{
        live_directory_of, process_history, read_history, read_history_with_limit, write_sample,
        Document, HistoricalProcess, Log, Machine, Moment, Places, ProcessHistory, Published,
        Record, Sample, COMPACT_AT_LINES, HISTORY, LOCK, MAX_HISTORY_BYTES, MAX_PROCESS_NAME_BYTES,
        MAX_RECORDED_PROCESSES, MAX_SAMPLE_BYTES, MEASUREMENT, PROCESS_SAMPLE_LIMIT, RECORDING,
        RECORD_ARGUMENT, RETAINED_SAMPLES, SCHEMA,
    };
    use crate::disks::{Disk, DiskSample};
    use crate::storage::{Health, Kind, SolidStateDrive};
    use crate::system::{
        Memory, Process, ProcessDisk, ProcessNetwork, ProcessReading, RecentNetworkProcess,
    };
    use seeddesk_app_storage::lock::HeldLock;
    use seeddesk_app_storage::saved;
    use seeddesk_app_storage::test_support::Directory;
    use seeddesk_wait::Changes;
    use std::fs::{self, File};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    fn parse_sample(line: &str) -> Option<Sample> {
        super::parse_sample(line, &mut super::Names::default())
    }

    fn machine(cpu: Option<f64>, used: u64) -> Machine {
        Machine {
            uptime: 1234,
            load_average: [0.5, 0.4, 0.3],
            busy_ticks: 4200,
            running: 3,
            memory: Memory {
                total: 1000,
                available: 1000 - used,
                ..Memory::default()
            },
            cpu_load: cpu,
            core_load: vec![cpu, None],
            ..Machine::default()
        }
    }

    /// Test stand-in for the background recorder; using `current_exe()` would re-launch the test
    /// suite.
    fn stand_in(scratch: &Directory) -> PathBuf {
        let path = scratch.join("stand-in");
        seeddesk_atomic_file::write(
            &path,
            // Published whole, as `eventually` reads it the moment it exists.
            "#!/bin/sh\nd=$(dirname \"$0\")\nprintf '%s' \"$1\" > \"$d/started.new\" && mv -- \"$d/started.new\" \"$d/started\"\n",
        )
        .expect("a stand-in program");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .expect("a runnable stand-in program");
        path
    }

    fn eventually(path: &Path) -> String {
        let deadline = Instant::now() + Duration::from_secs(30);
        let directory = path.parent().expect("a file in a directory");
        let appeared = Changes::of(directory)
            .and_then(|changes| {
                changes.wait_until(&|| deadline.checked_duration_since(Instant::now()), || {
                    path.exists()
                })
            })
            .expect("the directory watched");
        assert!(appeared, "nothing ever wrote {}", path.display());
        fs::read_to_string(path).expect("what was written")
    }

    #[test]
    fn a_reading_is_written_as_the_one_line_it_is_and_read_back() {
        let sample = Sample {
            taken: 1_755_618_000,
            cpu: Some(0.125),
            memory: 0.5,
            gpu: Some(0.875),
            vram: Some(0.25),
            received: Some(1_048_576),
            sent: Some(2048),
            pressure: Some(0.3347),
            disks: vec![
                DiskSample {
                    name: "nvme0n1".to_owned(),
                    busy: Some(0.9731),
                    read: Some(1_048_576),
                    written: Some(0),
                },
                DiskSample {
                    name: "sda".to_owned(),
                    busy: None,
                    read: None,
                    written: None,
                },
            ],
            processes: None,
        };
        let line = "1755618000 0.1250 0.5000 0.8750 0.2500 1048576 2048 0.3347 \
                    nvme0n1:0.9731:1048576:0 sda:-:-:-";
        assert_eq!(write_sample(&sample), format!("{line}\n"));
        assert_eq!(parse_sample(line), Some(sample));

        let first = Sample {
            taken: 1,
            cpu: None,
            memory: 0.25,
            processes: None,
            ..Sample::default()
        };
        assert_eq!(write_sample(&first), "1 - 0.2500 - - - - -\n");
        assert_eq!(
            parse_sample("1 - 0.2500 - - - - -"),
            Some(first),
            "a first reading has no load to state, a kernel without pressure \
             accounting has no pressure, and a dash is not a zero"
        );
    }

    #[test]
    fn process_attribution_round_trips_with_the_exact_historical_sample() {
        let sample = Sample {
            taken: 1_755_618_000,
            cpu: Some(0.75),
            memory: 0.5,
            processes: Some(ProcessHistory {
                total: 383,
                processes: vec![HistoricalProcess {
                    pid: 4242,
                    name: "finished-render".into(),
                    cpu: Some(0.7),
                    memory: 900 << 20,
                    gpu: Some(0.4),
                    vram: Some(300 << 20),
                    received: Some(4 << 20),
                    sent: Some(1 << 20),
                    disk_read: Some(2 << 20),
                    disk_written: Some(6 << 20),
                    disk_waited: Some(0.5),
                }],
                disk_total: Some(1),
                disk_wait_total: Some(1),
                gpu_total: Some(1),
                vram_total: Some(1),
                network_total: Some(1),
                network_unassigned_received: Some(2 << 20),
                network_unassigned_sent: Some(512 << 10),
            }),
            ..Sample::default()
        };
        let line = write_sample(&sample);
        assert!(line.contains("finished-render"), "{line}");
        assert_eq!(parse_sample(line.trim_end()), Some(sample));

        let without_details = parse_sample("1755618000 0.7500 0.5000 - - - - -\t{broken")
            .expect("the machine total remains a truthful sample");
        assert_eq!(
            without_details.processes, None,
            "damaged optional attribution is never replaced with current processes"
        );
    }

    #[test]
    fn a_published_sparse_cpu_reading_keeps_its_core_identity_and_process_shares() {
        let machine = Machine {
            core_ids: vec![0, 3],
            core_load: vec![Some(1.0), Some(0.0)],
            cpu_load: Some(0.5),
            ..Machine::default()
        };
        let rows = [ProcessReading {
            process: Process {
                pid: 1,
                name: "busybee".into(),
                ..Process::default()
            },
            load: Some(0.5),
            ..ProcessReading::default()
        }];
        let state = Directory::new("sparse-cpu-record");
        let mut log = Log::new(state.path.as_path().to_owned());
        log.publish(machine.clone(), &rows, &[], false, at(1000, 1));
        let published = Record::at(state.path.as_path().to_owned(), None)
            .read()
            .unwrap();
        assert_eq!(published.machine, machine);
        assert_eq!(
            published.history[0].processes.as_ref().unwrap().processes[0].cpu,
            Some(0.5)
        );
    }

    #[test]
    fn a_sample_keeps_the_busiest_disk_users_and_the_longest_waiters() {
        let rows = (1_i32..=20)
            .map(|pid| ProcessReading {
                process: Process {
                    pid,
                    name: format!("worker-{pid}"),
                    ..Process::default()
                },
                disk: Some(if pid % 2 == 0 {
                    ProcessDisk {
                        read_per_second: u64::try_from(pid).unwrap_or(0) << 10,
                        written_per_second: u64::try_from(pid).unwrap_or(0) << 20,
                        waited: Some(f64::from(21 - pid) / 10.0),
                    }
                } else {
                    ProcessDisk {
                        waited: Some(0.0),
                        ..ProcessDisk::default()
                    }
                }),
                ..ProcessReading::default()
            })
            .collect::<Vec<_>>();
        let history = process_history(&rows, &[], false, false, false, None);
        assert_eq!(
            history.disk_total,
            Some(10),
            "only processes that used storage count"
        );
        assert_eq!(history.disk_wait_total, Some(10));
        let busiest = history
            .processes
            .iter()
            .filter(|process| {
                process
                    .disk_written
                    .is_some_and(|written| written >= 12 << 20)
            })
            .count();
        assert_eq!(busiest, 5, "the heaviest writers are among those retained");
        let worker = history
            .processes
            .iter()
            .find(|process| process.pid == 20)
            .expect("the heaviest writer");
        assert_eq!(worker.disk_written, Some(20 << 20));
        assert_eq!(worker.disk_read, Some(20 << 10));
        assert_eq!(worker.disk_waited, Some(0.1));
        let longest = history
            .processes
            .iter()
            .find(|process| process.pid == 2)
            .expect("the longest waiter");
        assert_eq!(longest.disk_waited, Some(1.9));
        assert!(history.plausible());

        // A sample the broker bounded with no counters says so rather than
        // naming nobody.
        let unrecorded = rows
            .iter()
            .cloned()
            .map(|row| ProcessReading { disk: None, ..row })
            .collect::<Vec<_>>();
        let history = process_history(&unrecorded, &[], false, false, false, None);
        assert_eq!((history.disk_total, history.disk_wait_total), (None, None));
        assert!(history
            .processes
            .iter()
            .all(|process| process.disk_read.is_none() && process.disk_waited.is_none()));
        assert!(history.plausible());
    }

    #[test]
    fn only_the_union_of_each_resources_top_ten_is_retained() {
        let rows = (0_i32..30)
            .map(|index| ProcessReading {
                process: Process {
                    pid: index + 1,
                    name: format!("worker-{index}"),
                    memory: u64::try_from(30 - index).unwrap_or(0) << 20,
                    ..Process::default()
                },
                load: Some(f64::from(index) / 100.0),
                gpu: Some(f64::from(29 - index) / 100.0),
                vram: Some(u64::try_from(index + 1).unwrap_or(0) << 20),
                network: (index % 3 == 0).then_some(ProcessNetwork {
                    received_per_second: u64::try_from(index + 1).unwrap_or(0) << 10,
                    sent_per_second: u64::try_from(30 - index).unwrap_or(0) << 10,
                }),
                ..ProcessReading::default()
            })
            .collect::<Vec<_>>();
        let history = process_history(
            &rows,
            &[],
            true,
            true,
            true,
            Some(ProcessNetwork {
                received_per_second: 2 << 20,
                sent_per_second: 2 << 20,
            }),
        );
        assert_eq!(history.total, 30);
        assert_eq!(history.gpu_total, Some(30));
        assert_eq!(history.vram_total, Some(30));
        assert_eq!(history.network_total, Some(10));
        assert_eq!(history.processes.len(), PROCESS_SAMPLE_LIMIT * 2 + 3);
        let pids = history
            .processes
            .iter()
            .map(|process| process.pid)
            .collect::<Vec<_>>();
        assert_eq!(&pids[..10], &(21..=30).rev().collect::<Vec<_>>());
        assert_eq!(&pids[10..20], &(1..=10).collect::<Vec<_>>());
        assert_eq!(&pids[20..], &[13, 16, 19]);
        assert!(history.plausible());
    }

    #[test]
    fn gpu_history_counts_zero_percent_processes_only_when_they_hold_graphics_memory() {
        let rows = [
            ProcessReading {
                process: Process {
                    pid: 10,
                    name: "busy-renderer".to_owned(),
                    ..Process::default()
                },
                gpu: Some(0.25),
                vram: Some(0),
                ..ProcessReading::default()
            },
            ProcessReading {
                process: Process {
                    pid: 20,
                    name: "small-viewport".to_owned(),
                    ..Process::default()
                },
                gpu: Some(0.0),
                vram: Some(64 << 20),
                ..ProcessReading::default()
            },
            ProcessReading {
                process: Process {
                    pid: 30,
                    name: "ordinary-process".to_owned(),
                    ..Process::default()
                },
                gpu: Some(0.0),
                vram: Some(0),
                ..ProcessReading::default()
            },
        ];

        let history = process_history(&rows, &[], true, true, false, None);
        assert_eq!(history.gpu_total, Some(2));
        assert_eq!(history.vram_total, Some(1));
        assert!(history.plausible());
    }

    #[test]
    fn a_just_finished_network_process_remains_in_its_last_sample() {
        let recent = RecentNetworkProcess {
            pid: 42,
            name: "short-service".to_owned(),
            start_ticks: 700,
            network: ProcessNetwork {
                received_per_second: 300,
                sent_per_second: 700,
            },
        };
        let history = process_history(
            &[],
            &[recent],
            false,
            false,
            true,
            Some(ProcessNetwork {
                received_per_second: 500,
                sent_per_second: 1000,
            }),
        );
        assert_eq!(history.total, 1);
        assert_eq!(history.network_total, Some(1));
        assert_eq!(history.network_unassigned_received, Some(200));
        assert_eq!(history.network_unassigned_sent, Some(300));
        assert_eq!(history.processes.len(), 1);
        assert_eq!(history.processes[0].pid, 42);
        assert_eq!(&*history.processes[0].name, "short-service");
        assert_eq!(history.processes[0].received, Some(300));
        assert_eq!(history.processes[0].sent, Some(700));
        assert!(history.plausible());
    }

    #[test]
    fn retained_names_and_history_lines_have_hard_size_bounds() {
        let rows = (0_i32..20)
            .map(|index| ProcessReading {
                process: Process {
                    pid: index + 1,
                    name: format!("{}-{index}", "quoted-\\\"-name".repeat(20)),
                    memory: u64::MAX - u64::try_from(index).unwrap_or(0),
                    ..Process::default()
                },
                load: Some(f64::from(index) / 100.0),
                ..ProcessReading::default()
            })
            .collect::<Vec<_>>();
        let processes = process_history(&rows, &[], false, false, false, None);
        assert!(processes
            .processes
            .iter()
            .all(|process| process.name.len() <= MAX_PROCESS_NAME_BYTES));
        let line = write_sample(&Sample {
            taken: u64::MAX,
            cpu: Some(1.0),
            memory: 1.0,
            processes: Some(processes),
            ..Sample::default()
        });
        assert!(line.len() <= MAX_SAMPLE_BYTES, "{} bytes", line.len());
        assert!(
            u64::try_from(MAX_SAMPLE_BYTES * COMPACT_AT_LINES).unwrap_or(u64::MAX)
                <= MAX_HISTORY_BYTES,
            "the read bound holds a full worst-case uncompacted history"
        );
    }

    #[test]
    fn a_line_that_is_not_a_reading_is_left_out_rather_than_guessed_at() {
        for line in [
            "",
            "1755618000",
            "1755618000 0.5",
            "1755618000 0.5 0.5 0.5",
            "1755618000 0.5 nonsense",
            "1755618000 1.5 0.5",
            "1755618000 -0.5 0.5",
            "1755618000 0.5 inf",
            "-1 0.5 0.5",
            "half-past 0.5 0.5",
            // A line from before disks and pressure were kept.
            "1755618000 0.5 0.5 - - - -",
            "1755618000 0.5 0.5 - - - - 1.5",
            "1755618000 0.5 0.5 - - - - - nvme0n1:1.5:0:0",
            "1755618000 0.5 0.5 - - - - - nvme0n1:0.5:0",
            "1755618000 0.5 0.5 - - - - - nvme0n1:0.5:0:0:0",
            "1755618000 0.5 0.5 - - - - - nvme0n1:0.5:-1:0",
            "1755618000 0.5 0.5 - - - - - /dev/sda:0.5:0:0",
            "1755618000 0.5 0.5 - - - - - sda:0.5:0:0 sda:0.5:0:0",
        ] {
            assert_eq!(parse_sample(line), None, "{line:?} is not a reading");
        }
        let too_many = (0..=crate::disks::MAX_DISKS)
            .map(|index| format!(" sd{index}:0.1:0:0"))
            .collect::<String>();
        assert_eq!(
            parse_sample(&format!("1 0.5 0.5 - - - - -{too_many}")),
            None
        );
    }

    #[test]
    fn a_window_is_shown_what_the_measurement_published() {
        let scratch = Directory::new("published");
        let mut log = Log::new(scratch.path.as_path().to_owned());
        log.publish(machine(None, 400), &[], &[], false, at(1_000, 1));
        let mut expected = machine(Some(0.25), 600);
        expected.io_pressure = Some(0.125);
        expected.disks = vec![
            Disk {
                name: "nvme0n1".to_owned(),
                model: Some("Example NVMe".to_owned()),
                size: 1_000_000_000_000,
                rotational: Some(false),
                busy: Some(0.5),
                read_per_second: Some(4096),
                written_per_second: Some(8192),
            },
            Disk {
                name: "sda".to_owned(),
                model: None,
                size: 4_000_000_000_000,
                rotational: Some(true),
                busy: None,
                read_per_second: None,
                written_per_second: None,
            },
        ];
        expected.storage_freshness = crate::storage::StorageFreshness {
            stopped_at: None,
            last_success: Some(900),
            failed_since: Some(950),
            state: crate::storage::FreshnessState::CollectionFailed,
        };
        expected.solid_state_drives = Some(vec![SolidStateDrive {
            device: Some("nvme0n1".to_owned()),
            model: "Example NVMe".to_owned(),
            size: 1_000_000_000_000,
            kind: Kind::Nvme,
            lifetime_writes: Some(42_000_000_000_000),
            endurance_used_percent: Some(8),
            power_on_seconds: Some(12_000 * 3600),
            available_spare_percent: Some(99),
            media_errors: Some(0),
            temperature_celsius: Some(-3),
            health: Health::NoWarning,
        }]);
        log.publish(expected.clone(), &[], &[], false, at(1_001, 1));

        let published = Record::at(scratch.path.as_path().to_owned(), None)
            .read()
            .expect("the measurement this window is the frontend of");
        assert_eq!(published.taken, 1_001);
        assert_eq!(published.machine, expected);
        assert_eq!(
            published
                .history
                .iter()
                .filter_map(|sample| sample.cpu)
                .collect::<Vec<_>>(),
            vec![0.25],
            "the first reading had no load to state, so the graph has one column"
        );
        assert_eq!(
            published
                .history
                .iter()
                .map(|sample| sample.memory)
                .collect::<Vec<_>>(),
            vec![0.4, 0.6],
            "and both readings had a memory to state"
        );
        let newest = published.history.last().expect("the newest reading");
        assert_eq!(newest.pressure, Some(0.125));
        assert_eq!(
            newest.disks,
            vec![
                DiskSample {
                    name: "nvme0n1".to_owned(),
                    busy: Some(0.5),
                    read: Some(4096),
                    written: Some(8192),
                },
                DiskSample {
                    name: "sda".to_owned(),
                    ..DiskSample::default()
                },
            ],
            "every disk's activity is kept by its kernel name"
        );
        assert!(
            published.history[0].disks.is_empty() && published.history[0].pressure.is_none(),
            "a reading without disks or pressure keeps neither"
        );
        for name in [HISTORY, MEASUREMENT] {
            let mode = fs::metadata(scratch.join(name))
                .expect("the published file")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "{name} contains private process history");
        }
    }

    #[test]
    fn a_measurement_left_behind_by_an_earlier_session_is_not_drawn_as_this_one() {
        let scratch = Directory::new("earlier-session");
        scratch.write(
            HISTORY,
            "1 0.5000 0.5000\n2 0.5000 0.5000\n3 0.5000 0.5000\n",
        );

        let mut log = Log::new(scratch.path.as_path().to_owned());
        log.publish(machine(None, 100), &[], &[], false, at(1_000, 1));

        let samples = read_history(&scratch.join(HISTORY));
        assert_eq!(
            samples.len(),
            1,
            "a history is a run of readings one after another, and whatever the \
             machine did before it was switched off is not part of this one"
        );
        assert_eq!(samples[0].taken, 1_000);
    }

    #[test]
    fn a_history_that_has_grown_to_twice_what_is_kept_is_written_out_again() {
        let scratch = Directory::new("compaction");
        let mut log = Log::new(scratch.path.as_path().to_owned());
        for taken in 0..=u64::try_from(COMPACT_AT_LINES).expect("a count fits in a u64") {
            log.publish(machine(Some(0.5), 500), &[], &[], false, at(taken, 1));
        }
        let samples = read_history(&scratch.join(HISTORY));
        assert_eq!(
            samples.len(),
            RETAINED_SAMPLES,
            "the log is written out again from what the recorder holds"
        );
        assert_eq!(
            samples.last().expect("the newest reading").taken,
            u64::try_from(COMPACT_AT_LINES).expect("a count fits in a u64"),
            "and the newest reading is the one that has just been taken"
        );
        let length = fs::metadata(scratch.join(HISTORY)).expect("the log").len();
        assert!(
            length < MAX_HISTORY_BYTES,
            "so it cannot grow without bound: {length} bytes"
        );
    }

    #[test]
    fn a_log_over_the_read_limit_is_read_from_its_newest_end() {
        let scratch = Directory::new("overlong-log");
        const TEST_READ_LIMIT: u64 = 4 * 1024;
        let mut text = String::new();
        let mut taken = 0_u64;
        while u64::try_from(text.len()).expect("a length fits in a u64") <= TEST_READ_LIMIT {
            text.push_str(&write_sample(&Sample {
                taken,
                cpu: Some(0.5),
                memory: 0.5,
                processes: None,
                ..Sample::default()
            }));
            taken += 1;
        }
        scratch.write(HISTORY, &text);

        let samples = read_history_with_limit(&scratch.join(HISTORY), TEST_READ_LIMIT);
        assert!(
            samples.len() < usize::try_from(taken).expect("the test count fits"),
            "the readings before the bounded tail are left out"
        );
        assert_eq!(
            samples.last().expect("the newest reading").taken,
            taken - 1,
            "the newest readings are the ones a graph is drawn from"
        );
    }

    #[test]
    fn a_document_that_is_not_this_one_is_refused_whole() {
        let scratch = Directory::new("refused-document");
        let record = Record::at(scratch.path.as_path().to_owned(), None);
        let good = Document {
            interval_ms: 1_000,
            taken: 1_000,
            taken_monotonic_ms: 1_000,
            machine: machine(Some(0.5), 500),
        };
        let write = |document: &str| scratch.write(MEASUREMENT, document);
        let encoded = |document: &Document| {
            String::from_utf8(saved::to_bytes(document).expect("a document")).expect("text")
        };

        write(&encoded(&good));
        assert!(record.read().is_some(), "this is the document it reads");

        write(&encoded(&good).replace(
            &format!("\"schema\":{SCHEMA}"),
            &format!("\"schema\":{}", SCHEMA + 1),
        ));
        assert!(
            record.read().is_none(),
            "another schema is another document"
        );

        write(&encoded(&Document {
            interval_ms: 0,
            ..good.clone()
        }));
        assert!(
            record.read().is_none(),
            "and readings no time apart are not readings"
        );

        write(&encoded(&Document {
            machine: Machine {
                cpu_load: Some(7.0),
                ..good.machine.clone()
            },
            ..good.clone()
        }));
        assert!(
            record.read().is_none(),
            "and no machine is seven times fully busy"
        );

        write(&encoded(&good).replace("\"taken\":", "\"extra\":true,\"taken\":"));
        assert!(
            record.read().is_none(),
            "a field this version does not know"
        );

        write(r#"{"schema":1,"interval_ms":1000,"taken":1,"machine":{},"extra":true}"#);
        assert!(record.read().is_none(), "an earlier version's document");

        write("{ this is not a document");
        assert!(record.read().is_none());
    }

    fn hold(path: &Path) -> HeldLock {
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt a lock file whose content nobody reads
        let file = File::create(path).expect("the lock file");
        HeldLock::exclusive_for(file, RECORDING).expect("the lock")
    }

    #[test]
    fn one_machine_has_one_measurement() {
        let scratch = Directory::new("one-measurement");
        assert_eq!(
            Record::recorder_holds_the_lock(scratch.path.as_path()),
            Some(false),
            "nothing is measuring yet"
        );
        let held = hold(&scratch.join(LOCK));
        assert_eq!(
            Record::recorder_holds_the_lock(scratch.path.as_path()),
            Some(true),
            "the kernel's own lock is what says a recorder is there"
        );
        assert_eq!(
            seeddesk_app_storage::lock::Acquisition::published(&scratch.join(LOCK))
                .map(|record| record.purpose),
            Some(RECORDING.as_str().to_owned()),
            "probing keeps the recorder's published lock record intact"
        );
        drop(held);
        assert_eq!(
            Record::recorder_holds_the_lock(scratch.path.as_path()),
            Some(false),
            "and a recorder that ended leaves the next one free to start"
        );
        assert_eq!(
            seeddesk_app_storage::lock::Acquisition::published(&scratch.join(LOCK))
                .map(|record| record.purpose),
            Some(RECORDING.as_str().to_owned()),
            "probing a free lock does not overwrite the prior recorder's record"
        );
    }

    /// Guards the SeedDesk desktop contract (`background = true`): changing `RECORD_ARGUMENT` here
    /// alone silently prevents the background recorder from starting.
    #[test]
    fn the_background_half_answers_the_argument_seeddesk_states() {
        assert_eq!(RECORD_ARGUMENT, "--seeddesk-background");
    }

    #[test]
    fn a_window_that_finds_no_measurement_starts_one() {
        let scratch = Directory::new("starts-one");
        let mut record = Record::at(scratch.path.as_path().to_owned(), Some(stand_in(&scratch)));
        record.ensure_running().expect("the measurement starts");
        assert!(record.started.is_some());
        assert_eq!(
            eventually(&scratch.join("started")),
            RECORD_ARGUMENT,
            "started in the one mode that is not a window"
        );
    }

    #[test]
    fn the_previous_background_recorder_does_not_block_the_longer_history() {
        let scratch = Directory::new("old-recorder");
        let old = hold(&scratch.join("recorder-v8.lock"));

        let mut record = Record::at(scratch.path.as_path().to_owned(), Some(stand_in(&scratch)));
        record
            .ensure_running()
            .expect("the versioned recorder starts beside the old one");
        assert_eq!(eventually(&scratch.join("started")), RECORD_ARGUMENT);
        drop(old);
    }

    #[test]
    fn a_window_that_finds_a_measurement_running_starts_nothing() {
        let scratch = Directory::new("starts-nothing");
        let _held = hold(&scratch.join(LOCK));

        let mut record = Record::at(scratch.path.as_path().to_owned(), Some(stand_in(&scratch)));
        record
            .ensure_running()
            .expect("a measurement that is already running is not a fault");
        assert!(
            record.started.is_none(),
            "one machine has one measurement, and this window is not it"
        );
        assert!(!scratch.join("started").exists());
    }

    #[test]
    fn a_window_that_cannot_name_its_own_program_says_so_rather_than_measuring() {
        let scratch = Directory::new("no-program");
        let mut record = Record::at(scratch.path.as_path().to_owned(), None);
        let fault = record
            .ensure_running()
            .expect_err("there is nothing to start it with");
        assert!(fault.contains("cannot name its own program"), "{fault}");
    }

    fn published(taken: u64, taken_monotonic_ms: u64) -> Published {
        Published {
            machine: machine(Some(0.5), 500),
            taken,
            taken_monotonic_ms,
            interval_ms: 1_000,
            history: Vec::new(),
        }
    }

    fn at(wall: u64, monotonic_ms: u64) -> Moment {
        Moment { wall, monotonic_ms }
    }

    #[test]
    fn a_reading_that_stopped_coming_is_not_the_present() {
        let reading = published(1_000, 70_000);
        assert!(!reading.stale_at(at(1_000, 70_000)));
        assert!(
            !reading.stale_at(at(1_005, 75_000)),
            "a loaded machine may miss a reading without having stopped"
        );
        assert!(
            reading.stale_at(at(1_006, 76_000)),
            "one that missed five has stopped"
        );
    }

    #[test]
    fn setting_the_clock_neither_ends_a_reading_nor_keeps_one_alive() {
        let reading = published(1_000_000, 70_000);
        for wall in [0, 990_000, 1_000_001, 2_000_000] {
            assert!(!reading.stale_at(at(wall, 71_000)), "{wall}");
            assert!(reading.stale_at(at(wall, 90_000)), "{wall}");
        }
        // One from before the machine started again says nothing on a clock
        // that started again as well.
        assert!(!reading.stale_at(at(1_000_003, 5_000)));
        assert!(reading.stale_at(at(1_000_060, 5_000)));
    }

    #[test]
    fn a_published_reading_is_stamped_on_the_clock_it_is_aged_by() {
        let scratch = Directory::new("monotonic-stamp");
        let mut log = Log::new(scratch.path.as_path().to_owned());
        log.publish(machine(Some(0.5), 500), &[], &[], false, at(12, 34_000));
        let reading = Record::at(scratch.path.as_path().to_owned(), None)
            .read_current()
            .expect("the reading");
        assert_eq!((reading.taken, reading.taken_monotonic_ms), (12, 34_000));
        let (earlier, later) = (Moment::now(), Moment::now());
        assert!(earlier.monotonic_ms > 0 && earlier.monotonic_ms <= later.monotonic_ms);
    }

    #[test]
    fn what_is_true_now_is_kept_in_memory_and_the_past_on_the_disk() {
        let scratch = Directory::new("two-places");
        let places = Places {
            live: scratch.join("runtime/seeddesk-task-manager"),
            history: scratch.join("state/seeddesk-task-manager"),
        };
        places.create().expect("both directories");
        Log::of(places.clone()).publish(machine(Some(0.5), 500), &[], &[], false, at(12, 1));
        let held = hold(&places.live.join(LOCK));
        let listed = |directory: &Path| {
            let mut names = fs::read_dir(directory)
                .expect("the directory")
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| !name.ends_with(".write-lock"))
                .collect::<Vec<_>>();
            names.sort();
            names
        };
        assert_eq!(listed(&places.live), [MEASUREMENT, LOCK]);
        assert_eq!(listed(&places.history), [HISTORY]);

        let mut record = Record {
            places: Some(places),
            program: None,
            started: None,
        };
        assert_eq!(record.read().expect("the reading").history.len(), 1);
        record.ensure_running().expect("it is running already");
        drop(held);
    }

    #[test]
    fn only_the_accounts_own_private_runtime_directory_is_used() {
        let scratch = Directory::new("runtime-directory");
        let uid = fs::metadata("/proc/self").unwrap().uid();
        let accounts = scratch.path.as_path();
        assert_eq!(live_directory_of(accounts, uid), None, "there is none");
        let directory = scratch.join(uid.to_string());
        fs::create_dir(&directory).unwrap();
        let allow = |mode| {
            fs::set_permissions(&directory, fs::Permissions::from_mode(mode)).unwrap();
        };
        allow(0o755);
        assert_eq!(live_directory_of(accounts, uid), None, "others can read it");
        allow(0o700);
        assert_eq!(
            live_directory_of(accounts, uid),
            Some(directory.join("seeddesk-task-manager"))
        );
        assert_eq!(live_directory_of(accounts, uid + 1), None);
    }

    #[test]
    fn a_lock_that_is_no_longer_where_a_window_asks_is_another_lock() {
        let scratch = Directory::new("lost-lock");
        let path = scratch.join(LOCK);
        let lock = super::open_lock_file(scratch.path.as_path()).unwrap();
        let taken_in = super::identity(&lock.metadata());
        assert!(taken_in.is_some());
        assert_eq!(super::identity(&fs::metadata(&path)), taken_in);
        fs::remove_file(&path).unwrap();
        assert_ne!(super::identity(&fs::metadata(&path)), taken_in);
        let _next = super::open_lock_file(scratch.path.as_path()).unwrap();
        assert_ne!(super::identity(&fs::metadata(&path)), taken_in);
    }

    #[test]
    fn a_history_read_back_shares_each_name_among_its_samples() {
        let scratch = Directory::new("shared-history-names");
        let mut log = Log::new(scratch.path.as_path().to_owned());
        let rows = [ProcessReading {
            process: Process {
                pid: 7,
                name: "browser".into(),
                ..Process::default()
            },
            load: Some(0.5),
            ..ProcessReading::default()
        }];
        for taken in 1..=3 {
            log.publish(machine(Some(0.5), 500), &rows, &[], false, at(taken, 1));
        }
        let mut cursor = super::HistoryReader::default();
        Record::at(scratch.path.as_path().to_owned(), None).read_appended(&mut cursor);
        let names = cursor
            .samples
            .iter()
            .map(|sample| &sample.processes.as_ref().unwrap().processes[0].name)
            .collect::<Vec<_>>();
        assert_eq!(names.len(), 3);
        assert!(names
            .iter()
            .all(|name| std::sync::Arc::ptr_eq(name, names[0])));
    }
}
