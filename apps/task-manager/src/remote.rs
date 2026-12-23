//! Watching another machine over SSH, with nothing installed on it.
//!
//! A machine is named by the SSH alias the person added under **Add
//! machine...**, and reached with their own `ssh`, their own configuration and
//! their own keys, in batch mode so that it never asks for anything. While a
//! window shows that machine, one connection stays open to it and the shell
//! there runs [`SCRIPT`]: once a second it prints the kernel files this app
//! measures from, each line prefixed with the file it came from by `grep -H`.
//! Nothing is copied to the machine and nothing is left running on it once the
//! connection closes.
//!
//! This machine does the measuring. [`Parser`] turns the lines back into one
//! [`Copy`] of the files per moment, and the same [`MachineMonitor`] and
//! process [`Monitor`] that read this machine's `/proc` read that copy (see
//! [`crate::files`]). A remote processor load is therefore worked out exactly
//! as this machine's is, between two readings, on the remote machine's own
//! clock: each moment's `/proc/uptime` says how far apart two readings were,
//! however long the network took to deliver them.
//!
//! What the copy cannot hold is left out rather than guessed: graphics
//! adapters, drive lifetime, and the per-process network and disk figures
//! SeedDesk measures for this machine's own applications.
//!
//! The protocol is a line protocol on purpose. Every line of file text begins
//! with the path of the file it came from, because `grep -H` prefixes every
//! line it prints, including the second half of a command line holding a
//! newline. A line that does not begin with `/` is the script's own, so no
//! process on the remote machine can make its command line look like the end
//! of a moment or another file.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::files::{Copy, Files};
use crate::history::{self as record, Sample};
use crate::system::{Machine, MachineMonitor, Monitor, ProcessTable};

/// Remote probe run via `sh -s` on stdin so any login shell works using only POSIX commands;
/// `LC_ALL=C` keeps `grep` from decoding raw bytes as locale characters. Asking the disk service
/// can take seconds, so the first moment goes out before it.
pub const SCRIPT: &str = r#"export LC_ALL=C
service() {
  echo "V $(readlink "$HOME/.local/share/seeddesk-task-manager/task-manager-recorder" 2>/dev/null)"
  echo "A $(systemctl --user is-active seeddesk-task-manager-recorder.service 2>/dev/null)"
}
drives() {
  m=$(busctl --system --json=short call org.freedesktop.UDisks2 /org/freedesktop/UDisks2 \
    org.freedesktop.DBus.ObjectManager GetManagedObjects 2>/dev/null) || return 0
  echo "U $m"
  for d in $(printf '%s\n' "$m" | grep -o '"/org/freedesktop/UDisks2/drives/[A-Za-z0-9_]*"' | tr -d '"' | sort -u); do
    a=$(busctl --system --json=short call org.freedesktop.UDisks2 "$d" \
      org.freedesktop.UDisks2.Drive.Ata SmartGetAttributes 'a{sv}' 1 nowakeup b true 2>/dev/null) &&
      echo "W $d org.freedesktop.UDisks2.Drive.Ata $a"
    a=$(busctl --system --json=short call org.freedesktop.UDisks2 "$d" \
      org.freedesktop.UDisks2.NVMe.Controller SmartGetAttributes 'a{sv}' 0 2>/dev/null) &&
      echo "W $d org.freedesktop.UDisks2.NVMe.Controller $a"
  done
  echo Z
}
grep -a -H '' /etc/passwd 2>/dev/null | head -c 1048576
echo "P $(getconf PAGESIZE 2>/dev/null)"
h="${XDG_STATE_HOME:-$HOME/.local/state}/seeddesk-task-manager-recorder/history-v13.log"
if [ -r "$h" ]; then tail -n 10240 "$h" | sed 's/^/H /'; fi
service
echo I
n=0
while :; do
  echo T
  for p in /sys/block/*/device /sys/class/net/*/device; do
    [ -e "$p" ] && echo "D $p"
  done
  grep -a -H '' /proc/stat /proc/meminfo /proc/uptime /proc/loadavg /proc/net/dev \
    /proc/diskstats /proc/pressure/io /sys/block/*/size /sys/block/*/hidden \
    /sys/block/*/queue/rotational /sys/block/*/device/model /sys/block/*/device/name \
    /proc/[0-9]*/stat /proc/[0-9]*/cmdline 2>/dev/null
  grep -a -H '^Uid:' /proc/[0-9]*/status 2>/dev/null
  echo E
  if [ $((n % 300)) -eq 0 ]; then drives; n=0; fi
  n=$((n + 1))
  if [ $((n % 30)) -eq 0 ]; then service; fi
  sleep 1 # sleep: exempt one reading a second is the measurement's own interval
done
"#;

/// The longest line kept whole. A command line can be far longer than any
/// table shows; the rest of such a line is discarded rather than held.
const MAX_LINE_BYTES: usize = 1024 * 1024;

/// Per-moment text limit (real moments are a few hundred KB); oversized moments are dropped and
/// parsing resumes on the next moment.
const MAX_MOMENT_BYTES: usize = 32 * 1024 * 1024;

/// The most of what `ssh` says on its error stream that is kept, to tell a
/// refused key from a host that cannot be found.
const MAX_COMPLAINT_BYTES: usize = 8 * 1024;

/// What Tailscale SSH prints while it holds a session until someone logs in
/// through a browser; it answers keepalives, so the session never ends alone.
const LOGIN_CHECK_TEXT: &str = "Tailscale SSH requires an additional check";

/// How long the remote script, which sends a reading every second, may stay
/// silent before the connection counts as stopped and is ended.
const QUIET_LIMIT: Duration = Duration::from_secs(60);

/// How many measured moments may wait for the window's reader, which takes
/// them once a second.
const WAITING_UPDATES: usize = 16;

/// The most history lines one connection takes from the history service:
/// what a window keeps, with room for a log about to be compacted.
const MAX_PAST_SAMPLES: usize = crate::history::RETAINED_SAMPLES * 2;

