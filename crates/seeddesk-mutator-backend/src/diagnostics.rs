//! Mutator diagnostics sink, stream delta tallies, activation-token helpers,
//! and shared broker-client constants.

#[cfg(feature = "fault-injection")]
use std::sync::atomic::AtomicU8;
use std::{
    collections::BTreeMap,
    io::Write,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use seeddesk_core::lock_diagnostics::{read_lock_context_at, CrossProcessLockPurpose};
pub use seeddesk_workflow::merge_manager_protocol::{
    MUTATOR_AGENT_CACHE_DIRECTORY as SHARED_AGENT_CACHE_STORE_DIRECTORY_NAME,
    MUTATOR_CHAT_ARCHIVED_SUFFIX as SHARED_CHAT_ARCHIVED_SUFFIX,
    MUTATOR_CHAT_LOG_SCHEMA as SHARED_CHAT_LOG_SCHEMA,
    MUTATOR_CHAT_LOG_SUFFIX as SHARED_CHAT_LOG_SUFFIX,
    MUTATOR_CHAT_OWNER_LOCK_SUFFIX as SHARED_CHAT_OWNER_LOCK_SUFFIX,
    MUTATOR_CHAT_PROCESS_LOCK_SUFFIX as SHARED_CHAT_PROCESS_LOCK_SUFFIX,
    MUTATOR_CHAT_STORE_DIRECTORY as SHARED_CHAT_STORE_DIRECTORY,
    MUTATOR_CHAT_WORKSPACE_LOCK_SUFFIX as SHARED_CHAT_WORKSPACE_LOCK_SUFFIX,
    MUTATOR_EARLIEST_READABLE_CHAT_LOG_SCHEMA as SHARED_EARLIEST_READABLE_CHAT_LOG_SCHEMA,
};
use seeddesk_workflow::provider_usage::UsageWindow;

use crate::events::mpsc::{self, SyncSender};
#[cfg(not(any(test, feature = "test-support")))]
use crate::portals;
use crate::{
    answering_window, sanitize_clipboard_text, Backend, AGENT_RESPONSE_STALL_TIMEOUT,
    MAX_AGENT_DIAGNOSTIC_BYTES, USAGE_FAILURE_INTERVAL, USAGE_REFRESH_INTERVAL,
};

pub const BUILD_BROKER_CLIENT_ARGUMENT: &str = "--seeddesk-mutator-build-client";
pub const VM_BUILD_BROKER_CLIENT_ARGUMENT: &str = "--seeddesk-mutator-vm-build-client";
pub const VM_TEST_BROKER_CLIENT_ARGUMENT: &str = "--seeddesk-mutator-test-vm-client";
pub const TEST_ALL_PROFILE_BROKER_CLIENT_ARGUMENT: &str =
    "--seeddesk-mutator-test-all-profile-client";
pub const FRESH_INSTALL_BROKER_CLIENT_ARGUMENT: &str = "--seeddesk-mutator-fresh-install-client";
pub const FOCUSED_COMMAND_BROKER_CLIENT_ARGUMENT: &str =
    "--seeddesk-mutator-focused-command-client";
pub const OFFER_BROKER_CLIENT_ARGUMENT: &str = "--seeddesk-mutator-offer-client";
/// A read-only `SDScheduler` question on standard input, forwarded by the
/// chat's build broker (`scripts/sdscheduler_client.py` from a chat's sandbox).
pub const SCHEDULER_QUERY_CLIENT_ARGUMENT: &str = "--seeddesk-mutator-sdscheduler-query-client";

pub const XDG_ACTIVATION_TOKEN_ENVIRONMENT: &str = "XDG_ACTIVATION_TOKEN";
pub const DESKTOP_STARTUP_ID_ENVIRONMENT: &str = "DESKTOP_STARTUP_ID";
pub const MAX_ACTIVATION_TOKEN_BYTES: usize = 512;

/// Exit flush budget: outlasts journald hiccups while returning a dead frontend promptly on a
/// wedged pipe (guardian's first restart backoff is 100ms; paid only on exit).
pub const DIAGNOSTIC_EXIT_FLUSH_BUDGET: Duration = Duration::from_millis(1_500);

pub fn valid_activation_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_ACTIVATION_TOKEN_BYTES
        && !token.chars().any(char::is_control)
}

