//! What an application process says on its standard output and error.
//!
//! Every program the broker starts for an application — a window's launch, a
//! background half, a helper — writes both streams into a pipe of its own
//! launch, and everything it starts inside (its session-bus holder,
//! Bubblewrap, the bus daemon and proxy, the program itself) inherits that
//! pipe. A launch handed `/dev/null` instead left nothing behind: a holder
//! refusing an option or a program exiting at once with status 1 said why
//! into nothing, and its crash capsule could not tell.
//!
//! One broker thread reads every launch's pipe. It keeps the last
//! [`LAUNCH_OUTPUT_TAIL_BYTES`] of each in memory, which an application's
//! crash capsule records as that process's own last words, and forwards each
//! line verbatim to the broker's own error stream, the session journal, as a
//! window's launch that inherited that stream always wrote there: tests and
//! people read an application's lines with `journalctl -t seeddesk -o cat`.
//! Forwarding is limited per launch to a burst of [`JOURNAL_BURST_BYTES`]
//! refilled at [`JOURNAL_REFILL_BYTES_PER_SECOND`]: a program that writes
//! without end costs one small buffer and a bounded share of the journal, and
//! never the disk. Output beyond the limit is still kept in the tail, and the
//! journal is told, under the application's name, how much was withheld.
//!
//! An app from an asset repository the person marked external is somebody
//! else's text: agents read the journal, and must tell its words from
//! SeedDesk's own records. Such a launch's lines are forwarded only as one
//! `application_output` record each, which carries the line inside the
//! labelled form of [`seeddesk_core::outside_text`], escaped and named as
//! outside text; its allowance counts the record written. Such a launch keeps
//! no tail: its crash prepares no capsule.
//!
//! A pipe is read until every process holding it is gone, so a daemon a
//! launch left running still has its output kept. Application processes do
//! not outlive the broker that owns their launch, so no writer is left with
//! a pipe nobody reads.

use super::*;
use std::collections::VecDeque;
use std::os::fd::AsFd;
use std::sync::atomic::AtomicU32;
use std::sync::PoisonError;

pub(super) const LAUNCH_OUTPUT_TAIL_BYTES: usize = 16 * 1024;
/// The longest line forwarded to the journal as one entry; a longer one is
/// forwarded in pieces of this size.
const LAUNCH_OUTPUT_LINE_BYTES: usize = 2048;
/// How much one launch may forward to the journal at once. A busy program's
/// start, the Mutator's included, stays well inside it.
const JOURNAL_BURST_BYTES: u64 = 256 * 1024;
/// How fast that allowance comes back: a chatty program's steady output
/// passes, and one writing without pause reaches the journal at this rate.
const JOURNAL_REFILL_BYTES_PER_SECOND: u64 = 4 * 1024;
/// How much the reader takes from one pipe before it looks at the others, so
/// a launch that writes without pause cannot keep the others' output unread.
const READ_ROUND_BYTES: usize = 64 * 1024;
/// How much a capsule takes from a pipe that is still being written when it
/// reads the tail, so a live writer cannot hold the capsule's capture.
const TAIL_DRAIN_BYTES: usize = 1024 * 1024;

/// Every launch output pipe still read, and the reader's wake. The reader
/// starts with the first launch and reads for as long as the broker runs.
struct LaunchOutputRegistry {
    open: Mutex<Vec<Arc<LaunchOutput>>>,
    wake: seeddesk_wait::Wake,
}

static LAUNCH_OUTPUTS: Mutex<Option<Arc<LaunchOutputRegistry>>> = Mutex::new(None);

fn launch_output_registry() -> Result<Arc<LaunchOutputRegistry>> {
    let mut registry = LAUNCH_OUTPUTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(registry) = registry.as_ref() {
        return Ok(registry.clone());
    }
    let started = Arc::new(LaunchOutputRegistry {
        open: Mutex::new(Vec::new()),
        wake: seeddesk_wait::Wake::new().context("prepare the application output reader")?,
    });
    let reader = started.clone();
    thread::Builder::new()
        .name("seeddesk-app-output".to_owned())
        .spawn(move || read_launch_outputs(&reader))
        .context("start the application output reader")?;
    *registry = Some(started.clone());
    Ok(started)
}