/// The headless recorder this window installs as another machine's history
/// service, built from this app's own measuring modules by `build.rs`.
pub const RECORDER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/task-manager-recorder"));
/// Its version, which changes whenever its bytes do.
pub const RECORDER_VERSION: &str = env!("TASK_MANAGER_RECORDER_VERSION");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    pub installed: Option<String>,
    /// Whether systemd runs it, or nothing when its user manager could not
    /// be asked.
    pub running: Option<bool>,
}

impl Service {
    #[must_use]
    pub fn current(&self) -> bool {
        self.installed.as_deref() == Some(RECORDER_VERSION) && self.running != Some(false)
    }
}

const MAX_ALIAS_BYTES: usize = 255;

/// Whether `alias` can name an SSH destination: one word, which `ssh` cannot
/// mistake for one of its options.
#[must_use]
pub fn valid_alias(alias: &str) -> bool {
    !alias.is_empty()
        && alias.len() <= MAX_ALIAS_BYTES
        && !alias.starts_with('-')
        && !alias
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
}

#[derive(Debug)]
pub enum Event {
    /// What the machine says about itself once: its page size, its accounts,
    /// and the history its history service kept, oldest first.
    Identity {
        page_size: Option<u64>,
        passwd: Option<String>,
        past: Vec<Sample>,
    },
    /// Whether the history service is there, and running: said as the
    /// connection starts and every half minute after.
    Service(Service),
    /// What the machine's disk service says about its built-in solid-state
    /// drives: said after the first moment and every five minutes after that,
    /// where the machine has UDisks.
    Drives(Vec<crate::storage::SolidStateDrive>),
    Moment(Copy),
}

#[derive(Default)]
pub struct Parser {
    /// Whether the once-only part has ended.
    described: bool,
    page_size: Option<u64>,
    files: HashMap<PathBuf, Vec<u8>>,
    present: Vec<PathBuf>,
    bytes: usize,
    collecting: bool,
    overflowed: bool,
    past: Vec<Sample>,
    names: crate::history::Names,
    /// The recorder the service runs, until its state follows.
    installed: Option<Option<String>>,
    /// The disk service's object inventory and attribute answers, until
    /// the end of them.
    drives: Option<(seeddesk_app_services::dbus::Value, crate::udisks::Answered)>,
}

impl Parser {
    /// Take one complete line, without its newline.
    pub fn line(&mut self, line: &[u8]) -> Option<Event> {
        if line.first() == Some(&b'/') {
            self.content(line);
            return None;
        }
        match line {
            b"I" if !self.described => {
                self.described = true;
                let passwd = self
                    .files
                    .remove(&PathBuf::from("/etc/passwd"))
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
                self.clear();
                Some(Event::Identity {
                    page_size: self.page_size,
                    passwd,
                    past: std::mem::take(&mut self.past),
                })
            }
            b"T" => {
                self.clear();
                self.collecting = true;
                None
            }
            b"E" if self.collecting => {
                self.collecting = false;
                let overflowed = std::mem::take(&mut self.overflowed);
                let mut copy = Copy::default();
                for (path, content) in self.files.drain() {
                    copy.insert(path, content);
                }
                for path in self.present.drain(..) {
                    copy.mark_present(path);
                }
                self.bytes = 0;
                (!overflowed).then_some(Event::Moment(copy))
            }
            _ => {
                if let Some(text) = line.strip_prefix(b"H ") {
                    if !self.described && self.past.len() < MAX_PAST_SAMPLES {
                        self.past.extend(
                            std::str::from_utf8(text).ok().and_then(|line| {
                                crate::history::parse_sample(line, &mut self.names)
                            }),
                        );
                    }
                    return None;
                }
                if let Some(link) = line.strip_prefix(b"V ") {
                    self.installed = Some(
                        std::str::from_utf8(link)
                            .ok()
                            .and_then(|link| link.trim().strip_prefix("task-manager-recorder-"))
                            .filter(|version| !version.is_empty())
                            .map(str::to_owned),
                    );
                    return None;
                }
                if let Some(json) = line.strip_prefix(b"U ") {
                    self.drives = std::str::from_utf8(json)
                        .ok()
                        .and_then(crate::busctl::answer)
                        .and_then(|values| values.into_iter().next())
                        .map(|managed| (managed, crate::udisks::Answered(HashMap::new())));
                    return None;
                }
                if let Some(answer) = line.strip_prefix(b"W ") {
                    let mut parts = std::str::from_utf8(answer).ok()?.splitn(3, ' ');
                    let (Some(path), Some(interface), Some(json)) =
                        (parts.next(), parts.next(), parts.next())
                    else {
                        return None;
                    };
                    let known = crate::udisks::ATTRIBUTE_INTERFACES.contains(&interface);
                    if let (true, Some((_, answered)), Some(value)) = (
                        known,
                        &mut self.drives,
                        crate::busctl::answer(json).and_then(|values| values.into_iter().next()),
                    ) {
                        answered
                            .0
                            .insert((path.to_owned(), interface.to_owned()), value);
                    }
                    return None;
                }
                if line == b"Z" {
                    let (managed, mut answered) = self.drives.take()?;
                    return Some(Event::Drives(crate::udisks::drives(
                        &managed,
                        &mut answered,
                    )));
                }
                if let Some(state) = line.strip_prefix(b"A ") {
                    let installed = self.installed.take()?;
                    let running = match std::str::from_utf8(state).map(str::trim) {
                        Ok("active" | "activating" | "reloading") => Some(true),
                        Ok("") | Err(_) => None,
                        Ok(_) => Some(false),
                    };
                    return Some(Event::Service(Service { installed, running }));
                }
                if let Some(size) = line.strip_prefix(b"P ") {
                    self.page_size = std::str::from_utf8(size)
                        .ok()
                        .and_then(|size| size.trim().parse().ok());
                } else if let Some(path) = line.strip_prefix(b"D ") {
                    if let Ok(path) = std::str::from_utf8(path) {
                        if path.starts_with('/') {
                            self.present.push(PathBuf::from(path));
                        }
                    }
                }
                None
            }
        }
    }