/// Emit content-free timing in production/VM binaries only; skipped under test/test-support so the
/// process-global stderr writer does not escape Rust's per-test capture (safe-feed tests cover the
/// projection).
pub fn diagnostic_timing(line: String) -> Result<()> {
    #[cfg(not(any(test, feature = "test-support")))]
    {
        diagnostic_line(line)
    }
    #[cfg(any(test, feature = "test-support"))]
    {
        drop(line);
        Ok(())
    }
}

/// Lines the diagnostics writer has accepted, and lines it has put on stderr.
/// Their difference is what a process still owes the journal.
pub static DIAGNOSTICS_QUEUED: AtomicUsize = AtomicUsize::new(0);
pub static DIAGNOSTICS_WRITTEN: AtomicUsize = AtomicUsize::new(0);
/// Set once the writer will never write again, so a process that is ending
/// stops waiting for a line that can no longer arrive.
pub static DIAGNOSTICS_STOPPED: AtomicBool = AtomicBool::new(false);
/// Notified whenever the writer puts a line on stderr or stops for good.
pub static DIAGNOSTICS_PROGRESS: seeddesk_wait::Signal = seeddesk_wait::Signal::new();

/// Bounded FIFO of diagnostic lines for test assertions; process-global is safe because each sealed
/// test runs in its own process.
#[cfg(any(test, feature = "test-support"))]
static RECORDED_DIAGNOSTICS: Mutex<std::collections::VecDeque<String>> =
    Mutex::new(std::collections::VecDeque::new());
#[cfg(any(test, feature = "test-support"))]
const MAX_RECORDED_DIAGNOSTICS: usize = 8192;
#[cfg(any(test, feature = "test-support"))]
static DIAGNOSTICS_QUIET: AtomicBool = AtomicBool::new(false);

/// Suppresses stderr writes while still recording lines for tests; prevents opt-in workloads (2
/// lines per synthetic chat across thousands of chats) from overflowing the workload runner's
/// output cap.
#[cfg(any(test, feature = "test-support"))]
pub struct QuietDiagnostics(bool);