/// Creates a launch output pipe and returns (LaunchOutput, write-end fd for stdout/stderr);
/// external-repository launches keep no tail and reach the journal only in labelled records.
pub(super) fn open_launch_output(
    application_id: &str,
    half: ApplicationHalf,
    external_repository: bool,
) -> Result<(Arc<LaunchOutput>, Arc<OwnedFd>)> {
    let registry = launch_output_registry()?;
    let (output, writer) = LaunchOutput::open(application_id, half, external_repository)?;
    registry
        .open
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(output.clone());
    registry
        .wake
        .wake()
        .context("tell the application output reader about a launch")?;
    Ok((output, writer))
}

fn read_launch_outputs(registry: &LaunchOutputRegistry) {
    // Where the next look starts, so the first pipe listed is not always the
    // one read first.
    let mut first = 0_usize;
    loop {
        let open = registry
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let start = if open.is_empty() {
            0
        } else {
            first % open.len()
        };
        let order: Vec<usize> = (start..open.len()).chain(0..start).collect();
        let mut watched: Vec<(BorrowedFd<'_>, seeddesk_wait::Interest)> = order
            .iter()
            .map(|&index| {
                (
                    open[index].reader.as_fd(),
                    seeddesk_wait::Interest::Readable,
                )
            })
            .collect();
        watched.push((registry.wake.as_fd(), seeddesk_wait::Interest::Readable));
        let ready = match seeddesk_wait::first_ready(&watched, &seeddesk_wait::Forever) {
            Ok(Some(ready)) => ready,
            Ok(None) => continue,
            Err(error) => {
                error!(
                    event = "application_output_reader_failed",
                    error = %format_args!("{error:#}"),
                    "application output is no longer kept or forwarded"
                );
                return;
            }
        };
        drop(watched);
        if ready == order.len() {
            let _ = registry.wake.clear();
            continue;
        }
        let output = &open[order[ready]];
        first = order[ready] + 1;
        if output.read(READ_ROUND_BYTES, crate::clock::behaviour()) == PipeState::Ended {
            registry
                .open
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|open| !Arc::ptr_eq(open, output));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PipeState {
    Open,
    Ended,
}

pub(in crate::compositor) struct LaunchOutput {
    application_id: String,
    half: ApplicationHalf,
    external_repository: bool,
    /// The launch's process once it was started; zero before. Shared with an
    /// external launch's label, so naming it never waits for the reader.
    pid: Arc<AtomicU32>,
    reader: OwnedFd,
    kept: Mutex<KeptOutput>,
}

impl LaunchOutput {
    fn open(
        application_id: &str,
        half: ApplicationHalf,
        external_repository: bool,
    ) -> Result<(Arc<Self>, Arc<OwnedFd>)> {
        let (reader, writer) = std::io::pipe().context("prepare an application's output pipe")?;
        let reader = OwnedFd::from(reader);
        set_nonblocking(reader.as_raw_fd())
            .context("make an application's output pipe nonblocking")?;
        let now = crate::clock::behaviour();
        let pid = Arc::new(AtomicU32::new(0));
        let kept = if external_repository {
            KeptOutput::labelled(now, application_id, half, pid.clone())
        } else {
            KeptOutput::new(now)
        };
        Ok((
            Arc::new(Self {
                application_id: application_id.to_owned(),
                half,
                external_repository,
                pid,
                reader,
                kept: Mutex::new(kept),
            }),
            Arc::new(OwnedFd::from(writer)),
        ))
    }

    pub(super) fn started(&self, pid: u32) {
        self.pid.store(pid, Ordering::Relaxed);
    }

    /// The launch's latest output for its crash capsule, including whatever
    /// is still in the pipe: everything an ended process wrote is there.
    pub(super) fn tail(&self) -> String {
        let _ = self.read(TAIL_DRAIN_BYTES, crate::clock::behaviour());
        self.kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .describe()
    }

    fn read(&self, limit: usize, now: Instant) -> PipeState {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        if kept.ended {
            return PipeState::Ended;
        }
        let mut buffer = [0_u8; 8192];
        let mut taken = 0;
        while taken < limit {
            match rustix::io::read(&self.reader, &mut buffer) {
                Ok(0) => {
                    kept.ended = true;
                    kept.flush_line(now, |line| self.forward(line));
                    return PipeState::Ended;
                }
                Ok(count) => {
                    taken += count;
                    kept.take(&buffer[..count], now, |line| self.forward(line));
                }
                Err(rustix::io::Errno::INTR) => {}
                Err(rustix::io::Errno::AGAIN) => break,
                Err(error) => {
                    warn!(
                        event = "application_output_unreadable",
                        application_id = %self.application_id,
                        error = %error
                    );
                    kept.ended = true;
                    return PipeState::Ended;
                }
            }
        }
        PipeState::Open
    }

    fn forward(&self, forwarded: Forwarded<'_>) {
        let pid = self.pid.load(Ordering::Relaxed);
        let role = role_of(self.half);
        match forwarded {
            Forwarded::Line(record) => {
                // One locked write per line, as the broker's own log records
                // are written, so neither splits the other.
                let _ = std::io::stderr().lock().write_all(record);
            }
            Forwarded::Withholding => warn!(
                event = "application_output_withheld",
                application_id = %self.application_id,
                role,
                pid,
                "{}",
                withheld_message(self.external_repository)
            ),
            Forwarded::Resumed { withheld } => info!(
                event = "application_output_resumed",
                application_id = %self.application_id,
                role,
                pid,
                withheld_bytes = withheld,
                "output is forwarded again"
            ),
        }
    }
}

fn role_of(half: ApplicationHalf) -> &'static str {
    match half {
        ApplicationHalf::Window => "window",
        ApplicationHalf::Background => "background",
    }
}

/// What the journal is told when a launch's output starts being withheld. An
/// external repository's launch keeps no tail and gets no crash report.
fn withheld_message(external_repository: bool) -> &'static str {
    if external_repository {
        "this program writes faster than the journal takes its output; the rest is discarded until it slows down"
    } else {
        "this program writes faster than the journal takes its output; the rest is kept only for its crash report until it slows down"
    }
}

struct OutputLabel {
    application_id: String,
    role: &'static str,
    pid: Arc<AtomicU32>,
}

/// Wraps an external-repository line in a newline-terminated JSON application_output record via
/// seeddesk_core::outside_text.
/// JSON escaping prevents record-splitting or spoofing SeedDesk logs, and even 2,048 control bytes
/// (6x escaped) stay far below journald's line limit.
fn labelled_record(application_id: &str, role: &str, pid: u32, line: &[u8]) -> Vec<u8> {
    let text = seeddesk_core::outside_text::external_repository_value(
        &String::from_utf8_lossy(line),
        line.len(),
    );
    format!(
        "{{\"event\":\"application_output\",\"application_id\":{},\"role\":\"{role}\",\"pid\":{pid},\"text\":{text}}}\n",
        serde_json::Value::from(application_id)
    )
    .into_bytes()
}

#[derive(Debug, PartialEq, Eq)]
enum Forwarded<'a> {
    /// One line as it is written to the journal, newline included: verbatim,
    /// or an external repository's line inside its labelled record.
    Line(&'a [u8]),
    Withholding,
    Resumed {
        withheld: u64,
    },
}

struct KeptOutput {
    tail: VecDeque<u8>,
    /// Bytes dropped from the front of the tail.
    dropped: u64,
    line: Vec<u8>,
    budget: JournalBudget,
    /// Set for an external repository's launch, which keeps no tail and
    /// forwards each line only inside its labelled record.
    label: Option<OutputLabel>,
    ended: bool,
}

impl KeptOutput {
    fn new(now: Instant) -> Self {
        Self {
            tail: VecDeque::new(),
            dropped: 0,
            line: Vec::new(),
            budget: JournalBudget::new(now),
            label: None,
            ended: false,
        }
    }

    fn labelled(
        now: Instant,
        application_id: &str,
        half: ApplicationHalf,
        pid: Arc<AtomicU32>,
    ) -> Self {
        Self {
            label: Some(OutputLabel {
                application_id: application_id.to_owned(),
                role: role_of(half),
                pid,
            }),
            ..Self::new(now)
        }
    }

    fn take(&mut self, bytes: &[u8], now: Instant, mut forward: impl FnMut(Forwarded<'_>)) {
        if self.label.is_none() {
            self.tail.extend(bytes);
            let excess = self.tail.len().saturating_sub(LAUNCH_OUTPUT_TAIL_BYTES);
            if excess > 0 {
                self.tail.drain(..excess);
                self.dropped = self.dropped.saturating_add(excess as u64);
            }
        }
        for &byte in bytes {
            if byte == b'\n' {
                self.flush_line(now, &mut forward);
            } else {
                self.line.push(byte);
                if self.line.len() >= LAUNCH_OUTPUT_LINE_BYTES {
                    self.flush_line(now, &mut forward);
                }
            }
        }
    }

    fn flush_line(&mut self, now: Instant, mut forward: impl FnMut(Forwarded<'_>)) {
        if self.line.is_empty() {
            return;
        }
        // What is written is what is charged: a line with its newline, so
        // empty lines are not free, or the whole record a labelled line is
        // written in, which escaping makes up to six times longer.
        let record = match &self.label {
            None => {
                self.line.push(b'\n');
                std::mem::take(&mut self.line)
            }
            Some(label) => labelled_record(
                &label.application_id,
                label.role,
                label.pid.load(Ordering::Relaxed),
                &self.line,
            ),
        };
        let cost = record.len() as u64;
        match self.budget.admit(now, cost) {
            Admission::Forward { withheld } => {
                if withheld > 0 {
                    forward(Forwarded::Resumed { withheld });
                }
                forward(Forwarded::Line(&record));
            }
            Admission::Withhold { first } => {
                if first {
                    forward(Forwarded::Withholding);
                }
            }
        }
        self.line.clear();
    }

    fn describe(&self) -> String {
        if self.label.is_some() {
            return "The process is an app of an external asset repository, whose output is not kept.\n".to_owned();
        }
        if self.tail.is_empty() {
            return "The process and the programs it started wrote nothing to their standard output or error.\n".to_owned();
        }
        let (front, back) = self.tail.as_slices();
        let mut bytes = Vec::with_capacity(self.tail.len());
        bytes.extend_from_slice(front);
        bytes.extend_from_slice(back);
        let mut text = if self.dropped == 0 {
            format!(
                "Everything the process and the programs it started wrote to their standard output and error ({} bytes):\n",
                bytes.len()
            )
        } else {
            format!(
                "The last {} bytes the process and the programs it started wrote to their standard output and error ({} earlier bytes were not kept):\n",
                bytes.len(),
                self.dropped
            )
        };
        text.push_str(&String::from_utf8_lossy(&bytes));
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text
    }
}

struct JournalBudget {
    available: u64,
    refilled: Instant,
    withheld: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum Admission {
    Forward { withheld: u64 },
    Withhold { first: bool },
}

impl JournalBudget {
    fn new(now: Instant) -> Self {
        Self {
            available: JOURNAL_BURST_BYTES,
            refilled: now,
            withheld: 0,
        }
    }

    fn admit(&mut self, now: Instant, cost: u64) -> Admission {
        let elapsed = now.saturating_duration_since(self.refilled);
        let refill = elapsed
            .as_millis()
            .saturating_mul(u128::from(JOURNAL_REFILL_BYTES_PER_SECOND))
            / 1000;
        if refill > 0 {
            self.available = self
                .available
                .saturating_add(u64::try_from(refill).unwrap_or(u64::MAX))
                .min(JOURNAL_BURST_BYTES);
            self.refilled = now;
        }
        if cost <= self.available {
            self.available -= cost;
            Admission::Forward {
                withheld: std::mem::take(&mut self.withheld),
            }
        } else {
            let first = self.withheld == 0;
            self.withheld = self.withheld.saturating_add(cost);
            Admission::Withhold { first }
        }
    }
}

/// The streams a launch's program is started with. Its standard output and
/// error go to the launch's output pipe, except a standard output the broker
/// reads itself (a clipboard converter's answer).
pub(super) fn launch_streams(
    start: &ApplicationStart,
    output: &Arc<OwnedFd>,
) -> crate::spawner::Streams {
    crate::spawner::Streams {
        input: start.standard_input.clone(),
        output: start
            .standard_output
            .clone()
            .unwrap_or_else(|| LaunchStream::Descriptor(output.clone())),
        error: LaunchStream::Descriptor(output.clone()),
    }
}

/// Fallback streams when the output pipe could not be made: normal launches inherit the broker's
/// verbatim journal streams, while external-repository launches go nowhere so unlabelled text never
/// reaches the journal.
pub(super) fn pipeless_launch_streams(
    start: &ApplicationStart,
    external_repository: bool,
) -> crate::spawner::Streams {
    let unkept = if external_repository {
        LaunchStream::Null
    } else {
        LaunchStream::Inherit
    };
    crate::spawner::Streams {
        input: start.standard_input.clone(),
        output: start
            .standard_output
            .clone()
            .unwrap_or_else(|| unkept.clone()),
        error: unkept,
    }
}

#[cfg(test)]
#[path = "launch_output_tests.rs"]
mod tests;