    fn content(&mut self, line: &[u8]) {
        // File text belongs to the once-only part or to a moment; anything
        // between them is not part of either.
        let accepting = self.collecting || !self.described;
        if self.overflowed || !accepting {
            return;
        }
        let Some(colon) = line.iter().position(|byte| *byte == b':') else {
            return;
        };
        let Ok(path) = std::str::from_utf8(&line[..colon]) else {
            return;
        };
        let text = &line[colon + 1..];
        self.bytes = self.bytes.saturating_add(line.len() + 1);
        if self.bytes > MAX_MOMENT_BYTES {
            self.overflowed = true;
            self.files.clear();
            return;
        }
        // `grep` printed each line of the file on its own, so a file of
        // several lines arrives as several, joined again here.
        match self.files.get_mut(std::path::Path::new(path)) {
            Some(content) => {
                content.push(b'\n');
                content.extend_from_slice(text);
            }
            None => {
                self.files.insert(PathBuf::from(path), text.to_vec());
            }
        }
    }

    fn clear(&mut self) {
        self.files.clear();
        self.present.clear();
        self.bytes = 0;
        self.overflowed = false;
    }
}

/// Splits a byte stream into lines, holding at most [`MAX_LINE_BYTES`] of
/// one. A longer line keeps its beginning, which is all any reader of it uses.
#[derive(Default)]
pub struct Lines {
    partial: Vec<u8>,
}

impl Lines {
    pub fn feed(&mut self, bytes: &[u8], mut line: impl FnMut(&[u8])) {
        for piece in bytes.split_inclusive(|byte| *byte == b'\n') {
            let (text, complete) = match piece.strip_suffix(b"\n") {
                Some(text) => (text, true),
                None => (piece, false),
            };
            let room = MAX_LINE_BYTES.saturating_sub(self.partial.len());
            self.partial
                .extend_from_slice(&text[..text.len().min(room)]);
            if complete {
                line(&self.partial);
                self.partial.clear();
            }
        }
    }
}

pub struct Update {
    pub machine: Machine,
    pub table: ProcessTable,
    pub sample: Arc<Sample>,
    /// When it arrived, in seconds since the Unix epoch on this machine.
    pub taken: u64,
}

#[cfg(test)]
pub struct Sending {
    sender: SyncSender<Arrival>,
    status: Arc<Mutex<Status>>,
}

#[cfg(test)]
impl Sending {
    pub fn send(&self, text: &[u8]) {
        read_moments(
            io::Cursor::new(text.to_vec()),
            &self.sender,
            &self.status,
            &mpsc::sync_channel(1).0,
        );
    }
}

pub enum Arrival {
    /// The history its history service kept, oldest first, sent once as the
    /// connection starts.
    Past(Vec<Arc<Sample>>),
    Service(Service),
    Moment(Box<Update>),
}

impl Arrival {
    #[cfg(test)]
    pub fn moment(self) -> Option<Update> {
        match self {
            Self::Moment(update) => Some(*update),
            _ => None,
        }
    }
}

pub struct Measurer {
    machine: MachineMonitor,
    processes: Monitor,
    /// What the machine said about itself, kept for a monitor started again.
    page_size: Option<u64>,
    passwd: Option<String>,
    drives: Option<(Vec<crate::storage::SolidStateDrive>, u64)>,
    /// This machine's instant matching the remote machine's first uptime, so
    /// each later moment stands as far after it as the remote clock says.
    origin: Option<(Instant, f64)>,
    names: crate::history::Names,
}

impl Default for Measurer {
    fn default() -> Self {
        Self {
            machine: MachineMonitor::remote(),
            processes: Monitor::remote(),
            page_size: None,
            passwd: None,
            drives: None,
            origin: None,
            names: crate::history::Names::default(),
        }
    }
}