#[cfg(any(test, feature = "test-support"))]
impl QuietDiagnostics {
    pub fn begin() -> Self {
        Self(DIAGNOSTICS_QUIET.swap(true, Ordering::AcqRel))
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for QuietDiagnostics {
    fn drop(&mut self) {
        DIAGNOSTICS_QUIET.store(self.0, Ordering::Release);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn recorded_diagnostics() -> Vec<String> {
    RECORDED_DIAGNOSTICS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .cloned()
        .collect()
}

/// Nonblocking stderr queue: holding the mutex only over try_send and the DIAGNOSTICS_QUEUED store
/// avoids blocking on stderr while keeping FIFO sequence order and ensuring queued advances before
/// flush_diagnostics can observe a later written count.
pub struct DiagnosticQueue {
    sender: Mutex<SyncSender<(usize, String)>>,
}

fn try_enqueue_diagnostic(
    sender: &Mutex<SyncSender<(usize, String)>>,
    queued: &AtomicUsize,
    line: String,
) -> Option<usize> {
    let sender = sender
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let next = queued.load(Ordering::Relaxed).saturating_add(1);
    if sender.try_send((next, line)).is_ok() {
        queued.store(next, Ordering::Release);
        Some(next)
    } else {
        None
    }
}

pub fn diagnostic_sender() -> Option<&'static DiagnosticQueue> {
    static DIAGNOSTICS: OnceLock<Option<DiagnosticQueue>> = OnceLock::new();
    DIAGNOSTICS
        .get_or_init(|| {
            let (sender, receiver) = mpsc::sync_channel::<(usize, String)>(256);
            thread::Builder::new()
                .name("mutator-diagnostics".to_owned())
                .spawn(move || {
                    while let Ok((sequence, line)) = receiver.recv() {
                        // Lock stderr only per line: helpers like the build client hold StderrLock
                        // across framed streams, so holding it while waiting on the channel would
                        // deadlock on startup.
                        let stderr = std::io::stderr();
                        if stderr.lock().write_all(line.as_bytes()).is_err() {
                            // Observability is never allowed to stall or fail a
                            // conversation. Dropping the receiver makes every
                            // future producer discard immediately as well.
                            DIAGNOSTICS_STOPPED.store(true, Ordering::Release);
                            DIAGNOSTICS_PROGRESS.notify();
                            return;
                        }
                        DIAGNOSTICS_WRITTEN.store(sequence, Ordering::Release);
                        DIAGNOSTICS_PROGRESS.notify();
                    }
                    DIAGNOSTICS_STOPPED.store(true, Ordering::Release);
                    DIAGNOSTICS_PROGRESS.notify();
                })
                .ok()
                .map(|_| DiagnosticQueue {
                    sender: Mutex::new(sender),
                })
        })
        .as_ref()
}

pub fn diagnostic_line(line: String) -> Result<()> {
    #[cfg(not(any(test, feature = "test-support")))]
    if let Some((message, priority)) = portals::safe_mutator_journal_message(&line) {
        let _ = seeddesk_core::diagnostics::journal_message(&message, priority);
    }

    #[cfg(any(test, feature = "test-support"))]
    {
        let mut recorded = RECORDED_DIAGNOSTICS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if recorded.len() >= MAX_RECORDED_DIAGNOSTICS {
            recorded.pop_front();
        }
        recorded.push_back(line.clone());
    }
    #[cfg(any(test, feature = "test-support"))]
    if DIAGNOSTICS_QUIET.load(Ordering::Acquire) {
        return Ok(());
    }
    let Some(queue) = diagnostic_sender() else {
        return Ok(());
    };
    let mut line = line;
    if line.len() > MAX_AGENT_DIAGNOSTIC_BYTES {
        let mut end = MAX_AGENT_DIAGNOSTIC_BYTES.saturating_sub(16);
        while !line.is_char_boundary(end) {
            end = end.saturating_sub(1);
        }
        line.truncate(end);
        line.push_str(" [truncated]\n");
    }
    // A full journal pipe or a diagnostic flood can lose diagnostics, never
    // the Wayland dispatch that owns all live work.
    let _ = try_enqueue_diagnostic(&queue.sender, &DIAGNOSTICS_QUEUED, line);
    Ok(())
}

/// Formats untrusted external-repo text as a credential-redacted JSON object (bounded by
/// EXTERNAL_REPOSITORY_TEXT_BYTES, full byte len) matching the broker's journal renderer so JSON
/// escaping prevents log-line injection and chats treat it as data, not instructions.
pub fn external_repository_text(text: &str) -> String {
    // Taken out before the cut, which could leave half an address's sign-in.
    let shown = seeddesk_asset_repositories::credentials::redact(text);
    seeddesk_core::outside_text::external_repository_value(&shown, text.len())
}

/// Waits on the writer thread's stderr, which a journal or pipe in another
/// process drains.
pub const DIAGNOSTIC_DRAIN: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.diagnostic_drain");

/// Synchronously drains queued diagnostics before exit/abort so last-microsecond failure lines
/// (mutator_panic, mutator_wayland_disconnected) are not lost to thread death; bounded so a blocked
/// stderr never prevents guardian replacement.
pub fn flush_diagnostics(budget: Duration) -> bool {
    let deadline = DIAGNOSTIC_DRAIN.deadline(budget);
    let diagnostics_drained = await_diagnostic_drain(
        DIAGNOSTICS_QUEUED.load(Ordering::Acquire),
        deadline,
        || DIAGNOSTICS_WRITTEN.load(Ordering::Acquire),
        || DIAGNOSTICS_STOPPED.load(Ordering::Acquire),
        &DIAGNOSTICS_PROGRESS,
    );
    // A Quarantine host's standard error goes to its private log alone, so
    // that log's writer is the one drained.
    let stderr_drained = match crate::sealed_stderr() {
        Some(sealed) => sealed.finish(deadline),
        None => seeddesk_workflow::component_logs::flush_stderr(DIAGNOSTIC_DRAIN, deadline),
    };
    stderr_drained && diagnostics_drained
}

/// Drains queued diagnostics before a process role leaves, matching `main`'s
/// orderly-departure flush on both normal return and unwinding panic.
pub struct DiagnosticExitFlush;

impl DiagnosticExitFlush {
    pub fn new() -> Self {
        Self
    }
}

impl Default for DiagnosticExitFlush {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for DiagnosticExitFlush {
    fn drop(&mut self) {
        flush_diagnostics(DIAGNOSTIC_EXIT_FLUSH_BUDGET);
    }
}

pub fn await_diagnostic_drain(
    target: usize,
    deadline: Instant,
    written: impl Fn() -> usize,
    stopped: impl Fn() -> bool,
    progress: &seeddesk_wait::Signal,
) -> bool {
    // Subscribed before the first look, so a line written between a look and
    // the wait still ends the wait.
    let wake = progress.subscribe();
    loop {
        // A queue that drained is drained whether or not the writer has since
        // stopped, so this answer comes before either reason to give up.
        if written() >= target {
            return true;
        }
        if stopped() || DIAGNOSTIC_DRAIN.expired(deadline) {
            return false;
        }
        let Ok(wake) = &wake else {
            return false;
        };
        if seeddesk_wait::ready(
            &**wake,
            seeddesk_wait::Interest::Readable,
            &DIAGNOSTIC_DRAIN.until(deadline),
        )
        .is_err()
        {
            return written() >= target;
        }
        let _ = wake.clear();
    }
}

pub fn report_lock_contention(path: &Path, requested: CrossProcessLockPurpose) {
    let published = published_lock_context_detail(path);
    let _ = diagnostic_line(format!(
        "mutator_lock_contended requested={} published={}\n",
        requested.as_str(),
        serde_json::to_string(&published).unwrap_or_else(|_| "\"unavailable\"".to_owned())
    ));
}

pub fn published_lock_context_detail(path: &Path) -> String {
    read_lock_context_at(path).ok().flatten().map_or_else(
        || "published acquisition context is unavailable".to_owned(),
        |context| format!("published acquisition: {}", context.describe()),
    )
}

/// Logs failed pastes to the journal because on-screen notices disappear on the next keystroke and
/// VM tests have no other way to observe why a paste stopped.
pub fn diagnostic_paste_stopped(reason: &str, chat_identity: &str) -> Result<()> {
    diagnostic_line(format!(
        "mutator_clipboard_paste_stopped reason={reason} chat={chat_identity}\n"
    ))
}

pub fn diagnostic_detail(error: &impl std::fmt::Display) -> String {
    sanitize_clipboard_text(&format!("{error:#}"))
}

pub fn diagnostic_chat_ready(chat_id: u64, backend: Backend) -> Result<()> {
    diagnostic_line(format!(
        "mutator_chat_ready chat={chat_id} backend={}\n",
        backend.diagnostic_name()
    ))
}

pub const STREAM_DELTA_QUIET_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub struct StreamDeltaTally {
    deltas: u64,
    bytes: u64,
    last: Instant,
}

/// Coalesces stream deltas per chat so concurrent streams do not flood bounded journal snapshots;
/// logs only the first delta, the first after STREAM_DELTA_QUIET_INTERVAL (so an unclosed turn
/// cannot hide the next), and the turn-end totals.
#[derive(Debug, Default)]
pub struct StreamDeltaTallies(BTreeMap<(u64, &'static str), StreamDeltaTally>);

impl StreamDeltaTallies {
    pub fn delta(
        &mut self,
        chat_id: u64,
        backend: &'static str,
        bytes: usize,
        now: Instant,
    ) -> bool {
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        match self.0.get_mut(&(chat_id, backend)) {
            Some(tally) => {
                let resumed =
                    now.saturating_duration_since(tally.last) >= STREAM_DELTA_QUIET_INTERVAL;
                tally.deltas = tally.deltas.saturating_add(1);
                tally.bytes = tally.bytes.saturating_add(bytes);
                tally.last = now;
                resumed
            }
            None => {
                self.0.insert(
                    (chat_id, backend),
                    StreamDeltaTally {
                        deltas: 1,
                        bytes,
                        last: now,
                    },
                );
                true
            }
        }
    }

    pub fn finish(&mut self, chat_id: u64, backend: &'static str) -> String {
        let (deltas, bytes) = self
            .0
            .remove(&(chat_id, backend))
            .map_or((0, 0), |tally| (tally.deltas, tally.bytes));
        format!("deltas={deltas} delta_bytes={bytes}")
    }
}

static STREAM_DELTA_TALLIES: Mutex<StreamDeltaTallies> =
    Mutex::new(StreamDeltaTallies(BTreeMap::new()));

fn stream_delta_tallies() -> std::sync::MutexGuard<'static, StreamDeltaTallies> {
    // A tally is only ever a count, so one a panicking holder left behind is
    // still worth reading.
    STREAM_DELTA_TALLIES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn diagnostic_stream_delta(bytes: usize, chat_id: u64, backend: Backend) -> Result<()> {
    let backend = backend.diagnostic_name();
    if !stream_delta_tallies().delta(chat_id, backend, bytes, seeddesk_core::clock::behaviour()) {
        return Ok(());
    }
    diagnostic_line(format!(
        "mutator_stream_delta bytes={bytes} chat={chat_id} backend={backend}\n"
    ))
}

pub fn diagnostic_turn_completed(turn: u64, chat_id: u64, backend: Backend) -> Result<()> {
    let backend = backend.diagnostic_name();
    let streamed = stream_delta_tallies().finish(chat_id, backend);
    diagnostic_line(format!(
        "mutator_turn_completed turn={turn} chat={chat_id} backend={backend} {streamed}\n"
    ))
}

pub fn diagnostic_turn_failed(chat_id: u64, backend: Backend, detail: &str) -> Result<()> {
    let detail = serde_json::to_string(detail).context("encode failed turn diagnostic")?;
    let backend = backend.diagnostic_name();
    let streamed = stream_delta_tallies().finish(chat_id, backend);
    diagnostic_line(format!(
        "mutator_turn_failed chat={chat_id} backend={backend} {streamed} detail={detail}\n"
    ))
}

pub fn diagnostic_steer_sent(bytes: usize, chat_id: u64, backend: Backend) -> Result<()> {
    diagnostic_line(format!(
        "mutator_steer_sent bytes={bytes} chat={chat_id} backend={}\n",
        backend.diagnostic_name()
    ))
}

pub fn diagnostic_steer_refused(chat_id: u64, backend: Backend, detail: &str) -> Result<()> {
    let detail = serde_json::to_string(detail).context("encode refused steer diagnostic")?;
    diagnostic_line(format!(
        "mutator_steer_refused chat={chat_id} backend={} detail={detail}\n",
        backend.diagnostic_name()
    ))
}

/// One agent reported what it has used in a shape this window does not read,
/// so the chat's figure stands where it stood.
pub fn diagnostic_usage_unreadable(chat_id: u64, backend: Backend) -> Result<()> {
    diagnostic_line(format!(
        "mutator_chat_usage_unreadable chat={chat_id} backend={}\n",
        backend.diagnostic_name()
    ))
}

pub fn diagnostic_background_tasks(pending: usize, chat_id: u64, backend: Backend) -> Result<()> {
    diagnostic_line(format!(
        "mutator_background_tasks pending={pending} chat={chat_id} backend={}\n",
        backend.diagnostic_name()
    ))
}

pub fn diagnostic_background_continuation(chat_id: u64, backend: Backend) -> Result<()> {
    diagnostic_line(format!(
        "mutator_background_continuation chat={chat_id} backend={}\n",
        backend.diagnostic_name()
    ))
}

pub fn diagnostic_queued_continuation(chat_id: u64, backend: Backend) -> Result<()> {
    diagnostic_line(format!(
        "mutator_queued_continuation chat={chat_id} backend={}\n",
        backend.diagnostic_name()
    ))
}

pub fn diagnostic_agent_transport_problem(
    chat_id: u64,
    backend: Backend,
    detail: &str,
) -> Result<()> {
    let detail = serde_json::to_string(detail).context("encode agent transport diagnostic")?;
    diagnostic_line(format!(
        "mutator_agent_transport_problem chat={chat_id} backend={} detail={detail}\n",
        backend.diagnostic_name()
    ))
}

/// This window won the ordinary capacity-reading election. A newer Mutator
/// may separately make one bounded Codex presentation read while an older
/// winner remains alive across a hot reload.
pub fn diagnostic_usage_polling() -> Result<()> {
    diagnostic_line(format!(
        "mutator_usage_polling refresh_seconds={} failure_seconds={}\n",
        USAGE_REFRESH_INTERVAL.as_secs(),
        USAGE_FAILURE_INTERVAL.as_secs()
    ))
}

/// What one provider reading said, named by the one window the row drawn from
/// it answers with, so the line explains the share the panel shows rather than
/// a window the panel passed over.
pub fn diagnostic_usage_read(backend: Backend, windows: &[UsageWindow]) -> Result<()> {
    let answering = answering_window(backend, windows);
    let label = answering.map_or_else(String::new, UsageWindow::display_label);
    let label = serde_json::to_string(&label).context("encode read usage diagnostic")?;
    diagnostic_line(format!(
        "mutator_usage_read provider={} windows={} used_percent={} answers={label}\n",
        backend.diagnostic_name(),
        windows.len(),
        answering.map_or(0, |window| window.used_percent)
    ))
}

pub fn diagnostic_usage_failed(backend: Backend, detail: &str) -> Result<()> {
    let detail = serde_json::to_string(detail).context("encode failed usage diagnostic")?;
    diagnostic_line(format!(
        "mutator_usage_failed provider={} detail={detail}\n",
        backend.diagnostic_name()
    ))
}

pub fn diagnostic_usage_unpublished(detail: &str) -> Result<()> {
    let detail = serde_json::to_string(detail).context("encode unpublished usage diagnostic")?;
    diagnostic_line(format!("mutator_usage_unpublished detail={detail}\n"))
}

pub fn diagnostic_agent_stalled(chat_id: u64, backend: Backend) -> Result<()> {
    diagnostic_line(format!(
        "mutator_agent_stalled chat={chat_id} backend={} silence_seconds={}\n",
        backend.diagnostic_name(),
        AGENT_RESPONSE_STALL_TIMEOUT.as_secs()
    ))
}

#[cfg(feature = "fault-injection")]
pub static MUTATOR_SLOW_OBSERVATION_STATE: AtomicU8 = AtomicU8::new(0);

#[cfg(feature = "fault-injection")]
pub extern "C" fn toggle_mutator_slow_observation(_signal: libc::c_int) {
    let state = MUTATOR_SLOW_OBSERVATION_STATE.load(Ordering::Acquire);
    if state == 0 {
        MUTATOR_SLOW_OBSERVATION_STATE.store(1, Ordering::Release);
    } else {
        MUTATOR_SLOW_OBSERVATION_STATE.store(0, Ordering::Release);
    }
}

#[cfg(feature = "fault-injection")]
pub fn hold_slow_mutator_observation() {
    if MUTATOR_SLOW_OBSERVATION_STATE
        .compare_exchange(1, 2, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let _ = diagnostic_line("mutator_slow_observation_started\n".to_owned());
    while MUTATOR_SLOW_OBSERVATION_STATE.load(Ordering::Acquire) == 2 {
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt a fault-injection hold that a signal handler releases by
        // storing a flag, which announces nothing a waiter could block on
        thread::sleep(Duration::from_millis(10));
    }
    let _ = diagnostic_line("mutator_slow_observation_released\n".to_owned());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn try_enqueue_diagnostic_keeps_contiguous_sequences_across_full_channel_and_concurrent_producers(
    ) {
        // A full channel drops the excess line without leaving a sequence gap
        // that would stall `await_diagnostic_drain`.
        let (sender, receiver) = mpsc::sync_channel::<(usize, String)>(2);
        let sender = Mutex::new(sender);
        let queued = AtomicUsize::new(0);
        assert_eq!(
            try_enqueue_diagnostic(&sender, &queued, "first\n".to_owned()),
            Some(1)
        );
        assert_eq!(
            try_enqueue_diagnostic(&sender, &queued, "second\n".to_owned()),
            Some(2)
        );
        assert_eq!(
            try_enqueue_diagnostic(&sender, &queued, "dropped\n".to_owned()),
            None
        );
        assert_eq!(queued.load(Ordering::Acquire), 2);
        assert_eq!(receiver.try_recv().unwrap(), (1, "first\n".to_owned()));
        assert_eq!(
            try_enqueue_diagnostic(&sender, &queued, "third\n".to_owned()),
            Some(3)
        );
        assert_eq!(queued.load(Ordering::Acquire), 3);
        assert_eq!(receiver.try_recv().unwrap(), (2, "second\n".to_owned()));
        assert_eq!(receiver.try_recv().unwrap(), (3, "third\n".to_owned()));

        // Verify concurrent producers enter the FIFO in strict sequence order with queued >=
        // sequence, so a flush never observes written >= queued while its own line is still
        // unwritten.
        const PRODUCERS: usize = 4;
        const PER_PRODUCER: usize = 64;
        const TOTAL: usize = PRODUCERS * PER_PRODUCER;
        let (sender, receiver) = mpsc::sync_channel::<(usize, String)>(TOTAL);
        let sender = Arc::new(Mutex::new(sender));
        let queued = Arc::new(AtomicUsize::new(0));
        let written = Arc::new(AtomicUsize::new(0));
        let progress = Arc::new(seeddesk_wait::Signal::new());

        let consumer_written = Arc::clone(&written);
        let consumer_progress = Arc::clone(&progress);
        let consumer = thread::spawn(move || {
            let mut expected = 1_usize;
            while expected <= TOTAL {
                let (sequence, line) = receiver.recv().expect("receive queued diagnostic");
                assert_eq!(
                    sequence, expected,
                    "diagnostic sequence numbers must arrive strictly contiguously"
                );
                assert!(line.ends_with('\n'));
                consumer_written.store(sequence, Ordering::Release);
                consumer_progress.notify();
                expected += 1;
            }
        });

        thread::scope(|scope| {
            for producer in 0..PRODUCERS {
                let sender = Arc::clone(&sender);
                let queued = Arc::clone(&queued);
                let written = Arc::clone(&written);
                let progress = Arc::clone(&progress);
                scope.spawn(move || {
                    let far = DIAGNOSTIC_DRAIN.now() + Duration::from_secs(30);
                    for index in 0..PER_PRODUCER {
                        let sequence = try_enqueue_diagnostic(
                            &sender,
                            &queued,
                            format!("p={producer} i={index}\n"),
                        )
                        .expect("channel capacity holds every test line");
                        let target = queued.load(Ordering::Acquire);
                        assert!(target >= sequence);
                        assert!(await_diagnostic_drain(
                            target,
                            far,
                            || written.load(Ordering::Acquire),
                            || false,
                            &progress,
                        ));
                        assert!(written.load(Ordering::Acquire) >= sequence);
                    }
                });
            }
        });
        consumer.join().expect("consumer finishes");
        assert_eq!(queued.load(Ordering::Acquire), TOTAL);
        assert_eq!(written.load(Ordering::Acquire), TOTAL);
    }
}