impl Measurer {
    pub fn take(&mut self, event: Event, arrived: Instant, taken: u64) -> Option<Arrival> {
        match event {
            Event::Identity {
                page_size,
                passwd,
                past,
            } => {
                self.processes.describe_remote(page_size, passwd.as_deref());
                self.page_size = page_size;
                self.passwd = passwd;
                (!past.is_empty()).then(|| Arrival::Past(past.into_iter().map(Arc::new).collect()))
            }
            Event::Service(service) => Some(Arrival::Service(service)),
            Event::Drives(drives) => {
                self.machine.set_remote_drives(drives.clone(), taken);
                self.drives = Some((drives, taken));
                None
            }
            Event::Moment(copy) => {
                let files = Files::Copy(Arc::new(copy));
                let uptime = files
                    .read_to_string(std::path::Path::new("/proc/uptime"))
                    .and_then(|text| text.split_whitespace().next()?.parse::<f64>().ok())
                    .filter(|uptime| uptime.is_finite() && *uptime >= 0.0)?;
                let now = match self.origin {
                    // A machine that started again counts from nothing: its
                    // counters did too, and nothing before is a change to it.
                    Some((_, first)) if uptime < first => {
                        self.machine = MachineMonitor::remote();
                        if let Some((drives, taken)) = &self.drives {
                            self.machine.set_remote_drives(drives.clone(), *taken);
                        }
                        self.processes = Monitor::remote();
                        self.processes
                            .describe_remote(self.page_size, self.passwd.as_deref());
                        self.origin = Some((arrived, uptime));
                        arrived
                    }
                    Some((instant, first)) => instant + Duration::from_secs_f64(uptime - first),
                    None => {
                        self.origin = Some((arrived, uptime));
                        arrived
                    }
                };
                let machine = self.machine.refresh_copy(files.clone(), now);
                let table = self
                    .processes
                    .refresh_copy(files, now, machine.processors());
                let mut sample = record::sample_of(
                    &machine,
                    &table.rows,
                    &table.recent_network,
                    table.network_recorded,
                    taken,
                );
                self.names.share(&mut sample);
                let sample = Arc::new(sample);
                Some(Arrival::Moment(Box::new(Update {
                    machine,
                    table,
                    sample,
                    taken,
                })))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Connecting,
    Live,
    Ended(Failure),
}

/// Why a connection ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    /// The catalog message saying why, in the person's words.
    reason: &'static str,
    /// Whether the same attempt fails again until the person changes
    /// something. Trying again by itself would only repeat refused logins,
    /// which some machines answer by blocking this computer.
    pub permanent: bool,
}

impl Failure {
    pub const fn permanent(reason: &'static str) -> Self {
        Self {
            reason,
            permanent: true,
        }
    }

    pub const fn transient(reason: &'static str) -> Self {
        Self {
            reason,
            permanent: false,
        }
    }

    pub fn words(&self) -> &'static str {
        crate::locale::text(self.reason)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// The open connection to one remote machine, while a window shows it.
///
/// Dropping it ends the connection: `ssh` is stopped, and with it the script
/// on the remote machine.
pub struct Feed {
    alias: String,
    child: Arc<Mutex<Option<Child>>>,
    updates: Receiver<Arrival>,
    status: Arc<Mutex<Status>>,
}

impl Feed {
    pub fn connect(alias: &str) -> Self {
        Self::start(alias, ssh_command(alias))
    }

    fn start(alias: &str, mut command: Command) -> Self {
        let status = Arc::new(Mutex::new(Status::Connecting));
        let (sender, updates) = mpsc::sync_channel(WAITING_UPDATES);
        let child = Arc::new(Mutex::new(None));
        let feed = Self {
            alias: alias.to_owned(),
            child: child.clone(),
            updates,
            status: status.clone(),
        };
        let spawned = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut started = match spawned {
            Ok(started) => started,
            Err(error) => {
                *lock(&status) = Status::Ended(cannot_start(&error));
                return feed;
            }
        };
        let (Some(mut stdin), Some(stdout), Some(stderr)) = (
            started.stdin.take(),
            started.stdout.take(),
            started.stderr.take(),
        ) else {
            let _ = started.kill();
            let _ = started.wait();
            *lock(&status) =
                Status::Ended(Failure::transient("Task Manager could not talk to ssh."));
            return feed;
        };
        *lock(&child) = Some(started);
        // `sh -s` has read the whole loop before it runs it, so the script's
        // input can close at once.
        let _ = stdin.write_all(SCRIPT.as_bytes());
        drop(stdin);
        let complaint = Arc::new(Mutex::new(Vec::new()));
        let spawned = thread::Builder::new()
            .name("task-manager-remote-errors".to_owned())
            .spawn({
                let complaint = complaint.clone();
                let child = child.clone();
                move || keep_complaint(stderr, &complaint, &child)
            });
        let complaints = spawned.ok();
        let quiet = Arc::new(AtomicBool::new(false));
        let (heard, listening) = mpsc::sync_channel(1);
        let _ = thread::Builder::new()
            .name("task-manager-remote-quiet".to_owned())
            .spawn({
                let child = child.clone();
                let quiet = quiet.clone();
                move || end_when_quiet(&listening, &child, &quiet, QUIET_LIMIT)
            });
        let reading = thread::Builder::new()
            .name("task-manager-remote".to_owned())
            .spawn(move || {
                read_moments(stdout, &sender, &status, &heard);
                drop(heard);
                if let Some(complaints) = complaints {
                    let _ = complaints.join();
                }
                let exit = lock(&child).take().and_then(|mut child| child.wait().ok());
                let complaint = lock(&complaint);
                let mut status = lock(&status);
                *status = Status::Ended(ended(
                    &String::from_utf8_lossy(&complaint),
                    exit,
                    quiet.load(Ordering::Acquire),
                    *status == Status::Live,
                ));
            });
        if reading.is_err() {
            feed.stop();
            *lock(&feed.status) = Status::Ended(Failure::transient(
                "Task Manager could not start reading that machine.",
            ));
        }
        feed
    }

    #[cfg(test)]
    pub fn stand_in(alias: &str) -> Self {
        let (_sender, updates) = mpsc::sync_channel(WAITING_UPDATES);
        Self {
            alias: alias.to_owned(),
            child: Arc::new(Mutex::new(None)),
            updates,
            status: Arc::new(Mutex::new(Status::Connecting)),
        }
    }

    #[cfg(test)]
    pub fn measured(alias: &str, text: &[u8]) -> Self {
        let (feed, machine) = Self::fed(alias);
        machine.send(text);
        feed
    }

    #[cfg(test)]
    pub fn failed(alias: &str, failure: Failure) -> Self {
        let feed = Self::stand_in(alias);
        *lock(&feed.status) = Status::Ended(failure);
        feed
    }

    #[cfg(test)]
    pub fn fed(alias: &str) -> (Self, Sending) {
        let (sender, updates) = mpsc::sync_channel(WAITING_UPDATES);
        let status = Arc::new(Mutex::new(Status::Connecting));
        let feed = Self {
            alias: alias.to_owned(),
            child: Arc::new(Mutex::new(None)),
            updates,
            status: status.clone(),
        };
        (feed, Sending { sender, status })
    }

    pub fn alias(&self) -> &str {
        &self.alias
    }

    pub fn status(&self) -> Status {
        lock(&self.status).clone()
    }

    /// Everything that arrived since the last call, oldest first.
    pub fn take_arrivals(&self) -> Vec<Arrival> {
        self.updates.try_iter().collect()
    }

    fn stop(&self) {
        end(&self.child);
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        // The reading thread notices the end of the output, collects `ssh`
        // and ends by itself; nothing here waits for it.
        self.stop();
    }
}

/// Uses -C because repetitive /proc output compresses ~6x (over 100 KiB/s uncompressed).
fn ssh_command(alias: &str) -> Command {
    let mut command = Command::new("ssh");
    command.args([
        "-T",
        "-C",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=15",
        "-o",
        "ServerAliveInterval=10",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "LogLevel=ERROR",
        "--",
        alias,
        "sh",
        "-s",
    ]);
    command
}

fn read_moments(
    mut stdout: impl Read,
    sender: &SyncSender<Arrival>,
    status: &Mutex<Status>,
    heard: &SyncSender<()>,
) {
    let mut lines = Lines::default();
    let mut parser = Parser::default();
    let mut measurer = Measurer::default();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = match stdout.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        // Anything arriving keeps the connection from counting as quiet.
        let _ = heard.try_send(());
        let mut events = Vec::new();
        lines.feed(&buffer[..read], |line| {
            if let Some(event) = parser.line(line) {
                events.push(event);
            }
        });
        for event in events {
            let Some(arrival) = measurer.take(event, Instant::now(), record::now_seconds()) else {
                continue;
            };
            if let Arrival::Moment(_) = arrival {
                *lock(status) = Status::Live;
            }
            match sender.try_send(arrival) {
                Ok(()) | Err(TrySendError::Full(_)) => {}
                Err(TrySendError::Disconnected(_)) => return,
            }
        }
    }
}

fn keep_complaint(
    mut stderr: ChildStderr,
    complaint: &Mutex<Vec<u8>>,
    child: &Mutex<Option<Child>>,
) {
    let mut buffer = [0; 4096];
    loop {
        match stderr.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => {
                let mut kept = lock(complaint);
                let room = MAX_COMPLAINT_BYTES.saturating_sub(kept.len());
                kept.extend_from_slice(&buffer[..read.min(room)]);
                if String::from_utf8_lossy(&kept).contains(LOGIN_CHECK_TEXT) {
                    drop(kept);
                    end(child);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// End the connection once nothing arrives for `limit`, marking it `quiet`;
/// a reading thread that ends first closes `listening`, which ends this too.
fn end_when_quiet(
    listening: &Receiver<()>,
    child: &Mutex<Option<Child>>,
    quiet: &AtomicBool,
    limit: Duration,
) {
    loop {
        match listening.recv_timeout(limit) {
            Ok(()) => {}
            Err(RecvTimeoutError::Timeout) => {
                quiet.store(true, Ordering::Release);
                end(child);
                return;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Stop `ssh`; its output then ends and the reading thread says why.
fn end(child: &Mutex<Option<Child>>) {
    if let Some(child) = lock(child).as_mut() {
        let _ = child.kill();
    }
}

fn cannot_start(error: &io::Error) -> Failure {
    if error.kind() == io::ErrorKind::NotFound {
        Failure::permanent(
            "ssh is not installed on this computer, so no other machine can be watched.",
        )
    } else {
        Failure::transient("Task Manager could not start ssh.")
    }
}

/// Why the connection ended. `lived` says that a reading had arrived through
/// it: `ssh` had already accepted the machine and the key, so whatever the
/// machine printed afterwards is no refusal of either.
fn ended(complaint: &str, exit: Option<ExitStatus>, quiet: bool, lived: bool) -> Failure {
    let said = |words: &[&str]| words.iter().any(|word| complaint.contains(word));
    if said(&[LOGIN_CHECK_TEXT]) {
        return Failure::permanent("That machine's Tailscale SSH waits for you to log in through a browser. Run ssh with its name in a terminal once, open the link it prints, then choose it again.");
    }
    if quiet {
        return Failure::transient("That machine stopped sending readings.");
    }
    if !lived {
        // The changed key comes first: ssh ends both complaints with the
        // same line.
        if said(&[
            "REMOTE HOST IDENTIFICATION HAS CHANGED",
            "has changed and you have requested strict checking",
        ]) {
            return Failure::permanent("Warning: that machine's SSH host key has changed. It may have been reinstalled, or another machine may be posing as it. Check the new key in a terminal before you update known_hosts, then choose the machine again.");
        }
        if said(&["Host key verification failed"]) {
            return Failure::permanent("SSH does not know that machine's host key yet. Connect to it once in a terminal, then choose it again.");
        }
        if said(&["Permission denied", "Too many authentication failures"]) {
            return Failure::permanent("That machine did not accept this computer's SSH key. Copy a key to it with ssh-copy-id, then choose it again.");
        }
        // A resolver that could not be asked says nothing about the name.
        if said(&["Temporary failure in name resolution"]) {
            return Failure::transient(
                "This computer could not look up that machine's name. Its network may be down.",
            );
        }
        if said(&["Could not resolve hostname", "Name or service not known"]) {
            return Failure::permanent("SSH could not find a machine by that name.");
        }
    }
    Failure::transient(if said(&["Connection refused"]) {
        "That machine refused the SSH connection."
    } else if said(&["timed out", "No route to host", "Network is unreachable"]) {
        "That machine did not answer."
    } else if exit.is_some_and(|exit| exit.code() == Some(255)) || exit.is_none() {
        "The connection to that machine ended."
    } else {
        "That machine stopped sending readings."
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn two_moments() -> Vec<u8> {
        let mut text = b"/etc/passwd:me:x:1000:1000::/home/me:/bin/sh\nP 4096\nI\n".to_vec();
        text.extend_from_slice(moment(100.0, 1000, 9000, 50).as_bytes());
        text.extend_from_slice(moment(102.0, 1100, 9300, 150).as_bytes());
        text
    }

    fn parse(text: &[u8]) -> Vec<Event> {
        let mut lines = Lines::default();
        let mut parser = Parser::default();
        let mut events = Vec::new();
        lines.feed(text, |line| {
            if let Some(event) = parser.line(line) {
                events.push(event);
            }
        });
        events
    }

    fn moment(uptime: f64, busy: u64, idle: u64, ticks: u64) -> String {
        format!(
            "T\n\
             D /sys/block/sda/device\n\
             /proc/stat:cpu  {busy} 0 0 {idle} 0 0 0 0 0 0\n\
             /proc/stat:cpu0 {half_busy} 0 0 {half_idle} 0 0 0 0 0 0\n\
             /proc/stat:cpu1 {half_busy} 0 0 {half_idle} 0 0 0 0 0 0\n\
             /proc/stat:btime 1700000000\n\
             /proc/meminfo:MemTotal:        8000000 kB\n\
             /proc/meminfo:MemAvailable:    2000000 kB\n\
             /proc/uptime:{uptime:.2} 10.00\n\
             /proc/diskstats:   8       0 sda 10 0 100 0 20 0 200 0 0 {disk_ms} 0 0 0 0 0 0 0\n\
             /sys/block/sda/size:2000\n\
             /proc/42/stat:42 (worker) R 1 42 42 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 3 0 500 1000 25 0\n\
             /proc/42/cmdline:/usr/bin/worker\0--busy\0\n\
             /proc/42/status:Uid:\t1000\t1000\t1000\t1000\n\
             E\n",
            half_busy = busy / 2,
            half_idle = idle / 2,
            disk_ms = (uptime * 1000.0) as u64,
        )
    }

    #[test]
    fn the_script_reads_with_posix_commands_from_standard_input() {
        assert!(SCRIPT.starts_with("export LC_ALL=C\n"));
        assert!(SCRIPT.contains("grep -a -H ''"));
        assert!(SCRIPT.ends_with("done\n"));
        assert!(
            SCRIPT.contains(&format!(
                "tail -n {} \"$h\"",
                crate::history::RETAINED_SAMPLES
            )),
            "no more history crosses the network than a window keeps"
        );
        let first_moment = SCRIPT.find("  echo E\n").expect("a moment ends");
        let asks_for_drives = SCRIPT.find("then drives;").expect("the drives are read");
        assert!(
            first_moment < asks_for_drives,
            "the first reading waits for no disk service"
        );
        assert!(!SCRIPT.contains("\ndrives\n"));
        let command = ssh_command("builder");
        let arguments = command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(command.get_program(), "ssh");
        assert!(arguments.contains(&"BatchMode=yes".to_owned()));
        assert!(
            arguments.contains(&"-C".to_owned()),
            "the readings cross the network uncompressed"
        );
        assert_eq!(
            arguments[arguments.len() - 4..],
            ["--", "builder", "sh", "-s"]
        );
    }

    #[test]
    fn an_alias_is_one_word_ssh_cannot_take_for_an_option() {
        assert!(valid_alias("builder"));
        assert!(valid_alias("me@nas.example:2222"));
        assert!(!valid_alias(""));
        assert!(!valid_alias("-oProxyCommand=evil"));
        assert!(!valid_alias("two words"));
        assert!(!valid_alias("line\nbreak"));
        assert!(!valid_alias(&"a".repeat(256)));
    }

    #[test]
    fn identity_and_moments_come_back_as_the_files_they_were() {
        let mut text = b"/etc/passwd:root:x:0:0::/root:/bin/sh\n/etc/passwd:me:x:1000:1000::/home/me:/bin/sh\nP 4096\nI\n".to_vec();
        text.extend_from_slice(moment(100.0, 1000, 9000, 50).as_bytes());
        let events = parse(&text);
        assert_eq!(events.len(), 2);
        let Event::Identity {
            page_size,
            passwd,
            past,
        } = &events[0]
        else {
            panic!("identity first");
        };
        assert_eq!(*page_size, Some(4096));
        assert!(past.is_empty(), "no history service there");
        assert_eq!(
            passwd.as_deref(),
            Some("root:x:0:0::/root:/bin/sh\nme:x:1000:1000::/home/me:/bin/sh")
        );
        let Some(Event::Moment(copy)) = events.into_iter().nth(1) else {
            panic!("a moment second");
        };
        assert!(copy.bytes() > 0);
        let files = Files::Copy(Arc::new(copy));
        assert_eq!(
            files
                .read_to_string(std::path::Path::new("/proc/meminfo"))
                .as_deref(),
            Some("MemTotal:        8000000 kB\nMemAvailable:    2000000 kB")
        );
        assert_eq!(
            files.read_prefix(std::path::Path::new("/proc/42/cmdline"), usize::MAX),
            Some(b"/usr/bin/worker\0--busy\0".to_vec())
        );
        assert!(files.exists(std::path::Path::new("/sys/block/sda/device")));
    }

    #[test]
    fn a_command_line_cannot_end_a_moment_or_pose_as_another_file() {
        let text = b"P 4096\nI\nT\n/proc/9/cmdline:evil\n/proc/9/cmdline:E\n/proc/9/cmdline:/proc/1/stat:forged\nE\n";
        let events = parse(text);
        assert_eq!(events.len(), 2);
        let Some(Event::Moment(copy)) = events.into_iter().nth(1) else {
            panic!("one moment");
        };
        let files = Files::Copy(Arc::new(copy));
        assert_eq!(
            files
                .read_to_string(std::path::Path::new("/proc/9/cmdline"))
                .as_deref(),
            Some("evil\nE\n/proc/1/stat:forged")
        );
        assert_eq!(
            files.read_prefix(std::path::Path::new("/proc/1/stat"), usize::MAX),
            None
        );
    }

    #[test]
    fn an_endless_line_keeps_its_beginning_and_an_oversized_moment_is_dropped() {
        let mut lines = Lines::default();
        let mut seen = Vec::new();
        let long = vec![b'x'; MAX_LINE_BYTES * 3];
        lines.feed(&long, |line| seen.push(line.len()));
        lines.feed(b"y\nshort\n", |line| seen.push(line.len()));
        assert_eq!(seen, [MAX_LINE_BYTES, 5]);

        let mut parser = Parser::default();
        assert!(parser.line(b"I").is_some());
        assert!(parser.line(b"T").is_none());
        let filler = vec![b'z'; MAX_LINE_BYTES - 20];
        let mut line = b"/proc/1/cmdline:".to_vec();
        line.extend_from_slice(&filler);
        for _ in 0..(MAX_MOMENT_BYTES / filler.len() + 1) {
            parser.line(&line);
        }
        assert!(parser.line(b"E").is_none());
        assert!(parser.line(b"T").is_none());
        assert!(matches!(parser.line(b"E"), Some(Event::Moment(_))));
    }

    #[test]
    fn a_remote_load_is_the_change_between_two_moments_on_the_remote_clock() {
        let mut text = b"/etc/passwd:me:x:1000:1000::/home/me:/bin/sh\nP 4096\nI\n".to_vec();
        text.extend_from_slice(moment(100.0, 1000, 9000, 50).as_bytes());
        // Two seconds later on the remote machine: a quarter of the machine
        // was busy, and the worker spent one of its two processors' seconds.
        text.extend_from_slice(moment(102.0, 1100, 9300, 150).as_bytes());
        let mut measurer = Measurer::default();
        let arrived = Instant::now();
        let mut updates = Vec::new();
        // However late the network delivers the second moment, the interval
        // between them is the remote machine's two seconds.
        for (index, event) in parse(&text).into_iter().enumerate() {
            let at = arrived + Duration::from_secs(7 * index as u64);
            updates.extend(
                measurer
                    .take(event, at, 1_700_000_000 + index as u64)
                    .and_then(Arrival::moment),
            );
        }
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].machine.cpu_load, None);
        let second = &updates[1];
        assert_eq!(second.machine.cpu_load, Some(0.25));
        assert_eq!(second.machine.memory.total, 8_000_000 * 1024);
        assert_eq!(second.machine.disks.len(), 1);
        assert_eq!(second.machine.disks[0].busy, Some(1.0));
        let worker = second
            .table
            .rows
            .iter()
            .find(|row| row.process.pid == 42)
            .expect("the worker is listed");
        assert_eq!(worker.process.user, "me");
        assert_eq!(worker.process.command, "/usr/bin/worker --busy");
        assert_eq!(worker.process.memory, 25 * 4096);
        assert_eq!(worker.load, Some(0.25));
        assert_eq!(second.sample.cpu, Some(0.25));
        assert!(second
            .sample
            .processes
            .as_ref()
            .is_some_and(|history| history.processes.iter().any(|process| process.pid == 42)));
    }

    #[test]
    fn a_machine_that_started_again_is_measured_from_its_new_start() {
        let mut text = b"P 4096\nI\n".to_vec();
        text.extend_from_slice(moment(5000.0, 100_000, 900_000, 50).as_bytes());
        text.extend_from_slice(moment(20.0, 100, 900, 5).as_bytes());
        text.extend_from_slice(moment(21.0, 150, 1000, 10).as_bytes());
        let mut measurer = Measurer::default();
        let updates = parse(&text)
            .into_iter()
            .filter_map(|event| {
                measurer
                    .take(event, Instant::now(), 0)
                    .and_then(Arrival::moment)
            })
            .collect::<Vec<_>>();
        assert_eq!(updates.len(), 3);
        assert_eq!(updates[1].machine.cpu_load, None);
        assert_eq!(updates[2].machine.cpu_load, Some(0.3333));
    }

    #[test]
    fn ssh_s_complaints_become_what_the_person_can_do() {
        let changed = "@@@@@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n@@@@@@@@@@@\nHost key for builder has changed and you have requested strict checking.\nHost key verification failed.";
        for (complaint, words, permanent) in [
            ("me@builder: Permission denied (publickey).", "ssh-copy-id", true),
            ("Received disconnect: Too many authentication failures", "ssh-copy-id", true),
            ("No ED25519 host key is known for builder.\nHost key verification failed.", "does not know", true),
            (changed, "has changed", true),
            ("ssh: Could not resolve hostname nope: Name or service not known", "could not find", true),
            ("ssh: Could not resolve hostname nope: Temporary failure in name resolution", "network may be down", false),
            ("# Tailscale SSH requires an additional check.\n# To authenticate, visit: https://x", "open the link it prints", true),
            ("ssh: connect to host builder port 22: Connection refused", "refused the SSH", false),
            ("ssh: connect to host builder port 22: Connection timed out", "did not answer", false),
            ("ssh: connect to host builder port 22: No route to host", "did not answer", false),
            ("", "ended", false),
        ] {
            let failure = ended(complaint, None, false, false);
            assert!(failure.words().contains(words), "{complaint}: {failure:?}");
            assert_eq!(failure.permanent, permanent, "{complaint}");
        }
        let failure = ended("", None, true, true);
        assert!(failure.words().contains("stopped sending readings"));
        assert!(!failure.permanent);
        let unknown = ended("Host key verification failed.", None, false, false);
        let changed = ended(changed, None, false, false);
        assert_ne!(unknown, changed);
        assert!(changed.words().contains("posing as it"), "{changed:?}");
        assert!(changed.words().contains("known_hosts"));
    }

    #[test]
    fn a_connection_that_had_delivered_readings_was_not_refused() {
        for complaint in [
            "sh: 1: cannot open /root/x: Permission denied",
            "Host key verification failed.",
        ] {
            let failure = ended(complaint, None, false, true);
            assert_eq!(
                failure,
                Failure::transient("The connection to that machine ended.")
            );
        }
    }

    #[test]
    fn a_tailscale_login_wall_ends_the_connection_and_says_what_to_do() {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "echo '# Tailscale SSH requires an additional check.' >&2; exec tail -f /dev/null",
        ]);
        let feed = Feed::start("builder", command);
        // The kill follows the complaint at once; the bound only stops a
        // broken build from waiting forever, far beyond any host's load.
        let mut waited = 0;
        while !matches!(feed.status(), Status::Ended(_)) {
            assert!(waited < 600, "the login wall was never noticed");
            let _ = feed.updates.recv_timeout(Duration::from_secs(1));
            waited += 1;
        }
        assert!(
            matches!(feed.status(), Status::Ended(failure) if failure.permanent && failure.words().contains("log in"))
        );
    }

    #[test]
    fn a_quiet_connection_is_ended_and_a_talking_one_is_not() {
        let (heard, listening) = mpsc::sync_channel(1);
        let child = Mutex::new(None);
        let quiet = AtomicBool::new(false);
        drop(heard);
        end_when_quiet(&listening, &child, &quiet, Duration::from_millis(1));
        assert!(
            !quiet.load(Ordering::Acquire),
            "a reader that ended first ends the watch"
        );
        let (_heard, listening) = mpsc::sync_channel::<()>(1);
        end_when_quiet(&listening, &child, &quiet, Duration::from_millis(1));
        assert!(quiet.load(Ordering::Acquire));
    }

    #[test]
    fn the_history_service_s_past_and_state_arrive_before_the_first_moment() {
        let line = |taken: u64| {
            crate::history::write_sample(&Sample {
                taken,
                cpu: Some(0.5),
                memory: 0.25,
                ..Sample::default()
            })
        };
        let mut text = format!(
            "P 4096\nH {}H {}H not a reading\nV task-manager-recorder-{RECORDER_VERSION}\nA active\nI\n",
            line(10),
            line(11)
        )
        .into_bytes();
        text.extend_from_slice(moment(1.0, 10, 90, 1).as_bytes());
        text.extend_from_slice(b"V \nA inactive\n");
        let (sender, arrivals) = mpsc::sync_channel(WAITING_UPDATES);
        let status = Mutex::new(Status::Connecting);
        read_moments(
            io::Cursor::new(text),
            &sender,
            &status,
            &mpsc::sync_channel(1).0,
        );
        let arrivals = arrivals.try_iter().collect::<Vec<_>>();
        assert_eq!(arrivals.len(), 4);
        let Arrival::Service(installed) = &arrivals[0] else {
            panic!("the service's state comes with the identity");
        };
        assert!(installed.current());
        let Arrival::Past(past) = &arrivals[1] else {
            panic!("then the history it kept");
        };
        assert_eq!(
            past.iter().map(|sample| sample.taken).collect::<Vec<_>>(),
            [10, 11],
            "a line that is no reading is left out"
        );
        assert!(matches!(arrivals[2], Arrival::Moment(_)));
        let Arrival::Service(gone) = &arrivals[3] else {
            panic!("and the state again later");
        };
        assert_eq!(
            *gone,
            Service {
                installed: None,
                running: Some(false),
            }
        );
        assert!(!gone.current());
        let outdated = Service {
            installed: Some("0000000000000000".to_owned()),
            running: Some(true),
        };
        assert!(!outdated.current());
    }

    #[test]
    fn a_remote_disk_service_s_answers_become_its_drives() {
        let inventory = r#"{"type":"a{oa{sa{sv}}}","data":[{"/org/freedesktop/UDisks2/drives/Fast":{"org.freedesktop.UDisks2.Drive":{"Model":{"type":"s","data":"Fast SSD"},"Size":{"type":"t","data":2000000000000},"Removable":{"type":"b","data":false},"RotationRate":{"type":"i","data":0},"ConnectionBus":{"type":"s","data":"pci"}},"org.freedesktop.UDisks2.NVMe.Controller":{"SmartUpdated":{"type":"t","data":1},"SmartPowerOnHours":{"type":"t","data":96},"SmartCriticalWarning":{"type":"as","data":[]}}},"/org/freedesktop/UDisks2/block_devices/nvme0n1":{"org.freedesktop.UDisks2.Block":{"Drive":{"type":"o","data":"/org/freedesktop/UDisks2/drives/Fast"},"Device":{"type":"ay","data":[47,100,101,118,47,110,118,109,101,48,110,49,0]}}}}]}"#;
        let attributes = r#"{"type":"a{sv}","data":[{"total_data_written":{"type":"t","data":214748364800},"percent_used":{"type":"y","data":20},"avail_spare":{"type":"y","data":98},"media_errors":{"type":"t","data":0}}]}"#;
        let text = format!(
            "U {inventory}\nW /org/freedesktop/UDisks2/drives/Fast org.freedesktop.UDisks2.NVMe.Controller {attributes}\nW /org/freedesktop/UDisks2/drives/Fast org.freedesktop.Unknown {attributes}\nZ\n"
        );
        let events = parse(text.as_bytes());
        let [Event::Drives(drives)] = &events[..] else {
            panic!("one drive inventory, got {events:?}");
        };
        assert_eq!(drives.len(), 1);
        let drive = &drives[0];
        assert_eq!(drive.model, "Fast SSD");
        assert_eq!(drive.device.as_deref(), Some("nvme0n1"));
        assert_eq!(drive.lifetime_writes, Some(214_748_364_800));
        assert_eq!(drive.endurance_used_percent, Some(20));
        assert_eq!(drive.power_on_seconds, Some(96 * 3600));

        let mut measurer = Measurer::default();
        for event in parse(text.as_bytes()) {
            assert!(measurer
                .take(event, Instant::now(), 1_700_000_000)
                .is_none());
        }
        let mut moments = b"I\n".to_vec();
        moments.extend_from_slice(moment(1.0, 10, 90, 1).as_bytes());
        let machine = parse(&moments)
            .into_iter()
            .filter_map(|event| measurer.take(event, Instant::now(), 1_700_000_000))
            .find_map(Arrival::moment)
            .expect("a moment")
            .machine;
        assert_eq!(
            machine.solid_state_drives.map(|drives| drives.len()),
            Some(1)
        );
        assert_eq!(machine.storage_freshness.last_success, Some(1_700_000_000));
    }

    #[test]
    fn a_missing_ssh_is_said_at_once() {
        let feed = Feed::start("builder", Command::new("/nonexistent/ssh"));
        assert!(
            matches!(feed.status(), Status::Ended(failure) if failure.permanent && failure.words().contains("not installed"))
        );
        assert!(feed.take_arrivals().is_empty());
        assert_eq!(feed.alias(), "builder");
    }

    #[test]
    fn every_measured_moment_reaches_the_window_and_makes_the_machine_live() {
        let mut text = b"P 4096\nI\n".to_vec();
        text.extend_from_slice(moment(1.0, 10, 90, 1).as_bytes());
        text.extend_from_slice(moment(2.0, 20, 180, 2).as_bytes());
        let (sender, updates) = mpsc::sync_channel(WAITING_UPDATES);
        let status = Mutex::new(Status::Connecting);
        read_moments(
            io::Cursor::new(text),
            &sender,
            &status,
            &mpsc::sync_channel(1).0,
        );
        assert_eq!(updates.try_iter().count(), 2);
        assert_eq!(*status.lock().unwrap(), Status::Live);
    }
}
