//! Central frame diagnostics for SeedDesk-owned components.
//!
//! Task Manager's session-long background half is the only writer. Native
//! apps, the Desktop generation, and Mutator send bounded, content-free
//! reports over a socket file in the account's runtime directory, which a
//! sandbox with its own `/run` does not reach. The service verifies each
//! peer UID and PID, enforces one report per bounded component process per
//! minute, and merges every-frame distributions plus detailed slow-frame
//! context into one bounded document for the window frontend and later
//! diagnosis.
//!
//! Not every component reports, and no program outside this repository can.
//! SeedDesk itself measures every application's frames without their help and
//! publishes what it saw once a minute; the service folds each new snapshot of
//! this session into the same document, so a window nobody instrumented has a
//! row here and **Clear stalls** discards both kinds together.
//!
//! A Task Manager window uses the same socket for the one thing it asks of
//! the record: to discard it. The service answers on the same connection, so
//! a window can tell a receiver that cleared the record from one that
//! predates the request and merely closed.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::io::Errno;
use rustix::net::sockopt::socket_peercred;
use seeddesk_app_storage::saved::{self, Format, Saved};
use seeddesk_app_ui::stall::{
    self, FrameBatch, FrameDistribution, FrameOccurrence, FrameSite, SeedDeskComponent, StallBatch,
    StallReport, MAX_COMPONENTS, MAX_COMPONENT_FINDINGS, MAX_REPORT_BYTES, REPORT_INTERVAL,
};
use serde::{Deserialize, Serialize};

const FILE: &str = "frame-stalls-v3.json";
#[cfg(test)]
const PREVIOUS_FILE: &str = "frame-stalls-v2.json";
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_FINDINGS: usize = MAX_COMPONENT_FINDINGS;
const MAX_RECENT_OCCURRENCES: usize = 64;
const MAX_BUILDS: usize = 16;
/// Sessions a finding keeps apart. A machine restarted a few times a day keeps
/// most of a week; a session older than that is still in the totals.
const MAX_RUNS: usize = 16;
/// One-minute buckets a finding keeps: twelve hours, which reads one working
/// day of a session back minute by minute without the document growing with
/// the session's age.
const MAX_MINUTES: usize = 720;
const MINUTE_MS: u64 = 60_000;
/// The broker names a run by a UUID; anything longer or with other characters
/// is not a SeedDesk run identity and is not stamped onto the evidence.
const MAX_RUN_ID_BYTES: usize = 64;
/// Env var naming the receiver's SeedDesk session; matches the run ID the broker files performance
/// snapshots under so findings join that record.
const RUN_ID_ENV: &str = "SEEDDESK_RUN_ID";
const MAX_CONNECTIONS_PER_POLL: usize = 16;
/// Mutator has one primary process and at most eight auxiliary windows. Leave
/// room for that whole declared family plus concurrent instances of a native
/// app while keeping same-UID socket traffic strictly bounded.
const MAX_REPORTERS_PER_COMPONENT: usize = 16;
/// Slack for read-lag/clock skew; a refusal is silent and the reporter discards what it sent.
const ADMISSION_TOLERANCE: Duration = Duration::from_secs(5);
/// How long one whole message may take to arrive, from the moment its
/// connection is taken up. A deadline for the message rather than for each
/// read: a sender trickling a byte at a time cannot hold the receiver longer.
const READ_TIMEOUT: Duration = Duration::from_millis(20);
/// Wait limit for a receiver reply; legacy receivers without request support close at their 1s
/// poll, so 5s expires only if the receiver has stopped.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_ANSWER_BYTES: u64 = 1024;
fn broker_snapshot_path(directory: Option<&OsStr>) -> Option<PathBuf> {
    directory
        .map(Path::new)
        .filter(|path| path.is_absolute() && !path.as_os_str().is_empty())
        .map(|path| path.join("current.json"))
}
/// Every application a desktop may register, and the one row everything else
/// shares.
const MAX_MEASURED_APPLICATIONS: usize = 65;
const MAX_APPLICATION_ID_BYTES: usize = 64;
pub const UNREGISTERED_APPLICATION: &str = "unregistered";

trait PartitionSummary: Sized {
    fn id(&self) -> &str;
    fn valid_id(&self) -> bool;
    fn first_at_ms(&self) -> u64;
    fn last_at_ms(&self) -> u64;
    fn occurrences(&self) -> u64;
    fn timing(&self) -> &FrameDistribution;
    fn merge(&mut self, batch: &FrameBatch);
    fn new(id: String, batch: &FrameBatch) -> Self;

    fn plausible(&self, finding: &Finding) -> bool {
        self.valid_id()
            && self.first_at_ms() > 0
            && self.first_at_ms() <= self.last_at_ms()
            && self.first_at_ms() >= finding.first_frame_at_ms
            && self.last_at_ms() <= finding.last_frame_at_ms
            && self.timing().plausible()
            && self.occurrences() <= self.timing().frames
            && self.occurrences() <= finding.total_occurrences
            && self.timing().frames <= finding.timing.frames
    }
}

fn all_unique_by<'a, T, K: PartialEq>(items: &'a [T], key: impl Fn(&'a T) -> K) -> bool {
    items.iter().enumerate().all(|(index, item)| {
        let current = key(item);
        !items[..index].iter().any(|earlier| key(earlier) == current)
    })
}

fn evict_oldest_if_full<T, K: Ord>(items: &mut Vec<T>, limit: usize, key: impl Fn(&T) -> K) {
    if items.len() >= limit {
        if let Some((oldest, _)) = items.iter().enumerate().min_by_key(|(_, item)| key(item)) {
            items.remove(oldest);
        }
    }
}

fn merge_partition<S: PartitionSummary>(
    items: &mut Vec<S>,
    limit: usize,
    id: &str,
    batch: &FrameBatch,
) {
    if let Some(existing) = items.iter_mut().find(|item| item.id() == id) {
        existing.merge(batch);
        return;
    }
    evict_oldest_if_full(items, limit, S::last_at_ms);
    items.push(S::new(id.to_owned(), batch));
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BuildSummary {
    pub build_id: String,
    pub occurrences: u64,
    pub first_at_ms: u64,
    pub last_at_ms: u64,
    pub timing: FrameDistribution,
}

impl PartitionSummary for BuildSummary {
    fn id(&self) -> &str {
        &self.build_id
    }
    fn valid_id(&self) -> bool {
        stall::valid_build_id(&self.build_id)
    }
    fn first_at_ms(&self) -> u64 {
        self.first_at_ms
    }
    fn last_at_ms(&self) -> u64 {
        self.last_at_ms
    }
    fn occurrences(&self) -> u64 {
        self.occurrences
    }
    fn timing(&self) -> &FrameDistribution {
        &self.timing
    }
    fn merge(&mut self, batch: &FrameBatch) {
        self.first_at_ms = self.first_at_ms.min(batch.first_at_ms);
        self.last_at_ms = self.last_at_ms.max(batch.last_at_ms);
        self.occurrences = self.occurrences.saturating_add(batch.missed_frames);
        self.timing.merge(&batch.timing);
    }
    fn new(build_id: String, batch: &FrameBatch) -> Self {
        Self {
            build_id,
            occurrences: batch.missed_frames,
            first_at_ms: batch.first_at_ms,
            last_at_ms: batch.last_at_ms,
            timing: batch.timing.clone(),
        }
    }
}

/// Per-session frame evidence keyed by the broker's run ID; needed alongside BuildSummary because
/// builds and sessions cross each other, answering "since this boot" without clocks.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RunSummary {
    pub run_id: String,
    pub occurrences: u64,
    pub first_at_ms: u64,
    pub last_at_ms: u64,
    pub timing: FrameDistribution,
}

impl PartitionSummary for RunSummary {
    fn id(&self) -> &str {
        &self.run_id
    }
    fn valid_id(&self) -> bool {
        valid_run_id(&self.run_id)
    }
    fn first_at_ms(&self) -> u64 {
        self.first_at_ms
    }
    fn last_at_ms(&self) -> u64 {
        self.last_at_ms
    }
    fn occurrences(&self) -> u64 {
        self.occurrences
    }
    fn timing(&self) -> &FrameDistribution {
        &self.timing
    }
    fn merge(&mut self, batch: &FrameBatch) {
        self.first_at_ms = self.first_at_ms.min(batch.first_at_ms);
        self.last_at_ms = self.last_at_ms.max(batch.last_at_ms);
        self.occurrences = self.occurrences.saturating_add(batch.missed_frames);
        self.timing.merge(&batch.timing);
    }
    fn new(run_id: String, batch: &FrameBatch) -> Self {
        Self {
            run_id,
            occurrences: batch.missed_frames,
            first_at_ms: batch.first_at_ms,
            last_at_ms: batch.last_at_ms,
            timing: batch.timing.clone(),
        }
    }
}

/// One wall-clock minute bucket; each batch is filed whole under its last frame's minute so it is
/// never split or double-counted, matching the broker's 1-minute snapshot resolution.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MinuteSummary {
    pub minute_start_ms: u64,
    pub frames: u64,
    pub occurrences: u64,
}

impl MinuteSummary {
    fn plausible(&self, finding: &Finding) -> bool {
        self.minute_start_ms > 0
            && self.minute_start_ms.is_multiple_of(MINUTE_MS)
            && self.frames > 0
            && self.occurrences <= self.frames
            && self.minute_start_ms <= finding.last_frame_at_ms
            && self.minute_start_ms.saturating_add(MINUTE_MS) > finding.first_frame_at_ms
    }
}

/// Deduplicated `(SeedDesk component, frame site)` measurement; zero-miss records stay in JSON to
/// preserve the total-frame denominator for later misses and are filtered out by Task Manager.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub component: SeedDeskComponent,
    pub site: FrameSite,
    pub first_frame_at_ms: u64,
    pub last_frame_at_ms: u64,
    pub first_stall_at_ms: Option<u64>,
    pub last_stall_at_ms: Option<u64>,
    pub total_occurrences: u64,
    pub reports: u64,
    pub timing: FrameDistribution,
    /// Detailed occurrences received before the bounded recent ring discarded
    /// older context. This differs from `total_occurrences` only when a client
    /// explicitly reported dropped observations.
    pub contextual_occurrences: u64,
    /// Slow-frame contexts retained oldest first.
    pub recent: Vec<FrameOccurrence>,
    /// Misses whose detailed context is not in `recent`, whether because the
    /// ring aged it out or the measured thread could not enqueue it.
    pub occurrences_without_context: u64,
    pub worst: Option<FrameOccurrence>,
    pub latest: Option<FrameOccurrence>,
    pub builds: Vec<BuildSummary>,
    /// Per-session evidence, oldest first; empty on pre-session docs or outside a SeedDesk session,
    /// kept as an additive field rather than a schema bump because the top-level totals remain
    /// valid.
    #[serde(default)]
    pub runs: Vec<RunSummary>,
    /// A bounded one-minute series of frames and misses, oldest first.
    #[serde(default)]
    pub minutes: Vec<MinuteSummary>,
}

impl Finding {
    fn plausible(&self) -> bool {
        let no_detail = self.first_stall_at_ms.is_none()
            && self.last_stall_at_ms.is_none()
            && self.contextual_occurrences == 0
            && self.recent.is_empty()
            && self.worst.is_none()
            && self.latest.is_none();
        let has_detail = self.first_stall_at_ms.is_some_and(|first| {
            first >= self.first_frame_at_ms
                && self
                    .last_stall_at_ms
                    .is_some_and(|last| first <= last && last <= self.last_frame_at_ms)
        }) && self.contextual_occurrences > 0
            && !self.recent.is_empty()
            && self.worst.as_ref().is_some_and(FrameOccurrence::plausible)
            && self.latest.as_ref().is_some_and(FrameOccurrence::plausible)
            && self.recent.last() == self.latest.as_ref()
            && self.recent.iter().all(|event| {
                (self.first_frame_at_ms..=self.last_frame_at_ms).contains(&event.occurred_at_ms)
                    && self
                        .worst
                        .as_ref()
                        .is_some_and(|worst| event.elapsed_ns <= worst.elapsed_ns)
            })
            && self.worst.as_ref().is_some_and(|worst| {
                (self.first_frame_at_ms..=self.last_frame_at_ms).contains(&worst.occurred_at_ms)
            });
        let stall_shape = self.contextual_occurrences <= self.total_occurrences
            && self.occurrences_without_context
                == self
                    .total_occurrences
                    .saturating_sub(self.recent.len() as u64)
            && self.recent.len() <= MAX_RECENT_OCCURRENCES
            && self.recent.iter().all(FrameOccurrence::plausible)
            && self
                .recent
                .windows(2)
                .all(|pair| pair[0].occurred_at_ms <= pair[1].occurred_at_ms)
            && if self.total_occurrences == 0 {
                no_detail && self.occurrences_without_context == 0
            } else {
                no_detail || has_detail
            };
        self.first_frame_at_ms > 0
            && self.first_frame_at_ms <= self.last_frame_at_ms
            && self.reports > 0
            && self.timing.plausible()
            && self.total_occurrences <= self.timing.frames
            && self.contextual_occurrences >= self.recent.len() as u64
            && stall_shape
            && self.builds.len() <= MAX_BUILDS
            && !self.builds.is_empty()
            && self.builds.iter().all(|build| build.plausible(self))
            && all_unique_by(&self.builds, |build| build.build_id.as_str())
            && self.runs.len() <= MAX_RUNS
            && self.runs.iter().all(|run| run.plausible(self))
            && all_unique_by(&self.runs, |run| run.run_id.as_str())
            && self.minutes.len() <= MAX_MINUTES
            && self.minutes.iter().all(|minute| minute.plausible(self))
            && self
                .minutes
                .windows(2)
                .all(|pair| pair[0].minute_start_ms < pair[1].minute_start_ms)
            && self
                .minutes
                .iter()
                .map(|minute| minute.frames)
                .fold(0_u64, u64::saturating_add)
                <= self.timing.frames
            && self
                .minutes
                .iter()
                .map(|minute| minute.occurrences)
                .fold(0_u64, u64::saturating_add)
                <= self.total_occurrences
    }

    #[must_use]
    pub fn missed_percent(&self) -> f64 {
        self.total_occurrences as f64 * 100.0 / self.timing.frames.max(1) as f64
    }

    #[must_use]
    pub fn p99_ns(&self) -> u64 {
        self.timing.quantile_ns(99, 100)
    }

    #[must_use]
    pub fn aggregate_cpu_percent(&self) -> Option<f64> {
        (self.timing.cpu_frames > 0 && self.timing.cpu_elapsed_ns > 0)
            .then(|| self.timing.cpu_ns as f64 * 100.0 / self.timing.cpu_elapsed_ns as f64)
    }

    #[must_use]
    pub fn aggregate_dominant_stage(&self) -> Option<stall::FrameStage> {
        self.timing
            .stages
            .iter()
            .max_by_key(|stage| stage.max_ns)
            .map(|stage| stage.stage)
    }
}

/// SeedDesk's own frame measurements for an app (never self-reported, no window content); keyed by
/// registry name or `UNREGISTERED_APPLICATION` so unknown apps share one row.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MeasuredApplication {
    pub application: String,
    pub first_frame_at_ms: u64,
    pub last_frame_at_ms: u64,
    /// The end of the last interval in which a frame was late or an answer
    /// slow. One interval is as finely as a published snapshot dates anything.
    pub last_stall_at_ms: Option<u64>,
    /// Every frame SeedDesk received, those whose work it could attribute, and
    /// those whose work exceeded one refresh of the display clocking them.
    pub frames: u64,
    pub measured_frames: u64,
    pub late_frames: u64,
    /// The slowest interval's 99th-percentile work. Quantiles of separate
    /// intervals cannot be merged, so this is the worst one reported.
    pub work_p99_ns: u64,
    /// The frame that overran its refresh period by the largest multiple.
    pub worst_work_ns: Option<u64>,
    pub worst_period_ns: Option<u64>,
    /// Refresh periods between the frames of continuous updates.
    pub pacing_intervals: u64,
    pub pacing_periods: u64,
    /// Clicks, keys and scrolls a frame answered, those answered slowly while
    /// the application was working, and those followed by a late frame it was
    /// not visibly working towards.
    pub inputs_answered: u64,
    pub inputs_slow: u64,
    pub inputs_unattributed: u64,
    pub slowest_answer_ns: u64,
}

impl MeasuredApplication {
    fn plausible(&self) -> bool {
        valid_application_id(&self.application)
            && self.first_frame_at_ms <= self.last_frame_at_ms
            && self.late_frames <= self.measured_frames
            && self.measured_frames <= self.frames
            && self.inputs_slow <= self.inputs_answered
            && self.worst_work_ns.is_some() == self.worst_period_ns.is_some()
            && self.worst_period_ns != Some(0)
            && self.pacing_intervals <= self.pacing_periods
    }

    #[must_use]
    pub const fn stalled(&self) -> bool {
        self.late_frames > 0 || self.inputs_slow > 0
    }

    #[must_use]
    pub fn late_percent(&self) -> f64 {
        if self.measured_frames == 0 {
            0.0
        } else {
            self.late_frames as f64 * 100.0 / self.measured_frames as f64
        }
    }

    #[must_use]
    pub fn mean_pacing(&self) -> Option<f64> {
        (self.pacing_intervals > 0)
            .then(|| self.pacing_periods as f64 / self.pacing_intervals as f64)
    }

    fn fold(&mut self, interval: &BrokerApplicationFrames, captured_at_ms: u64) {
        self.last_frame_at_ms = self.last_frame_at_ms.max(captured_at_ms);
        self.frames = self.frames.saturating_add(interval.frames);
        self.measured_frames = self
            .measured_frames
            .saturating_add(interval.measured_frames.min(interval.frames));
        self.late_frames = self
            .late_frames
            .saturating_add(interval.late_frames.min(interval.measured_frames));
        self.work_p99_ns = self.work_p99_ns.max(nanoseconds(interval.work.p99_ms));
        if let (Some(work), Some(period)) = (interval.worst_work_ms, interval.worst_period_ms) {
            let candidate = (nanoseconds(work), nanoseconds(period));
            // `a/b > c/d` compared as `a*d > c*b`, so no ratio is rounded.
            let larger = self.worst_work_ns.zip(self.worst_period_ns).is_none_or(
                |(held_work, held_period)| {
                    u128::from(candidate.0) * u128::from(held_period)
                        > u128::from(held_work) * u128::from(candidate.1)
                },
            );
            if candidate.1 > 0 && larger {
                self.worst_work_ns = Some(candidate.0);
                self.worst_period_ns = Some(candidate.1);
            }
        }
        self.pacing_intervals = self
            .pacing_intervals
            .saturating_add(interval.pacing.intervals);
        self.pacing_periods = self
            .pacing_periods
            .saturating_add(interval.pacing.periods.max(interval.pacing.intervals));
        self.inputs_answered = self
            .inputs_answered
            .saturating_add(interval.input.answered.count);
        self.inputs_slow = self
            .inputs_slow
            .saturating_add(interval.input.slow.min(interval.input.answered.count));
        self.inputs_unattributed = self
            .inputs_unattributed
            .saturating_add(interval.input.unattributed);
        self.slowest_answer_ns = self
            .slowest_answer_ns
            .max(nanoseconds(interval.input.answered.max_ms));
        if interval.late_frames > 0 || interval.input.slow > 0 {
            self.last_stall_at_ms = Some(captured_at_ms);
        }
    }

    #[cfg(test)]
    pub fn late_without_reporting() -> Self {
        Self {
            application: "appearance-control".to_owned(),
            first_frame_at_ms: 1_000,
            last_frame_at_ms: 61_000,
            last_stall_at_ms: Some(61_000),
            frames: 3_000,
            measured_frames: 2_980,
            late_frames: 2_400,
            work_p99_ns: 16_300_000,
            worst_work_ns: Some(41_000_000),
            worst_period_ns: Some(6_944_444),
            pacing_intervals: 2_900,
            pacing_periods: 6_090,
            inputs_answered: 24,
            inputs_slow: 2,
            inputs_unattributed: 1,
            slowest_answer_ns: 142_000_000,
        }
    }
}

fn nanoseconds(milliseconds: f64) -> u64 {
    if milliseconds.is_finite() && milliseconds > 0.0 {
        // Saturating, and a snapshot's durations are far below the ceiling.
        (milliseconds * 1_000_000.0) as u64
    } else {
        0
    }
}

fn valid_application_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_APPLICATION_ID_BYTES
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.')
        })
}

/// The snapshot SeedDesk last folded in, so none is ever counted twice.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct MeasuredThrough {
    run_id: String,
    sequence: u64,
}

/// The part of a published SeedDesk performance snapshot this record reads.
/// Everything else in that document is ignored rather than refused: it grows
/// with the desktop, and this reader needs four of its fields.
#[derive(Debug, Deserialize)]
struct BrokerSnapshot {
    run_id: String,
    sequence: u64,
    captured_unix_seconds: i64,
    #[serde(default)]
    interval_seconds: f64,
    interval: BrokerInterval,
}

impl BrokerSnapshot {
    fn captured_at_ms(&self) -> u64 {
        u64::try_from(self.captured_unix_seconds)
            .unwrap_or_default()
            .saturating_mul(1_000)
    }

    fn began_at_ms(&self) -> u64 {
        self.captured_at_ms()
            .saturating_sub(nanoseconds(self.interval_seconds * 1_000.0) / 1_000_000)
    }
}

#[derive(Debug, Default, Deserialize)]
struct BrokerInterval {
    /// Absent from a SeedDesk that predates the measurement.
    #[serde(default)]
    application_frames: BTreeMap<String, BrokerApplicationFrames>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct BrokerApplicationFrames {
    frames: u64,
    measured_frames: u64,
    late_frames: u64,
    work: BrokerDurations,
    worst_work_ms: Option<f64>,
    worst_period_ms: Option<f64>,
    pacing: BrokerPacing,
    input: BrokerInput,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct BrokerDurations {
    count: u64,
    p99_ms: f64,
    max_ms: f64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct BrokerPacing {
    intervals: u64,
    periods: u64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct BrokerInput {
    slow: u64,
    unattributed: u64,
    answered: BrokerDurations,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct ComponentSummary {
    component: SeedDeskComponent,
    last_report_at_ms: u64,
    reports: u64,
    dropped_observations: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReporterAdmission {
    component: SeedDeskComponent,
    process_id: u32,
    last_report_at_ms: u64,
    /// Whether this process has already spent the one closing report it is
    /// allowed inside an interval it has otherwise used up.
    closed: bool,
}

#[derive(Default)]
struct ReportAdmissions {
    reporters: Vec<ReporterAdmission>,
}

impl ReportAdmissions {
    fn admit(
        &mut self,
        component: SeedDeskComponent,
        process_id: u32,
        received_at_ms: u64,
        closing: bool,
    ) -> bool {
        if let Some(reporter) = self
            .reporters
            .iter_mut()
            .find(|reporter| reporter.component == component && reporter.process_id == process_id)
        {
            return reporter.readmit(received_at_ms, closing);
        }

        let component_reporters = self
            .reporters
            .iter()
            .filter(|reporter| reporter.component == component)
            .count();
        if component_reporters >= MAX_REPORTERS_PER_COMPONENT {
            let Some((oldest, reporter)) = self
                .reporters
                .iter()
                .enumerate()
                .filter(|(_, reporter)| reporter.component == component)
                .min_by_key(|(_, reporter)| reporter.last_report_at_ms)
            else {
                return false;
            };
            if !due(reporter.last_report_at_ms, received_at_ms) {
                return false;
            }
            self.reporters[oldest] = ReporterAdmission {
                component,
                process_id,
                last_report_at_ms: received_at_ms,
                closed: closing,
            };
            return true;
        }

        self.reporters.push(ReporterAdmission {
            component,
            process_id,
            last_report_at_ms: received_at_ms,
            closed: closing,
        });
        true
    }
}

impl ReporterAdmission {
    /// Admits a reporter once per interval plus one final closing report, because frames drawn
    /// since the last whole interval exist nowhere else once the process exits.
    fn readmit(&mut self, received_at_ms: u64, closing: bool) -> bool {
        if due(self.last_report_at_ms, received_at_ms) {
            self.last_report_at_ms = received_at_ms;
            self.closed = closing;
            return true;
        }
        if closing && !self.closed {
            self.closed = true;
            return true;
        }
        false
    }
}

/// Checks whether an interval minus clock-skew tolerance has elapsed; returns false if the clock
/// moved backwards so it waits for a measurable interval.
fn due(last_report_at_ms: u64, received_at_ms: u64) -> bool {
    let Some(elapsed) = received_at_ms.checked_sub(last_report_at_ms) else {
        return false;
    };
    Duration::from_millis(elapsed).saturating_add(ADMISSION_TOLERANCE) >= REPORT_INTERVAL
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    updated_at_ms: u64,
    components: Vec<ComponentSummary>,
    findings: Vec<Finding>,
    /// What SeedDesk measured of each application without its help. Absent
    /// from a document written before it did, which is why this is an
    /// addition rather than a new schema.
    #[serde(default)]
    measured: Vec<MeasuredApplication>,
    #[serde(default)]
    measured_through: Option<MeasuredThrough>,
    /// Published snapshots of this session that were replaced before this
    /// record read them. Their frames are in none of the rows above.
    #[serde(default)]
    measured_snapshots_missed: u64,
}

const CLEAR_FILE: &str = "frame-stalls-clear.json";

/// Receiver-private recovery state. The public document and wire stay v3.
#[derive(Default, Deserialize, Serialize)]
struct ClearMoment {
    at_ms: u64,
}

impl Saved for ClearMoment {
    const FORMAT: Format = Format::versioned("schema", 1, 256)
        .compact()
        .owner_only()
        .synced();
}

/// The record goes through the shared saved-document store: readable by its
/// owner alone, and nobody's own work, so one that cannot be read is replaced.
impl Saved for Document {
    const FORMAT: Format = Format::versioned("schema", stall::SCHEMA, MAX_FILE_BYTES)
        .compact()
        .owner_only()
        .expendable();
}

impl Document {
    fn plausible(&self) -> bool {
        self.components.len() <= MAX_COMPONENTS
            && self.findings.len() <= MAX_FINDINGS
            && self
                .findings
                .iter()
                .all(|finding| finding.component.supports(finding.site) && finding.plausible())
            && self
                .components
                .iter()
                .all(|component| component.last_report_at_ms > 0 && component.reports > 0)
            && all_unique_by(&self.components, |c| c.component)
            && all_unique_by(&self.findings, |f| (f.component, f.site))
            && self.measured.len() <= MAX_MEASURED_APPLICATIONS
            && self.measured.iter().all(MeasuredApplication::plausible)
            && all_unique_by(&self.measured, |m| m.application.as_str())
            && self
                .measured_through
                .as_ref()
                .is_none_or(|through| valid_run_id(&through.run_id))
    }

    fn discard_before(&mut self, cutoff: u64) {
        if cutoff == 0 {
            return;
        }
        // A Clear whose empty publication failed may leave the whole old
        // record on disk. Keep only evidence that began after the saved cut.
        self.findings
            .retain(|finding| finding.first_frame_at_ms >= cutoff);
        if self.updated_at_ms < cutoff {
            self.measured.clear();
            self.measured_snapshots_missed = 0;
        } else {
            self.measured
                .retain(|reading| reading.first_frame_at_ms >= cutoff);
        }
        self.components.retain(|component| {
            component.last_report_at_ms >= cutoff
                && self
                    .findings
                    .iter()
                    .any(|finding| finding.component == component.component)
        });
        self.updated_at_ms = self.updated_at_ms.max(cutoff);
    }

    /// Folds a new snapshot for this session, returning whether the document changed; intervals
    /// starting before `not_before_ms` are skipped whole so pre-clear frames aren't re-counted.
    fn fold_measured(
        &mut self,
        snapshot: &BrokerSnapshot,
        run_id: &str,
        not_before_ms: u64,
    ) -> bool {
        if snapshot.run_id != run_id || !valid_run_id(&snapshot.run_id) {
            return false;
        }
        let expected = match &self.measured_through {
            Some(through) if through.run_id == snapshot.run_id => {
                if snapshot.sequence <= through.sequence {
                    return false;
                }
                Some(through.sequence.saturating_add(1))
            }
            // The first snapshot this record sees of a session is not a gap:
            // what came before it was measured before this record existed or
            // before it was cleared.
            _ => None,
        };
        if let Some(expected) = expected {
            self.measured_snapshots_missed = self
                .measured_snapshots_missed
                .saturating_add(snapshot.sequence.saturating_sub(expected));
        }
        self.measured_through = Some(MeasuredThrough {
            run_id: snapshot.run_id.clone(),
            sequence: snapshot.sequence,
        });
        if snapshot.began_at_ms() < not_before_ms {
            return true;
        }
        let captured_at_ms = snapshot.captured_at_ms();
        for (application, interval) in &snapshot.interval.application_frames {
            if interval.frames == 0 || !valid_application_id(application) {
                continue;
            }
            let position = self
                .measured
                .iter()
                .position(|measured| measured.application == *application);
            let measured = match position {
                Some(position) => &mut self.measured[position],
                None if self.measured.len() < MAX_MEASURED_APPLICATIONS => {
                    self.measured.push(MeasuredApplication {
                        application: application.clone(),
                        first_frame_at_ms: captured_at_ms,
                        last_frame_at_ms: captured_at_ms,
                        ..MeasuredApplication::default()
                    });
                    self.measured.last_mut().expect("the row was appended")
                }
                None => continue,
            };
            measured.fold(interval, captured_at_ms);
        }
        self.updated_at_ms = self.updated_at_ms.max(captured_at_ms);
        true
    }

    /// Ingests an admitted report against a clear cutoff (`received_at_ms` bounds the reporter
    /// clock); straddling site aggregates cannot be split, so only individually dated stalls are
    /// retained.
    fn ingest_since(
        &mut self,
        mut report: StallReport,
        received_at_ms: u64,
        run_id: Option<&str>,
        cutoff: u64,
    ) -> bool {
        if !report_is_current(&report, received_at_ms) {
            return false;
        }
        if cutoff == 0 {
            return self.ingest(report, received_at_ms, run_id);
        }
        report.frames.retain(|batch| batch.first_at_ms >= cutoff);
        report.findings = report
            .findings
            .into_iter()
            .filter_map(|mut batch| {
                let covered = |first, last, count| {
                    let prior = self.findings.iter().find(|finding| {
                        finding.component == report.component && finding.site == batch.site
                    });
                    let incoming = report
                        .frames
                        .iter()
                        .find(|frames| frames.site == batch.site);
                    let first_known = prior
                        .map(|finding| finding.first_frame_at_ms)
                        .into_iter()
                        .chain(incoming.map(|frames| frames.first_at_ms))
                        .min();
                    let last_known = prior
                        .map(|finding| finding.last_frame_at_ms)
                        .into_iter()
                        .chain(incoming.map(|frames| frames.last_at_ms))
                        .max();
                    let unreported = prior
                        .map_or(0, |finding| {
                            finding
                                .total_occurrences
                                .saturating_sub(finding.contextual_occurrences)
                        })
                        .saturating_add(incoming.map_or(0, |frames| frames.missed_frames));
                    first_known.is_some_and(|known| first >= known)
                        && last_known.is_some_and(|known| last <= known)
                        && count <= unreported
                };
                if batch.first_at_ms >= cutoff
                    && covered(batch.first_at_ms, batch.last_at_ms, batch.total_occurrences)
                {
                    return Some(batch);
                }
                // The bounded recent ring may have aged the worst frame out;
                // it is still an individually timestamped measurement.
                batch.recent.retain(|event| event.occurred_at_ms >= cutoff);
                if batch.worst.occurred_at_ms >= cutoff && !batch.recent.contains(&batch.worst) {
                    batch.recent.push(batch.worst);
                }
                batch.recent.sort_by_key(|event| {
                    (event.occurred_at_ms, event.process_id, event.frame_number)
                });
                let first = batch.recent.first()?.occurred_at_ms;
                let last = batch.recent.last()?.occurred_at_ms;
                let worst = batch
                    .recent
                    .iter()
                    .max_by_key(|event| event.elapsed_ns)?
                    .clone();
                let count = batch.recent.len() as u64;
                if !covered(first, last, count) {
                    // These are precisely the frames we know about, not the
                    // denominator or timing of the discarded minute aggregate.
                    let timing = FrameDistribution::from_occurrences(&batch.recent)?;
                    if let Some(frames) = report
                        .frames
                        .iter_mut()
                        .find(|frames| frames.site == batch.site)
                    {
                        // Delayed detail from the discarded interval can arrive
                        // beside a new interval for this same site.
                        frames.first_at_ms = frames.first_at_ms.min(first);
                        frames.last_at_ms = frames.last_at_ms.max(last);
                        frames.missed_frames = frames.missed_frames.saturating_add(count);
                        frames.timing.merge(&timing);
                    } else {
                        report.frames.push(FrameBatch {
                            site: batch.site,
                            first_at_ms: first,
                            last_at_ms: last,
                            missed_frames: count,
                            timing,
                        });
                    }
                }
                batch.first_at_ms = first;
                batch.last_at_ms = last;
                batch.total_occurrences = count;
                batch.worst = worst;
                // The separately retained worst may take the recent ring one
                // beyond its wire bound. It stays in worst and in the count.
                if batch.recent.len() > stall::MAX_RECENT_OCCURRENCES_PER_FINDING {
                    batch.recent.remove(0);
                }
                Some(batch)
            })
            .collect();
        // In particular, a completely old report adds no component summary.
        if report.frames.is_empty() && report.findings.is_empty() {
            return false;
        }
        self.ingest(report, received_at_ms, run_id)
    }

    fn ingest(&mut self, report: StallReport, received_at_ms: u64, run_id: Option<&str>) -> bool {
        if !report_is_current(&report, received_at_ms) {
            return false;
        }

        let component = match self
            .components
            .iter_mut()
            .find(|component| component.component == report.component)
        {
            Some(component) => component,
            None => {
                // Every catalog application reports, so the set is open and
                // the record bounded: the one heard from longest ago makes
                // room, as the least recently drawn finding does below.
                evict_oldest_if_full(&mut self.components, MAX_COMPONENTS, |c| {
                    c.last_report_at_ms
                });
                self.components.push(ComponentSummary {
                    component: report.component,
                    last_report_at_ms: 0,
                    reports: 0,
                    dropped_observations: 0,
                });
                self.components
                    .last_mut()
                    .expect("the component was appended")
            }
        };
        component.last_report_at_ms = received_at_ms;
        component.reports = component.reports.saturating_add(1);
        component.dropped_observations = component
            .dropped_observations
            .saturating_add(report.dropped_observations);

        for batch in report.frames {
            self.merge_frames(report.component, &report.build_id, run_id, batch);
        }
        for batch in report.findings {
            self.merge_stalls(report.component, batch);
        }
        self.updated_at_ms = received_at_ms;
        self.findings.sort_by(|left, right| {
            right
                .last_stall_at_ms
                .unwrap_or(right.last_frame_at_ms)
                .cmp(&left.last_stall_at_ms.unwrap_or(left.last_frame_at_ms))
                .then_with(|| left.component.cmp(&right.component))
                .then_with(|| left.site.cmp(&right.site))
        });
        true
    }

    fn merge_frames(
        &mut self,
        component: SeedDeskComponent,
        build_id: &str,
        run_id: Option<&str>,
        batch: FrameBatch,
    ) {
        if let Some(finding) = self
            .findings
            .iter_mut()
            .find(|finding| finding.component == component && finding.site == batch.site)
        {
            finding.first_frame_at_ms = finding.first_frame_at_ms.min(batch.first_at_ms);
            finding.last_frame_at_ms = finding.last_frame_at_ms.max(batch.last_at_ms);
            finding.total_occurrences = finding
                .total_occurrences
                .saturating_add(batch.missed_frames);
            finding.reports = finding.reports.saturating_add(1);
            finding.timing.merge(&batch.timing);
            finding.occurrences_without_context = finding
                .total_occurrences
                .saturating_sub(finding.recent.len() as u64);
            merge_partition(&mut finding.builds, MAX_BUILDS, build_id, &batch);
            if let Some(run_id) = run_id {
                merge_partition(&mut finding.runs, MAX_RUNS, run_id, &batch);
            }
            merge_minute(finding, &batch);
            return;
        }
        evict_oldest_if_full(&mut self.findings, MAX_FINDINGS, |f| f.last_frame_at_ms);
        let minute = MinuteSummary {
            minute_start_ms: minute_start(batch.last_at_ms),
            frames: batch.timing.frames,
            occurrences: batch.missed_frames,
        };
        let build = BuildSummary::new(build_id.to_owned(), &batch);
        let runs = run_id
            .map(|id| RunSummary::new(id.to_owned(), &batch))
            .into_iter()
            .collect();
        self.findings.push(Finding {
            component,
            site: batch.site,
            first_frame_at_ms: batch.first_at_ms,
            last_frame_at_ms: batch.last_at_ms,
            first_stall_at_ms: None,
            last_stall_at_ms: None,
            total_occurrences: batch.missed_frames,
            reports: 1,
            timing: batch.timing,
            contextual_occurrences: 0,
            recent: Vec::new(),
            occurrences_without_context: batch.missed_frames,
            worst: None,
            latest: None,
            builds: vec![build],
            runs,
            minutes: vec![minute],
        });
    }

    fn merge_stalls(&mut self, component: SeedDeskComponent, batch: StallBatch) {
        let Some(finding) = self
            .findings
            .iter_mut()
            .find(|finding| finding.component == component && finding.site == batch.site)
        else {
            return;
        };
        let unreported = finding
            .total_occurrences
            .saturating_sub(finding.contextual_occurrences);
        if batch.total_occurrences > unreported
            || batch.first_at_ms < finding.first_frame_at_ms
            || batch.last_at_ms > finding.last_frame_at_ms
        {
            return;
        }
        finding.first_stall_at_ms = Some(
            finding
                .first_stall_at_ms
                .map_or(batch.first_at_ms, |first| first.min(batch.first_at_ms)),
        );
        finding.last_stall_at_ms = Some(
            finding
                .last_stall_at_ms
                .map_or(batch.last_at_ms, |last| last.max(batch.last_at_ms)),
        );
        finding.contextual_occurrences = finding
            .contextual_occurrences
            .saturating_add(batch.total_occurrences);
        if finding
            .worst
            .as_ref()
            .is_none_or(|worst| batch.worst.elapsed_ns > worst.elapsed_ns)
        {
            finding.worst = Some(batch.worst);
        }
        finding.recent.extend(batch.recent);
        finding.recent.sort_by(|left, right| {
            left.occurred_at_ms
                .cmp(&right.occurred_at_ms)
                .then_with(|| left.process_id.cmp(&right.process_id))
                .then_with(|| left.frame_number.cmp(&right.frame_number))
                .then_with(|| left.elapsed_ns.cmp(&right.elapsed_ns))
        });
        while finding.recent.len() > MAX_RECENT_OCCURRENCES {
            finding.recent.remove(0);
        }
        finding.latest = finding.recent.last().cloned();
        finding.occurrences_without_context = finding
            .total_occurrences
            .saturating_sub(finding.recent.len() as u64);
    }
}

/// File one batch under the minute its last frame completed in. Reports from
/// several processes of one component interleave, so the series is kept in
/// order by where a minute belongs rather than by when it arrived.
fn merge_minute(finding: &mut Finding, batch: &FrameBatch) {
    let minute_start_ms = minute_start(batch.last_at_ms);
    match finding
        .minutes
        .binary_search_by_key(&minute_start_ms, |minute| minute.minute_start_ms)
    {
        Ok(index) => {
            let minute = &mut finding.minutes[index];
            minute.frames = minute.frames.saturating_add(batch.timing.frames);
            minute.occurrences = minute.occurrences.saturating_add(batch.missed_frames);
        }
        Err(index) => {
            finding.minutes.insert(
                index,
                MinuteSummary {
                    minute_start_ms,
                    frames: batch.timing.frames,
                    occurrences: batch.missed_frames,
                },
            );
            while finding.minutes.len() > MAX_MINUTES {
                finding.minutes.remove(0);
            }
        }
    }
}

fn minute_start(at_ms: u64) -> u64 {
    at_ms - at_ms % MINUTE_MS
}

fn valid_run_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_RUN_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn session_run_id() -> Option<String> {
    std::env::var(RUN_ID_ENV)
        .ok()
        .filter(|value| valid_run_id(value))
}

#[cfg(test)]
pub fn calculator() -> SeedDeskComponent {
    SeedDeskComponent::from_id("calculator").expect("a catalog identifier")
}

#[cfg(test)]
pub fn stopwatch() -> SeedDeskComponent {
    SeedDeskComponent::from_id("stopwatch").expect("a catalog identifier")
}

#[cfg(test)]
impl Finding {
    pub fn missed_by(process_id: u32, occurred_at_ms: u64) -> Self {
        let frame = FrameOccurrence {
            occurred_at_ms,
            frame_number: 7,
            process_id,
            trigger: stall::FrameTrigger::Update,
            view: stall::FrameView::Primary,
            change: stall::FrameChange::First,
            elapsed_ns: 40_000_000,
            cpu_ns: Some(36_000_000),
            budget_ns: 16_666_666,
            refresh_millihertz: 60_000,
            logical_width: 800,
            logical_height: 600,
            scale_percent: 100,
            stages: Vec::new(),
        };
        Self {
            last_stall_at_ms: Some(occurred_at_ms),
            worst: Some(frame),
            ..Self::missed_once()
        }
    }

    #[cfg(test)]
    pub fn missed_once() -> Self {
        let mut latency_buckets = vec![0; stall::LATENCY_BUCKETS];
        latency_buckets[40] = 10;
        let timing = FrameDistribution {
            frames: 10,
            total_elapsed_ns: 100_000_000,
            min_elapsed_ns: 5_000_000,
            max_elapsed_ns: 30_000_000,
            cpu_ns: 80_000_000,
            cpu_elapsed_ns: 100_000_000,
            cpu_frames: 10,
            latency_buckets,
            stages: Vec::new(),
        };
        Self {
            component: calculator(),
            site: FrameSite::WindowFrame,
            first_frame_at_ms: 1_000,
            last_frame_at_ms: 2_000,
            first_stall_at_ms: None,
            last_stall_at_ms: None,
            total_occurrences: 1,
            reports: 1,
            timing: timing.clone(),
            contextual_occurrences: 0,
            recent: Vec::new(),
            occurrences_without_context: 1,
            worst: None,
            latest: None,
            builds: vec![BuildSummary {
                build_id: "0123456789abcdef0123456789abcdef01234567".to_owned(),
                occurrences: 1,
                first_at_ms: 1_000,
                last_at_ms: 2_000,
                timing,
            }],
            runs: Vec::new(),
            minutes: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum RequestKind {
    /// Discard every finding, every zero-miss denominator, and every component
    /// summary, so the record starts again from the next report.
    ClearFrameStalls,
}

/// One request from a Task Manager window, on the same authenticated socket
/// the components report over. It carries no evidence and no user content.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct Request {
    schema: u32,
    request: RequestKind,
    process_id: u32,
    sent_at_ms: u64,
}

impl Request {
    fn plausible(&self) -> bool {
        self.schema == stall::SCHEMA && self.process_id > 0 && self.sent_at_ms > 0
    }
}

/// The receiver's answer to a request, written back on the same connection.
/// A receiver from before requests existed writes nothing and closes, which is
/// how a window tells the two apart.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    schema: u32,
    cleared: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    kept: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClearOutcome {
    Kept,
    NotPublished,
    Published,
}

impl ClearOutcome {
    fn answer(self) -> Answer {
        Answer {
            schema: stall::SCHEMA,
            cleared: self == Self::Published,
            kept: self == Self::Kept,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Message {
    Report(StallReport),
    Request(Request),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clearing {
    Cleared,
    /// The receiver discarded the record but could not publish the empty
    /// document; the next report it publishes starts from nothing.
    NotRewritten,
    /// The receiver closed the connection without answering: it is a Task
    /// Manager from before the record could be cleared.
    Unanswered,
}

/// Blocking IPC to ask the receiver to clear the record; call off the UI event thread. Error
/// strings are user-facing messages shown directly by the window.
pub fn request_clear() -> Result<Clearing, String> {
    let address = stall::socket_address()
        .map_err(|_| "this session has no background measurement to ask".to_owned())?;
    request_clear_at(&address)
}

fn request_clear_at(address: &SocketAddr) -> Result<Clearing, String> {
    request_clear_with(address, now_millis(), REQUEST_TIMEOUT, |_| {})
}

fn request_clear_with(
    address: &SocketAddr,
    sent_at_ms: u64,
    timeout: Duration,
    sent: impl FnOnce(&UnixStream),
) -> Result<Clearing, String> {
    let request = Request {
        schema: stall::SCHEMA,
        request: RequestKind::ClearFrameStalls,
        process_id: std::process::id(),
        sent_at_ms,
    };
    let bytes =
        serde_json::to_vec(&request).map_err(|_| "the request could not be written".to_owned())?;
    // A receiver running as another account is no receiver of this session's.
    let mut stream = stall::connect(address)
        .map_err(|_| "the background measurement is not receiving".to_owned())?;
    stream
        .set_write_timeout(Some(timeout))
        .and_then(|()| stream.set_read_timeout(Some(timeout)))
        .and_then(|()| stream.write_all(&bytes))
        .and_then(|()| stream.shutdown(std::net::Shutdown::Write))
        .map_err(|_| "the background measurement stopped listening".to_owned())?;
    sent(&stream);
    let mut answer = Vec::new();
    (&stream)
        .take(MAX_ANSWER_BYTES)
        .read_to_end(&mut answer)
        .map_err(|_| "the background measurement did not answer".to_owned())?;
    if answer.is_empty() {
        return Ok(Clearing::Unanswered);
    }
    let answer = serde_json::from_slice::<Answer>(&answer)
        .ok()
        .filter(|answer| answer.schema == stall::SCHEMA)
        .ok_or_else(|| {
            "the background measurement answered something this window does not understand"
                .to_owned()
        })?;
    if answer.kept {
        return Err(
            "the background measurement could not save the clear, so nothing was cleared"
                .to_owned(),
        );
    }
    Ok(if answer.cleared {
        Clearing::Cleared
    } else {
        Clearing::NotRewritten
    })
}

pub struct Record {
    directory: Option<PathBuf>,
    stamp: Option<FileStamp>,
    missing: bool,
}

impl Record {
    #[must_use]
    pub fn new() -> Self {
        Self {
            directory: crate::record::state_directory(),
            stamp: None,
            missing: false,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub const fn unmeasured() -> Self {
        Self {
            directory: None,
            stamp: None,
            missing: true,
        }
    }

    /// Read a replacement only when the manager atomically published a new
    /// document. Records that have not missed a frame stay persisted but do
    /// not become rows on the Frame stalls page.
    pub fn read(&mut self) -> Option<Vec<Row>> {
        let Some(directory) = &self.directory else {
            return None;
        };
        let Some(stamp) = file_stamp(directory) else {
            let changed = self.stamp.take().is_some() || !self.missing;
            self.missing = true;
            return changed.then(Vec::new);
        };
        if self.stamp == Some(stamp) {
            return None;
        }
        self.stamp = Some(stamp);
        self.missing = false;
        Some(read_document(directory).map_or_else(Vec::new, rows_of))
    }
}

/// The rows of one document: the latest stall first, whoever measured it, and
/// the undated ones last.
fn rows_of(document: Document) -> Vec<Row> {
    let mut rows: Vec<Row> = document
        .findings
        .into_iter()
        .filter(|finding| finding.total_occurrences > 0)
        .map(Row::from)
        .chain(
            document
                .measured
                .into_iter()
                .filter(MeasuredApplication::stalled)
                .map(Row::Measured),
        )
        .collect();
    rows.sort_by_key(|row| (Reverse(row.last_stall_at_ms()), row.key()));
    rows
}

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    /// What a component measured about its own frames and reported. Boxed
    /// because it carries every retained context and is many times the size
    /// of the other kind.
    Reported(Box<Finding>),
    Measured(MeasuredApplication),
}

/// What a row is about, whatever its figures are by now. Every document holds
/// at most one row of each.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RowKey {
    Reported(SeedDeskComponent, FrameSite),
    Measured(String),
}

impl Row {
    #[must_use]
    pub fn key(&self) -> RowKey {
        match self {
            Self::Reported(finding) => RowKey::Reported(finding.component, finding.site),
            Self::Measured(measured) => RowKey::Measured(measured.application.clone()),
        }
    }

    #[must_use]
    pub fn last_stall_at_ms(&self) -> Option<u64> {
        match self {
            Self::Reported(finding) => finding.last_stall_at_ms,
            Self::Measured(measured) => measured.last_stall_at_ms,
        }
    }

    /// The process that drew the worst frame, and when in Unix seconds. An
    /// application SeedDesk measured from outside names no process.
    #[must_use]
    pub fn process(&self) -> Option<(i32, i64)> {
        let Self::Reported(finding) = self else {
            return None;
        };
        let worst = finding.worst.as_ref()?;
        Some((
            i32::try_from(worst.process_id).ok()?,
            i64::try_from(worst.occurred_at_ms / 1_000).ok()?,
        ))
    }
}

impl From<Finding> for Row {
    fn from(finding: Finding) -> Self {
        Self::Reported(Box::new(finding))
    }
}

impl From<MeasuredApplication> for Row {
    fn from(measured: MeasuredApplication) -> Self {
        Self::Measured(measured)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    device: u64,
    inode: u64,
    length: u64,
    modified_seconds: i64,
    modified_nanoseconds: i64,
}

fn file_stamp(directory: &Path) -> Option<FileStamp> {
    path_stamp(&directory.join(FILE))
}

fn path_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = fs::metadata(path).ok()?;
    Some(FileStamp {
        device: metadata.dev(),
        inode: metadata.ino(),
        length: metadata.len(),
        modified_seconds: metadata.mtime(),
        modified_nanoseconds: metadata.mtime_nsec(),
    })
}

impl Default for Record {
    fn default() -> Self {
        Self::new()
    }
}

/// The background half's authenticated receiver and single-writer analyzer.
pub struct Service {
    directory: PathBuf,
    listener: UnixListener,
    uid: u32,
    admissions: ReportAdmissions,
    document: Document,
    /// The session every admitted report is filed under, or nothing when this
    /// receiver was not started by SeedDesk.
    run_id: Option<String>,
    broker_snapshot: Option<PathBuf>,
    broker_stamp: Option<FileStamp>,
    cleared_at_ms: u64,
}

impl Service {
    pub fn new(directory: PathBuf) -> Result<Self, String> {
        let listener = stall::listen()
            .map_err(|error| format!("cannot listen for frame diagnostics: {error}"))?;
        Self::serving(
            directory,
            listener,
            session_run_id(),
            broker_snapshot_path(std::env::var_os("SEEDDESK_PERFORMANCE").as_deref()),
        )
    }

    #[cfg(test)]
    fn at(
        directory: PathBuf,
        address: &SocketAddr,
        run_id: Option<String>,
        broker_snapshot: Option<PathBuf>,
    ) -> Result<Self, String> {
        let listener = UnixListener::bind_addr(address)
            .map_err(|error| format!("cannot listen for frame diagnostics: {error}"))?;
        Self::serving(directory, listener, run_id, broker_snapshot)
    }

    fn serving(
        directory: PathBuf,
        listener: UnixListener,
        run_id: Option<String>,
        broker_snapshot: Option<PathBuf>,
    ) -> Result<Self, String> {
        listener.set_nonblocking(true).map_err(|error| {
            format!("cannot make the frame-diagnostics receiver nonblocking: {error}")
        })?;
        let uid = fs::metadata("/proc/self")
            .map_err(|error| format!("cannot identify the frame-diagnostics receiver: {error}"))?
            .uid();
        let cleared_at_ms = saved::Document::<ClearMoment>::in_directory(&directory, CLEAR_FILE)
            .load()
            .map_err(|error| format!("Cannot read the frame-stall Clear record: {error}"))?
            .unwrap_or_default()
            .at_ms;
        let mut document = read_document(&directory).unwrap_or_default();
        document.discard_before(cleared_at_ms);
        if cleared_at_ms > 0 {
            write_document(&directory, &document).map_err(|error| {
                format!("Cannot publish the cleared frame-stall record: {error}")
            })?;
        }
        if broker_snapshot.is_none() {
            eprintln!("Broker frame measurements are unavailable: SeedDesk did not supply an absolute performance directory.");
        }
        Ok(Self {
            directory,
            listener,
            uid,
            admissions: ReportAdmissions::default(),
            document,
            run_id,
            broker_snapshot,
            broker_stamp: None,
            cleared_at_ms,
        })
    }

    /// Drain a bounded number of already-connected reporters without ever
    /// waiting for a connection. A peer which connects but does not finish its
    /// bounded write gets only the short per-connection deadline.
    pub fn poll(&mut self) {
        self.fold_broker_snapshot();
        self.poll_at(now_millis());
    }

    /// Folds in SeedDesk's ~1/min atomically-replaced snapshot once per change (normally a single
    /// stat); no-ops outside a SeedDesk session (`run_id` is None).
    fn fold_broker_snapshot(&mut self) {
        let Some(run_id) = self.run_id.clone() else {
            return;
        };
        let Some(broker_snapshot) = self.broker_snapshot.as_deref() else {
            return;
        };
        let stamp = path_stamp(broker_snapshot);
        if stamp.is_none() || stamp == self.broker_stamp {
            return;
        }
        // SeedDesk's snapshot rather than a document of this app's, read with
        // the same bound. One that could not be read is looked at again.
        let Some(snapshot) = saved::read_bounded(broker_snapshot, MAX_FILE_BYTES)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<BrokerSnapshot>(&bytes).ok())
        else {
            return;
        };
        self.broker_stamp = stamp;
        if self
            .document
            .fold_measured(&snapshot, &run_id, self.cleared_at_ms)
        {
            let _ = write_document(&self.directory, &self.document);
        }
    }

    fn poll_at(&mut self, received_at_ms: u64) {
        for _ in 0..MAX_CONNECTIONS_PER_POLL {
            let (stream, _) = match self.listener.accept() {
                Ok(connection) => connection,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return,
                Err(_) => return,
            };
            let Some((message, stream)) = self.read_authenticated(stream) else {
                continue;
            };
            match message {
                Message::Report(report) => {
                    if !report_is_current(&report, received_at_ms)
                        || !self.admissions.admit(
                            report.component,
                            report.process_id,
                            received_at_ms,
                            report.closing,
                        )
                    {
                        continue;
                    }
                    if self.document.ingest_since(
                        report,
                        received_at_ms,
                        self.run_id.as_deref(),
                        self.cleared_at_ms,
                    ) {
                        let _ = write_document(&self.directory, &self.document);
                    }
                }
                Message::Request(request) => {
                    if !request_is_current(&request, received_at_ms) {
                        continue;
                    }
                    let cleared = match request.request {
                        RequestKind::ClearFrameStalls => self.clear(received_at_ms),
                    };
                    // The answer is what tells the window its request was
                    // understood. A window that has gone away since it asked
                    // is no reason for the record to be any different.
                    let _ = answer(stream, cleared);
                }
            }
        }
    }

    /// Save cutoff before publishing empty doc so a crash before rewrite still drops cleared data.
    fn clear(&mut self, received_at_ms: u64) -> ClearOutcome {
        let cutoff = received_at_ms.max(self.cleared_at_ms);
        let Ok(bytes) = saved::to_bytes(&ClearMoment { at_ms: cutoff }) else {
            return ClearOutcome::Kept;
        };
        if saved::write_whole(
            &self.directory.join(CLEAR_FILE),
            &bytes,
            ClearMoment::FORMAT,
        )
        .is_err()
        {
            return ClearOutcome::Kept;
        }
        self.cleared_at_ms = cutoff;
        self.document = Document {
            updated_at_ms: received_at_ms,
            // Preserve measured_through so the already-published snapshot on disk is not re-folded.
            measured_through: self.document.measured_through.take(),
            ..Document::default()
        };
        if write_document(&self.directory, &self.document).is_ok() {
            ClearOutcome::Published
        } else {
            ClearOutcome::NotPublished
        }
    }

    pub fn wait(&self, timeout: Duration) -> bool {
        self.wait_using(timeout, |watched, deadline| {
            rustix::event::poll(watched, Some(deadline))
        })
    }

    fn wait_using(
        &self,
        timeout: Duration,
        poll: impl FnOnce(&mut [PollFd<'_>], &Timespec) -> rustix::io::Result<usize>,
    ) -> bool {
        let mut watched = [PollFd::new(&self.listener, PollFlags::IN)];
        let deadline = Timespec {
            tv_sec: timeout.as_secs().try_into().unwrap_or(i64::MAX),
            tv_nsec: timeout.subsec_nanos().into(),
        };
        match poll(&mut watched, &deadline) {
            Ok(ready) => ready > 0,
            // A signal cut the wait short; the caller measures what is left.
            Err(Errno::INTR) => false,
            // A listener that cannot be waited on is slept past instead, so a
            // fault here costs the receiver its promptness and not its cadence.
            Err(_) => {
                #[allow(clippy::disallowed_methods)]
                // sleep: exempt a listener the kernel refused to poll offers no
                // event at all, and asking again at once would spin
                std::thread::sleep(timeout);
                false
            }
        }
    }

    fn read_authenticated(&self, stream: UnixStream) -> Option<(Message, UnixStream)> {
        let credentials = socket_peercred(&stream).ok()?;
        if credentials.uid.as_raw() != self.uid {
            return None;
        }
        let deadline = Instant::now() + READ_TIMEOUT;
        let bytes = read_message(&mut &stream, deadline, Instant::now)?;
        let message: Message = serde_json::from_slice(&bytes).ok()?;
        let peer_pid = u32::try_from(credentials.pid.as_raw_pid()).ok()?;
        let authentic = match &message {
            Message::Report(report) => report.process_id == peer_pid && report.plausible(),
            Message::Request(request) => request.process_id == peer_pid && request.plausible(),
        };
        authentic.then_some((message, stream))
    }
}

trait TimedRead: Read {
    fn set_read_timeout(&mut self, timeout: Duration) -> io::Result<()>;
}

impl TimedRead for &UnixStream {
    fn set_read_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        UnixStream::set_read_timeout(self, Some(timeout))
    }
}

/// Reads one complete message, returning None if empty, larger than `MAX_REPORT_BYTES`, errored, or
/// unfinished by `deadline`; each read gets only the remaining deadline so trickle senders cannot
/// stall the receiver.
fn read_message(
    reader: &mut impl TimedRead,
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        let remaining = deadline.saturating_duration_since(now());
        if remaining.is_zero() {
            return None;
        }
        reader.set_read_timeout(remaining).ok()?;
        // One byte past the bound is enough to know a message is too large.
        let room = (MAX_REPORT_BYTES + 1 - bytes.len()).min(chunk.len());
        match reader.read(&mut chunk[..room]) {
            Ok(0) => break,
            Ok(read) => bytes.extend_from_slice(&chunk[..read]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
        if bytes.len() > MAX_REPORT_BYTES {
            return None;
        }
    }
    (!bytes.is_empty()).then_some(bytes)
}

fn answer(mut stream: UnixStream, cleared: ClearOutcome) -> io::Result<()> {
    let bytes = serde_json::to_vec(&cleared.answer())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    stream.set_write_timeout(Some(READ_TIMEOUT))?;
    stream.write_all(&bytes)
}

fn report_is_current(report: &StallReport, received_at_ms: u64) -> bool {
    report.plausible() && sent_recently(report.sent_at_ms, received_at_ms)
}

fn request_is_current(request: &Request, received_at_ms: u64) -> bool {
    request.plausible() && sent_recently(request.sent_at_ms, received_at_ms)
}

/// A clock a little ahead of the receiver's is a clock; one minutes behind is
/// a message that waited somewhere it should not have.
fn sent_recently(sent_at_ms: u64, received_at_ms: u64) -> bool {
    sent_at_ms <= received_at_ms.saturating_add(5_000)
        && received_at_ms <= sent_at_ms.saturating_add(5 * 60_000)
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

fn read_document(directory: &Path) -> Option<Document> {
    saved::Document::<Document>::in_directory(directory, FILE)
        .load()
        .ok()
        .flatten()
        .filter(Document::plausible)
}

fn write_document(directory: &Path, document: &Document) -> io::Result<()> {
    if !document.plausible() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the frame-diagnostics document was internally inconsistent",
        ));
    }
    let bytes = saved::to_bytes(document)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the bounded frame-diagnostics document exceeded its limit",
        ));
    }
    saved::write_whole(&directory.join(FILE), &bytes, Document::FORMAT)
        .map_err(|unwritable| io::Error::other(unwritable.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_app_ui::stall::{
        FrameChange, FrameStage, FrameStageSummary, FrameStageTiming, FrameTrigger, FrameView,
        LATENCY_BUCKETS,
    };
    use std::os::linux::net::SocketAddrExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SOCKET_SEQUENCE: AtomicU64 = AtomicU64::new(0);
    const BUILD: &str = "0123456789abcdef0123456789abcdef01234567";
    const RUN: &str = "6f1d2c3b-4a59-4e6f-8d7c-1b2a3c4d5e6f";
    const EARLIER_RUN: &str = "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d";
    const OTHER_RUN: &str = "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d";

    fn run<'a>(finding: &'a Finding, run_id: &str) -> Option<&'a RunSummary> {
        finding.runs.iter().find(|run| run.run_id == run_id)
    }

    fn occurrence(at: u64, frame_number: u64, elapsed_us: u64) -> FrameOccurrence {
        FrameOccurrence {
            occurred_at_ms: at,
            frame_number,
            process_id: std::process::id(),
            trigger: FrameTrigger::Update,
            view: FrameView::Primary,
            change: if frame_number == 1 {
                FrameChange::First
            } else {
                FrameChange::Steady
            },
            elapsed_ns: elapsed_us.saturating_mul(1_000),
            cpu_ns: Some(elapsed_us.saturating_sub(2_000).saturating_mul(1_000)),
            budget_ns: 16_666_666,
            refresh_millihertz: 60_000,
            logical_width: 800,
            logical_height: 600,
            scale_percent: 100,
            stages: vec![FrameStageTiming {
                stage: FrameStage::Raster,
                elapsed_ns: elapsed_us.saturating_sub(3_000).saturating_mul(1_000),
            }],
        }
    }

    fn timing(frames: u64, max_us: u64) -> FrameDistribution {
        let mut buckets = vec![0; LATENCY_BUCKETS];
        buckets[40] = frames;
        FrameDistribution {
            frames,
            total_elapsed_ns: frames.saturating_mul(max_us).saturating_mul(1_000),
            min_elapsed_ns: max_us.saturating_mul(1_000),
            max_elapsed_ns: max_us.saturating_mul(1_000),
            cpu_ns: frames
                .saturating_mul(max_us.saturating_sub(2_000))
                .saturating_mul(1_000),
            cpu_elapsed_ns: frames.saturating_mul(max_us).saturating_mul(1_000),
            cpu_frames: frames,
            latency_buckets: buckets,
            stages: vec![FrameStageSummary {
                stage: FrameStage::Raster,
                frames,
                total_ns: frames
                    .saturating_mul(max_us.saturating_sub(3_000))
                    .saturating_mul(1_000),
                max_ns: max_us.saturating_sub(3_000).saturating_mul(1_000),
            }],
        }
    }

    fn report(
        component: SeedDeskComponent,
        at: u64,
        site: FrameSite,
        frames: u64,
        times: &[u64],
    ) -> StallReport {
        let recent = times
            .iter()
            .enumerate()
            .map(|(index, time)| occurrence(*time, u64::try_from(index).unwrap_or(0) + 1, 20_000))
            .collect::<Vec<_>>();
        let findings = if recent.is_empty() {
            Vec::new()
        } else {
            vec![StallBatch {
                site,
                first_at_ms: *times.first().expect("a first fixture time"),
                last_at_ms: *times.last().expect("a last fixture time"),
                total_occurrences: times.len() as u64,
                worst: recent[0].clone(),
                recent,
            }]
        };
        StallReport {
            schema: stall::SCHEMA,
            component,
            build_id: BUILD.to_owned(),
            process_id: std::process::id(),
            sent_at_ms: at,
            dropped_observations: 0,
            closing: false,
            frames: vec![FrameBatch {
                site,
                first_at_ms: at.saturating_sub(1_000),
                last_at_ms: at,
                missed_frames: times.len() as u64,
                timing: timing(frames, 20_000),
            }],
            findings,
        }
    }

    fn address() -> SocketAddr {
        // Test sandboxes share a netns (abstract sockets), so PIDs collide across runs; RandomState
        // differentiates them.
        static RUN: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let run = RUN.get_or_init(|| {
            use std::hash::{BuildHasher, Hasher};
            std::hash::RandomState::new().build_hasher().finish()
        });
        let sequence = SOCKET_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        SocketAddr::from_abstract_name(
            format!("seeddesk.task-manager.stall-fixture.{run:016x}.{sequence}").as_bytes(),
        )
        .expect("a fixture socket address")
    }

    const FIXTURE_WAIT: Duration = Duration::from_secs(90);

    struct Pending<T> {
        request: Option<std::thread::JoinHandle<T>>,
        sent: std::sync::mpsc::Receiver<UnixStream>,
        cancellation: Option<UnixStream>,
    }

    impl<T> Drop for Pending<T> {
        fn drop(&mut self) {
            if let Some(request) = self.request.take() {
                let connection = self
                    .cancellation
                    .take()
                    .or_else(|| self.sent.recv_timeout(FIXTURE_WAIT).ok());
                if let Some(connection) = connection {
                    let _ = connection.shutdown(std::net::Shutdown::Both);
                }
                let _ = request.join();
            }
        }
    }

    fn answered<T: Send + 'static>(
        service: &mut Service,
        received_at_ms: u64,
        mut pending: Pending<T>,
    ) -> T {
        // A protocol test starts receiving only after its complete request is
        // queued. The production receiver's short incomplete-write deadline
        // must not time how soon a fixture thread gets CPU after connect().
        pending.cancellation = Some(
            pending
                .sent
                .recv_timeout(FIXTURE_WAIT)
                .expect("the complete fixture request"),
        );
        service.poll_at(received_at_ms);
        pending
            .request
            .take()
            .unwrap()
            .join()
            .expect("the window's request")
    }

    fn exchange(address: &SocketAddr, bytes: Vec<u8>) -> Pending<Vec<u8>> {
        let address = address.clone();
        let (sent, ready) = std::sync::mpsc::channel();
        let request = std::thread::spawn(move || {
            let mut stream =
                UnixStream::connect_addr(&address).expect("connect the fixture window");
            stream
                .set_read_timeout(Some(FIXTURE_WAIT))
                .expect("a read timeout");
            stream.write_all(&bytes).expect("write the fixture request");
            stream
                .shutdown(std::net::Shutdown::Write)
                .expect("finish the fixture request");
            sent.send(stream.try_clone().expect("a cancellation handle"))
                .expect("the receiver waits for the request");
            let mut answer = Vec::new();
            stream.read_to_end(&mut answer).expect("read the answer");
            answer
        });
        Pending {
            request: Some(request),
            sent: ready,
            cancellation: None,
        }
    }

    fn send(address: &SocketAddr, report: &StallReport) {
        let mut stream = UnixStream::connect_addr(address).expect("connect the fixture reporter");
        stream
            .write_all(&serde_json::to_vec(report).expect("serialize the fixture report"))
            .expect("write the fixture report");
        stream
            .shutdown(std::net::Shutdown::Write)
            .expect("finish the fixture report");
    }

    #[track_caller]
    fn service_at(
        name: &str,
        run_id: Option<&str>,
    ) -> (
        seeddesk_app_storage::test_support::Directory,
        SocketAddr,
        Service,
    ) {
        let scratch = seeddesk_app_storage::test_support::Directory::new(name);
        let address = address();
        let service = Service::at(
            scratch.path.as_path().to_owned(),
            &address,
            run_id.map(str::to_owned),
            None,
        )
        .expect("the service");
        (scratch, address, service)
    }

    fn frontend(scratch: &seeddesk_app_storage::test_support::Directory) -> Record {
        Record {
            directory: Some(scratch.path.as_path().to_owned()),
            stamp: None,
            missing: false,
        }
    }

    fn clear_request(address: &SocketAddr, at: u64) -> Pending<Result<Clearing, String>> {
        let (sent, ready) = std::sync::mpsc::channel();
        let address = address.clone();
        let request = std::thread::spawn(move || {
            request_clear_with(&address, at, FIXTURE_WAIT, |stream| {
                sent.send(stream.try_clone().unwrap()).unwrap()
            })
        });
        Pending {
            request: Some(request),
            sent: ready,
            cancellation: None,
        }
    }

    #[test]
    fn deterministic_fixture_crosses_the_real_manager_pipeline() {
        let (scratch, address, mut service) = service_at("stall-pipeline", Some(RUN));
        // A fixed time (`2026-01-01 12:00:00 UTC`), never the machine's: the
        // service receives each report at the time `poll_at` names.
        let base = 1_767_268_800_000_u64;

        send(
            &address,
            &report(
                calculator(),
                base,
                FrameSite::WindowFrame,
                100,
                &[base - 10],
            ),
        );
        service.poll_at(base);
        send(
            &address,
            &report(
                calculator(),
                base + 60_000,
                FrameSite::WindowFrame,
                200,
                &[base + 59_980],
            ),
        );
        send(
            &address,
            &report(
                SeedDeskComponent::Desktop,
                base + 60_000,
                FrameSite::ShellUpdate,
                50,
                &[base + 59_981],
            ),
        );
        service.poll_at(base + 60_000);

        let mut frontend = frontend(&scratch);
        let findings = reported(frontend.read().expect("a newly published document"));
        assert_eq!(findings.len(), 2);
        let finding = findings
            .iter()
            .find(|finding| finding.component == calculator())
            .expect("the native-app finding");
        assert_eq!(finding.total_occurrences, 2);
        assert_eq!(finding.timing.frames, 300);
        assert_eq!(finding.contextual_occurrences, 2);
        assert_eq!(finding.reports, 2);
        assert_eq!(finding.builds[0].timing.frames, 300);
        assert_eq!(
            finding.worst.as_ref().and_then(|event| event.cpu_ns),
            Some(18_000_000)
        );
        let session = run(finding, RUN).expect("the session this receiver measures in");
        assert_eq!(session.timing.frames, 300);
        assert_eq!(session.occurrences, 2);
        assert_eq!(finding.minutes.len(), 2);
        assert_eq!(
            finding
                .minutes
                .iter()
                .map(|minute| minute.frames)
                .sum::<u64>(),
            300
        );
        assert!(
            frontend.read().is_none(),
            "an unchanged file is not reparsed"
        );
    }

    #[test]
    fn on_time_frames_are_persisted_as_a_denominator_but_not_shown_as_stalls() {
        let (scratch, _address, mut service) = service_at("stall-denominator", Some(RUN));
        let base = 1_700_000_000_000;
        assert!(service.document.ingest(
            report(calculator(), base, FrameSite::WindowFrame, 240, &[],),
            base,
            Some(RUN),
        ));
        write_document(scratch.path.as_path(), &service.document).expect("publish the denominator");
        assert_eq!(service.document.findings[0].timing.frames, 240);
        assert_eq!(service.document.findings[0].total_occurrences, 0);
        assert!(frontend(&scratch).read().expect("a document").is_empty());
    }

    #[test]
    fn a_miss_whose_detail_was_dropped_keeps_an_aggregate_diagnosable_row() {
        let scratch = seeddesk_app_storage::test_support::Directory::new("stall-dropped-detail");
        let base = 1_700_000_000_000;
        let mut report = report(calculator(), base, FrameSite::WindowFrame, 240, &[base - 1]);
        report.findings.clear();
        report.dropped_observations = 1;
        let mut document = Document::default();
        assert!(document.ingest(report, base, Some(RUN)));
        assert!(document.plausible());
        assert_eq!(document.findings[0].total_occurrences, 1);
        assert_eq!(document.findings[0].occurrences_without_context, 1);
        assert!(document.findings[0].worst.is_none());

        write_document(scratch.path.as_path(), &document).expect("publish aggregate evidence");
        assert_eq!(frontend(&scratch).read().expect("a document").len(), 1);
    }

    #[test]
    fn delayed_detail_cannot_claim_more_misses_than_the_denominator_recorded() {
        let base = 1_700_000_000_000;
        let mut summary = report(calculator(), base, FrameSite::WindowFrame, 10, &[base - 1]);
        summary.findings.clear();
        let mut document = Document::default();
        assert!(document.ingest(summary, base, Some(RUN)));

        let mut excess = report(
            calculator(),
            base + 60_000,
            FrameSite::WindowFrame,
            10,
            &[base - 1, base],
        );
        excess.frames.clear();
        assert!(excess.plausible());
        assert!(document.ingest(excess, base + 60_000, Some(RUN)));
        assert!(document.plausible());
        assert_eq!(document.findings[0].contextual_occurrences, 0);
        assert!(document.findings[0].worst.is_none());
    }

    #[test]
    fn the_central_manager_rates_each_authenticated_process_independently() {
        let base = 1_700_000_000_000;
        let mut admissions = ReportAdmissions::default();
        assert!(admissions.admit(calculator(), 101, base, false));
        assert!(!admissions.admit(calculator(), 101, base + 50_000, false));
        assert!(admissions.admit(calculator(), 102, base + 50_000, false));
        assert!(admissions.admit(SeedDeskComponent::Desktop, 101, base + 50_000, false));
        assert!(admissions.admit(calculator(), 101, base + 60_000, false));
    }

    #[test]
    fn a_report_read_late_is_still_a_report_sent_on_time() {
        // Guards against silent minute-data loss: a reporter discards frames once sent, so polling
        // latency on the prior read must not reject the next report at the exact interval boundary.
        let base = 1_700_000_000_000;
        let mut admissions = ReportAdmissions::default();
        assert!(admissions.admit(calculator(), 101, base, false));
        let late = u64::try_from(ADMISSION_TOLERANCE.as_millis()).expect("a bounded tolerance");
        assert!(admissions.admit(calculator(), 101, base + 60_000 - late, false));
        assert!(!admissions.admit(calculator(), 101, base + 60_000, false));
    }

    #[test]
    fn a_reporter_that_is_leaving_is_heard_once_more_inside_its_interval() {
        let base = 1_700_000_000_000;
        let mut admissions = ReportAdmissions::default();
        assert!(admissions.admit(calculator(), 101, base, false));
        assert!(!admissions.admit(calculator(), 101, base + 10_000, false));
        assert!(admissions.admit(calculator(), 101, base + 10_000, true));
        assert!(!admissions.admit(calculator(), 101, base + 10_001, true));
        assert!(!admissions.admit(calculator(), 101, base + 20_000, false));
    }

    #[test]
    fn a_process_which_never_reported_may_arrive_already_leaving() {
        let base = 1_700_000_000_000;
        let mut admissions = ReportAdmissions::default();
        assert!(admissions.admit(stopwatch(), 101, base, true));
        assert!(!admissions.admit(stopwatch(), 101, base + 1, true));
    }

    #[test]
    fn one_components_process_fanout_stays_bounded_and_reuses_stale_slots() {
        let base = 1_700_000_000_000;
        let mut admissions = ReportAdmissions::default();
        for process_id in 1..=u32::try_from(MAX_REPORTERS_PER_COMPONENT).unwrap() {
            assert!(admissions.admit(SeedDeskComponent::Mutator, process_id, base, false));
        }
        assert!(!admissions.admit(SeedDeskComponent::Mutator, 99, base + 50_000, false));
        assert!(admissions.admit(SeedDeskComponent::Mutator, 99, base + 60_000, false));
        assert_eq!(admissions.reporters.len(), MAX_REPORTERS_PER_COMPONENT);
        assert!(admissions
            .reporters
            .iter()
            .any(|reporter| reporter.process_id == 99));
    }

    #[test]
    fn only_a_catalog_identifier_enters_the_wire_schema() {
        let base = 1_700_000_000_000;
        let report = report(calculator(), base, FrameSite::WindowFrame, 10, &[base - 1]);
        let wire = serde_json::to_value(report).expect("serialize the fixture report");
        let mut catalogued = wire.clone();
        catalogued["component"] = serde_json::json!("star-chart");
        assert!(serde_json::from_value::<StallReport>(catalogued).is_ok());
        for foreign in ["Firefox — private window", "../notes", "", "Star Chart"] {
            let mut foreign_report = wire.clone();
            foreign_report["component"] = serde_json::json!(foreign);
            assert!(
                serde_json::from_value::<StallReport>(foreign_report).is_err(),
                "{foreign:?}"
            );
        }
    }

    #[test]
    fn native_clear_filters_per_site_and_rebuilds_only_retained_occurrences() {
        let mut document = Document::default();
        // Public minute summaries require a date after the epoch's first minute.
        let cutoff = 62_000;
        let mut batch = report(
            calculator(),
            62_500,
            FrameSite::WindowFrame,
            100,
            &[61_600, 62_000, 62_300],
        );
        batch.findings[0].recent[0] = occurrence(61_600, 1, 90_000);
        batch.findings[0].worst = batch.findings[0].recent[0].clone();
        let other = report(calculator(), 63_000, FrameSite::PopupFrame, 50, &[]);
        batch.frames.extend(other.frames);
        batch.sent_at_ms = 63_000;
        assert!(document.ingest_since(batch, 63_000, Some(RUN), cutoff));
        assert!(document.plausible());
        let retained = document
            .findings
            .iter()
            .find(|finding| finding.site == FrameSite::WindowFrame)
            .unwrap();
        assert_eq!(retained.timing.frames, 2);
        assert_eq!(retained.total_occurrences, 2);
        assert_eq!(retained.first_frame_at_ms, cutoff);
        assert_eq!(retained.worst.as_ref().unwrap().elapsed_ns, 20_000_000);
        assert_eq!(retained.contextual_occurrences, 2);
        assert_eq!(retained.timing.total_elapsed_ns, 40_000_000);
        assert_eq!(retained.timing.cpu_ns, 36_000_000);
        assert_eq!(retained.p99_ns(), 20_000_000);
        assert_eq!(retained.timing.stages[0].total_ns, 34_000_000);
        assert_eq!(retained.builds[0].timing.frames, 2);
        assert_eq!(retained.runs[0].timing.frames, 2);
        assert_eq!(retained.minutes[0].frames, 2);
        assert_eq!(
            document
                .findings
                .iter()
                .find(|finding| finding.site == FrameSite::PopupFrame)
                .unwrap()
                .timing
                .frames,
            50
        );
    }

    #[test]
    fn wholly_old_native_reports_add_nothing_and_new_reports_resume_after_clear() {
        let mut document = Document::default();
        assert!(!document.ingest_since(
            report(calculator(), 61_900, FrameSite::WindowFrame, 10, &[61_600]),
            62_500,
            None,
            62_000
        ));
        assert!(document.components.is_empty());
        assert_eq!(document.updated_at_ms, 0);
        // A straddling on-time aggregate has no individual misses to retain.
        assert!(!document.ingest_since(
            report(calculator(), 62_500, FrameSite::WindowFrame, 10, &[]),
            62_500,
            None,
            62_000
        ));
        assert!(document.components.is_empty());
        assert!(document.ingest_since(
            report(calculator(), 63_000, FrameSite::WindowFrame, 10, &[62_500]),
            63_000,
            None,
            62_000
        ));
        assert_eq!(document.findings[0].timing.frames, 10);
        assert!(document.plausible());
    }

    #[test]
    fn delayed_post_clear_context_uses_its_existing_denominator_once() {
        let mut document = Document::default();
        let mut aggregate = report(calculator(), 63_000, FrameSite::WindowFrame, 10, &[62_500]);
        aggregate.findings.clear();
        assert!(document.ingest_since(aggregate, 63_000, None, 62_000));
        let mut detail = report(calculator(), 63_001, FrameSite::WindowFrame, 10, &[62_500]);
        detail.frames.clear();
        assert!(document.ingest_since(detail, 63_001, None, 62_000));
        assert!(document.plausible());
        assert_eq!(document.findings[0].timing.frames, 10);
        assert_eq!(document.findings[0].total_occurrences, 1);
        assert_eq!(document.findings[0].contextual_occurrences, 1);
    }

    #[test]
    fn delayed_straddling_stalls_survive_beside_a_new_same_site_interval() {
        let mut document = Document::default();
        let mut next = report(calculator(), 64_000, FrameSite::WindowFrame, 10, &[]);
        let old_detail = report(
            calculator(),
            62_500,
            FrameSite::WindowFrame,
            10,
            &[61_600, 62_100],
        );
        next.findings = old_detail.findings;
        assert!(document.ingest_since(next, 64_000, None, 62_000));
        assert!(document.plausible());
        assert_eq!(document.findings[0].timing.frames, 11);
        assert_eq!(document.findings[0].total_occurrences, 1);
        assert_eq!(document.findings[0].contextual_occurrences, 1);
        assert_eq!(document.findings[0].recent[0].occurred_at_ms, 62_100);
    }

    #[test]
    fn post_clear_worst_outside_the_recent_ring_is_counted_once() {
        let mut document = Document::default();
        let mut batch = report(
            calculator(),
            63_000,
            FrameSite::WindowFrame,
            10,
            &[62_500, 62_700],
        );
        batch.frames[0].first_at_ms = 61_000;
        batch.frames[0].missed_frames = 3;
        batch.findings[0].first_at_ms = 61_000;
        batch.findings[0].total_occurrences = 3;
        batch.findings[0].worst = occurrence(62_100, 3, 80_000);
        assert!(document.ingest_since(batch, 63_000, None, 62_000));
        assert!(document.plausible());
        assert_eq!(document.findings[0].total_occurrences, 3);
        assert_eq!(document.findings[0].recent.len(), 3);
        assert_eq!(
            document.findings[0].worst.as_ref().unwrap().occurred_at_ms,
            62_100
        );
    }

    #[test]
    fn a_saved_clear_cutoff_survives_restart_and_an_old_publication() {
        let (scratch, _address, mut service) = service_at("stall-clear-restart", None);
        let directory = scratch.path.as_path().to_owned();
        let old = report(calculator(), 62_000, FrameSite::WindowFrame, 10, &[61_500]);
        assert!(service.document.ingest(old, 62_000, None));
        assert!(service.document.plausible());
        let stale = saved::to_bytes(&service.document).unwrap();
        assert_eq!(service.clear(62_500), ClearOutcome::Published);
        assert_eq!(
            fs::metadata(directory.join(CLEAR_FILE)).unwrap().mode() & 0o777,
            0o600
        );
        // Reproduce a crash between the durable cutoff and empty publication.
        saved::write_whole(&directory.join(FILE), &stale, Document::FORMAT).unwrap();
        assert_eq!(read_document(&directory).unwrap().findings.len(), 1);
        drop(service);
        let restarted = Service::at(directory.clone(), &address(), None, None).unwrap();
        assert_eq!(restarted.cleared_at_ms, 62_500);
        assert!(restarted.document.findings.is_empty());
        assert!(restarted.document.components.is_empty());
        assert!(
            read_document(&directory).unwrap().findings.is_empty(),
            "windows also read the sanitized publication"
        );
    }

    #[test]
    fn failure_to_persist_clear_preserves_the_record_and_answers_the_window() {
        let (scratch, address, mut service) = service_at("stall-clear-refused", None);
        let base = 62_000;
        assert!(service.document.ingest(
            report(calculator(), base, FrameSite::WindowFrame, 10, &[61_500]),
            base,
            None
        ));
        fs::create_dir(scratch.path.as_path().join(CLEAR_FILE)).unwrap();
        assert_eq!(
            answered(&mut service, 62_500, clear_request(&address, base)),
            Err(
                "the background measurement could not save the clear, so nothing was cleared"
                    .to_owned()
            )
        );
        assert_eq!(service.cleared_at_ms, 0);
        assert_eq!(service.document.findings.len(), 1);
    }

    #[test]
    fn clear_answers_preserve_the_old_wire_bytes_unless_the_record_was_kept() {
        for (outcome, cleared) in [
            (ClearOutcome::Published, true),
            (ClearOutcome::NotPublished, false),
        ] {
            let bytes = serde_json::to_string(&outcome.answer()).unwrap();
            assert_eq!(
                bytes,
                format!("{{\"schema\":{},\"cleared\":{cleared}}}", stall::SCHEMA)
            );
            let parsed: Answer = serde_json::from_str(&bytes).unwrap();
            assert!(!parsed.kept);
        }
        assert!(ClearOutcome::Kept.answer().kept);
        let (scratch, _address, mut service) = service_at("stall-clear-unpublished", None);
        assert!(service.document.ingest(
            report(calculator(), 62_000, FrameSite::WindowFrame, 10, &[61_500]),
            62_000,
            None
        ));
        fs::create_dir(scratch.path.as_path().join(FILE)).unwrap();
        assert_eq!(service.clear(62_500), ClearOutcome::NotPublished);
        assert_eq!(service.cleared_at_ms, 62_500);
        assert!(service.document.findings.is_empty());
    }

    #[test]
    fn starting_v3_leaves_the_previous_v2_history_untouched() {
        let scratch = seeddesk_app_storage::test_support::Directory::new("stall-store-generation");
        let old = b"bounded old evidence";
        seeddesk_atomic_file::write(scratch.path.as_path().join(PREVIOUS_FILE), old)
            .expect("write the old store");
        let service = Service::at(
            scratch.path.as_path().to_owned(),
            &address(),
            Some(RUN.to_owned()),
            None,
        )
        .expect("start v3");
        assert!(service.document.findings.is_empty());
        assert_eq!(
            fs::read(scratch.path.as_path().join(PREVIOUS_FILE)).expect("read the old store"),
            old
        );
        assert!(!scratch.path.as_path().join(FILE).exists());
    }

    #[test]
    fn the_declared_store_bounds_fit_the_file_bound() {
        let base = 1_700_000_000_000;
        // The longest identity the catalog admits, once per remembered
        // component, so the bound holds for the widest record possible.
        let applications = (0..MAX_COMPONENTS)
            .map(|index| {
                SeedDeskComponent::from_id(&format!(
                    "{index:0>width$}",
                    width = stall::MAX_APPLICATION_ID_BYTES
                ))
                .expect("a catalog identifier")
            })
            .collect::<Vec<_>>();
        let pairs = [SeedDeskComponent::Desktop, SeedDeskComponent::Mutator]
            .into_iter()
            .chain(applications.iter().copied())
            .flat_map(|component| {
                component
                    .sites()
                    .iter()
                    .copied()
                    .map(move |site| (component, site))
            })
            .take(MAX_FINDINGS)
            .collect::<Vec<_>>();
        assert_eq!(pairs.len(), MAX_FINDINGS);
        let findings = pairs
            .into_iter()
            .map(|(component, site)| {
                let recent = (0..MAX_RECENT_OCCURRENCES)
                    .map(|offset| occurrence(base + offset as u64, offset as u64 + 1, 20_000))
                    .collect::<Vec<_>>();
                let worst = recent.last().cloned().expect("a worst occurrence");
                let timing = timing(u64::MAX, 20_000);
                Finding {
                    component,
                    site,
                    first_frame_at_ms: base,
                    last_frame_at_ms: base + MAX_MINUTES as u64 * MINUTE_MS,
                    first_stall_at_ms: Some(base),
                    last_stall_at_ms: Some(base + MAX_RECENT_OCCURRENCES as u64 - 1),
                    total_occurrences: u64::MAX,
                    reports: u64::MAX,
                    timing: timing.clone(),
                    contextual_occurrences: u64::MAX,
                    occurrences_without_context: u64::MAX
                        .saturating_sub(MAX_RECENT_OCCURRENCES as u64),
                    latest: Some(worst.clone()),
                    worst: Some(worst),
                    recent,
                    builds: (0..MAX_BUILDS)
                        .map(|build| BuildSummary {
                            build_id: format!("{build:040x}"),
                            occurrences: u64::MAX,
                            first_at_ms: base,
                            last_at_ms: base + MAX_RECENT_OCCURRENCES as u64,
                            timing: timing.clone(),
                        })
                        .collect(),
                    runs: (0..MAX_RUNS)
                        .map(|run| RunSummary {
                            run_id: format!("run-{run:0>32}"),
                            occurrences: u64::MAX,
                            first_at_ms: base,
                            last_at_ms: base + MAX_RECENT_OCCURRENCES as u64,
                            timing: timing.clone(),
                        })
                        .collect(),
                    minutes: (0..MAX_MINUTES)
                        .map(|minute| MinuteSummary {
                            minute_start_ms: minute_start(base) + minute as u64 * MINUTE_MS,
                            frames: u64::MAX,
                            occurrences: u64::MAX,
                        })
                        .collect(),
                }
            })
            .collect::<Vec<_>>();
        let document = Document {
            updated_at_ms: base,
            components: applications
                .into_iter()
                .map(|component| ComponentSummary {
                    component,
                    last_report_at_ms: base,
                    reports: u64::MAX,
                    dropped_observations: u64::MAX,
                })
                .collect(),
            findings,
            ..Document::default()
        };
        assert!(document.plausible());
        let bytes = saved::to_bytes(&document).expect("serialize the maximum store");
        assert!(
            bytes.len() as u64 <= MAX_FILE_BYTES,
            "the maximum store is {} bytes, above its {MAX_FILE_BYTES}-byte read/write bound",
            bytes.len()
        );
    }
    #[test]
    fn sessions_and_minutes_partition_the_same_evidence() {
        let base = 1_700_000_000_000;
        let mut document = Document::default();
        for (at, frames, misses, run) in [
            (base, 100, vec![base - 10], Some(RUN)),
            (base + 60_000, 200, vec![base + 59_980], Some(RUN)),
            (base + 120_000, 50, Vec::new(), Some(OTHER_RUN)),
        ] {
            assert!(document.ingest(
                report(calculator(), at, FrameSite::WindowFrame, frames, &misses,),
                at,
                run,
            ));
        }
        assert!(document.plausible());
        let finding = &document.findings[0];
        assert_eq!(finding.timing.frames, 350);
        assert_eq!(finding.total_occurrences, 2);

        let first = run(finding, RUN).expect("the first session");
        assert_eq!(first.timing.frames, 300);
        assert_eq!(first.occurrences, 2);
        assert_eq!(first.first_at_ms, base - 1_000);
        assert_eq!(first.last_at_ms, base + 60_000);
        let second = run(finding, OTHER_RUN).expect("the second session");
        assert_eq!(second.timing.frames, 50);
        assert_eq!(second.occurrences, 0);
        assert!(run(finding, "never-measured").is_none());

        assert_eq!(
            finding
                .minutes
                .iter()
                .map(|minute| (minute.minute_start_ms, minute.frames, minute.occurrences))
                .collect::<Vec<_>>(),
            vec![
                (minute_start(base), 100, 1),
                (minute_start(base + 60_000), 200, 1),
                (minute_start(base + 120_000), 50, 0),
            ]
        );

        // A batch from another process that ended in an already filed minute
        // joins that minute rather than becoming a second entry for it.
        let mut late = report(calculator(), base + 180_000, FrameSite::WindowFrame, 7, &[]);
        late.frames[0].first_at_ms = base + 30_000;
        late.frames[0].last_at_ms = base + 40_000;
        assert!(late.plausible());
        assert!(document.ingest(late, base + 180_000, Some(RUN)));
        assert!(document.plausible());
        let finding = &document.findings[0];
        assert_eq!(finding.minutes.len(), 3);
        assert_eq!(finding.minutes[1].frames, 207);
        assert_eq!(
            run(finding, RUN).expect("the first session").timing.frames,
            307
        );
    }

    #[test]
    fn a_receiver_outside_a_session_keeps_the_series_but_stamps_no_session() {
        let base = 1_700_000_000_000;
        let mut document = Document::default();
        assert!(document.ingest(
            report(calculator(), base, FrameSite::WindowFrame, 12, &[],),
            base,
            None,
        ));
        assert!(document.ingest(
            report(calculator(), base + 60_000, FrameSite::WindowFrame, 3, &[],),
            base + 60_000,
            None,
        ));
        assert!(document.plausible());
        assert!(document.findings[0].runs.is_empty());
        assert_eq!(document.findings[0].minutes.len(), 2);
        assert!(!valid_run_id(""));
        assert!(!valid_run_id("/tmp/not-a-run"));
        assert!(valid_run_id(RUN));
    }

    #[test]
    fn a_document_written_before_sessions_were_stamped_is_still_read_whole() {
        let base = 1_700_000_000_000;
        let mut document = Document::default();
        assert!(document.ingest(
            report(calculator(), base, FrameSite::WindowFrame, 40, &[base - 1],),
            base,
            Some(RUN),
        ));
        let mut earlier = serde_json::to_value(&document).expect("serialize the document");
        for finding in earlier["findings"]
            .as_array_mut()
            .expect("the findings array")
        {
            let finding = finding.as_object_mut().expect("a finding object");
            assert!(finding.remove("runs").is_some());
            assert!(finding.remove("minutes").is_some());
        }
        earlier["schema"] = stall::SCHEMA.into();
        let earlier: Document =
            saved::from_bytes(&serde_json::to_vec(&earlier).expect("the earlier shape"))
                .expect("read the earlier shape");
        assert!(earlier.plausible());
        assert_eq!(earlier.findings[0].total_occurrences, 1);
        assert!(earlier.findings[0].runs.is_empty());
        assert!(earlier.findings[0].minutes.is_empty());
    }

    /// One snapshot as SeedDesk publishes it, with everything this record does
    /// not read left in to prove it is ignored rather than refused.
    fn broker_snapshot(run_id: &str, sequence: u64, captured: u64, late: u64, slow: u64) -> String {
        serde_json::json!({
            "schema": 8,
            "run_id": run_id,
            "sequence": sequence,
            "captured_unix_seconds": captured,
            "interval_seconds": 60.0,
            "system": {"cpu_cores": 32},
            "interval": {
                "counters": {"surface_commits": 3000},
                "application_frames": {
                    "appearance-control": {
                        "frames": 1000,
                        "measured_frames": 990,
                        "late_frames": late,
                        "work": {"count": 990, "p99_ms": 14.5 + sequence as f64, "max_ms": 41.0},
                        "worst_work_ms": 20.0 + sequence as f64,
                        "worst_period_ms": 6.944444,
                        "pacing": {"intervals": 900, "periods": 1890, "on_clock": 40},
                        "input": {
                            "slow": slow,
                            "unattributed": 1,
                            "answered": {"count": 12, "p99_ms": 90.0, "max_ms": 142.0}
                        }
                    },
                    "unregistered": {
                        "frames": 500, "measured_frames": 0, "late_frames": 0,
                        "work": {"count": 0}, "pacing": {}, "input": {"answered": {}}
                    },
                    "Not An Identifier": {"frames": 9, "measured_frames": 9, "late_frames": 9}
                }
            },
            "session": {}
        })
        .to_string()
    }

    fn reported(rows: Vec<Row>) -> Vec<Finding> {
        rows.into_iter()
            .filter_map(|row| match row {
                Row::Reported(finding) => Some(*finding),
                Row::Measured(_) => None,
            })
            .collect()
    }

    fn parsed(text: &str) -> BrokerSnapshot {
        serde_json::from_str(text).expect("a published snapshot")
    }

    /// Replace the snapshot the way SeedDesk does: a new file renamed over the
    /// old one, so the publication is a new inode even inside one timestamp.
    fn publish(path: &Path, text: &str) {
        let staged = path.with_extension("staged");
        seeddesk_atomic_file::write(&staged, text).unwrap();
        fs::rename(&staged, path).unwrap();
    }

    #[test]
    fn what_seeddesk_measured_is_folded_once_per_snapshot_of_this_session() {
        let mut document = Document::default();
        assert!(!document.fold_measured(
            &parsed(&broker_snapshot(EARLIER_RUN, 9, 900, 5, 0)),
            RUN,
            0
        ));
        assert!(document.fold_measured(&parsed(&broker_snapshot(RUN, 4, 1_000, 900, 0)), RUN, 0));
        assert!(!document.fold_measured(&parsed(&broker_snapshot(RUN, 4, 1_000, 900, 0)), RUN, 0));
        assert!(!document.fold_measured(&parsed(&broker_snapshot(RUN, 3, 940, 900, 0)), RUN, 0));
        assert!(document.fold_measured(&parsed(&broker_snapshot(RUN, 7, 1_180, 0, 2)), RUN, 0));
        assert_eq!(document.measured_snapshots_missed, 2);
        assert!(document.plausible());

        let names = document
            .measured
            .iter()
            .map(|measured| measured.application.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["appearance-control", "unregistered"]);
        let appearance = &document.measured[0];
        assert_eq!(
            (
                appearance.frames,
                appearance.measured_frames,
                appearance.late_frames
            ),
            (2_000, 1_980, 900)
        );
        assert_eq!(appearance.work_p99_ns, 21_500_000);
        assert_eq!(appearance.worst_work_ns, Some(27_000_000));
        assert_eq!(appearance.worst_period_ns, Some(6_944_444));
        assert_eq!(
            (appearance.pacing_intervals, appearance.pacing_periods),
            (1_800, 3_780)
        );
        assert_eq!(
            (
                appearance.inputs_answered,
                appearance.inputs_slow,
                appearance.inputs_unattributed
            ),
            (24, 2, 2)
        );
        assert_eq!(appearance.slowest_answer_ns, 142_000_000);
        assert_eq!(appearance.first_frame_at_ms, 1_000_000);
        assert_eq!(appearance.last_stall_at_ms, Some(1_180_000));
        assert!(appearance.stalled());
        assert!(!document.measured[1].stalled());
        assert_eq!(document.measured[1].last_stall_at_ms, None);
    }

    #[test]
    fn an_older_document_and_an_older_seeddesk_both_read_as_nothing_measured() {
        let older = serde_json::json!({
            "schema": stall::SCHEMA, "updated_at_ms": 5, "components": [], "findings": []
        });
        let mut document: Document =
            saved::from_bytes(&serde_json::to_vec(&older).expect("an older document"))
                .expect("an older document");
        assert!(document.measured.is_empty() && document.plausible());
        let predating = serde_json::json!({
            "run_id": RUN, "sequence": 1, "captured_unix_seconds": 60, "interval": {}
        });
        assert!(document.fold_measured(&parsed(&predating.to_string()), RUN, 0));
        assert!(document.measured.is_empty());
    }

    #[test]
    fn the_receiver_reads_each_publication_once_and_clearing_discards_it() {
        let scratch = seeddesk_app_storage::test_support::Directory::new("stall-measured");
        let account_performance = scratch
            .path
            .as_path()
            .join("account/.local/share/seeddesk/runtime/performance");
        fs::create_dir_all(&account_performance).unwrap();
        let mut service = Service::at(
            scratch.path.as_path().to_owned(),
            &address(),
            Some(RUN.to_owned()),
            broker_snapshot_path(Some(account_performance.as_os_str())),
        )
        .expect("the service");
        service.fold_broker_snapshot();
        assert!(service.document.measured.is_empty());

        publish(
            service.broker_snapshot.as_deref().unwrap(),
            &broker_snapshot(RUN, 1, 1_000, 900, 0),
        );
        service.fold_broker_snapshot();
        service.fold_broker_snapshot();
        assert_eq!(service.document.measured[0].frames, 1_000);

        let mut frontend = frontend(&scratch);
        let rows = frontend.read().expect("the published rows");
        assert_eq!(rows.len(), 1, "only the application that was late is a row");
        assert!(matches!(
            &rows[0],
            Row::Measured(measured) if measured.application == "appearance-control"
        ));

        // Cleared at second 1030: the interval published next began at 1000,
        // so half of it is what was just discarded, and the one after is new.
        assert_eq!(service.clear(1_030_000), ClearOutcome::Published);
        assert!(service.document.measured.is_empty());
        publish(
            service.broker_snapshot.as_deref().unwrap(),
            &broker_snapshot(RUN, 2, 1_060, 800, 0),
        );
        service.fold_broker_snapshot();
        assert!(service.document.measured.is_empty());
        publish(
            service.broker_snapshot.as_deref().unwrap(),
            &broker_snapshot(RUN, 3, 1_120, 700, 0),
        );
        service.fold_broker_snapshot();
        assert_eq!(service.document.measured[0].late_frames, 700);
        assert_eq!(service.document.measured_snapshots_missed, 0);

        let mut outside = Service::at(
            scratch.path.as_path().join("outside"),
            &address(),
            None,
            None,
        )
        .expect("the service");
        outside.broker_snapshot = service.broker_snapshot.clone();
        outside.fold_broker_snapshot();
        assert!(outside.document.measured.is_empty());
    }

    #[test]
    fn a_snapshot_that_could_not_be_read_is_read_again_once_it_can_be() {
        let (scratch, _, mut service) = service_at("stall-unreadable", Some(RUN));
        let path = scratch.path.as_path().join("broker.json");
        service.broker_snapshot = Some(path.clone());
        publish(&path, "{\"run_id\":");
        service.fold_broker_snapshot();
        assert_eq!(
            service.broker_stamp, None,
            "nothing read is nothing taken in"
        );
        publish(&path, &broker_snapshot(RUN, 1, 1_000, 900, 0));
        service.fold_broker_snapshot();
        assert_eq!(service.document.measured[0].frames, 1_000);
        assert_eq!(service.broker_stamp, path_stamp(&path));
    }

    #[test]
    fn reported_and_measured_rows_stand_together_latest_stall_first() {
        let reported = |component: SeedDeskComponent, at: Option<u64>| Finding {
            component,
            last_stall_at_ms: at,
            ..Finding::missed_once()
        };
        let measured = |application: &str, at: u64| MeasuredApplication {
            application: application.to_owned(),
            last_frame_at_ms: at,
            last_stall_at_ms: Some(at),
            ..MeasuredApplication::late_without_reporting()
        };
        let document = Document {
            findings: vec![
                reported(calculator(), None),
                reported(stopwatch(), Some(1_500)),
            ],
            measured: vec![
                measured("zeta", 61_000),
                measured("alpha", 61_000),
                measured("newest", 90_000),
            ],
            ..Document::default()
        };
        let rows = rows_of(document);
        assert_eq!(
            rows.iter().map(Row::key).collect::<Vec<_>>(),
            [
                RowKey::Measured("newest".to_owned()),
                RowKey::Measured("alpha".to_owned()),
                RowKey::Measured("zeta".to_owned()),
                RowKey::Reported(stopwatch(), FrameSite::WindowFrame),
                RowKey::Reported(calculator(), FrameSite::WindowFrame),
            ]
        );
    }

    #[test]
    fn a_window_clears_the_record_through_the_receiver_and_is_answered() {
        let (scratch, address, mut service) = service_at("stall-clear", Some(RUN));
        let base = now_millis();
        send(
            &address,
            &report(
                calculator(),
                base,
                FrameSite::WindowFrame,
                100,
                &[base - 10],
            ),
        );
        service.poll_at(base);
        let mut frontend = frontend(&scratch);
        assert_eq!(frontend.read().expect("the finding").len(), 1);

        assert_eq!(
            answered(&mut service, base + 1, clear_request(&address, base)),
            Ok(Clearing::Cleared)
        );
        assert!(service.document.findings.is_empty());
        assert!(service.document.components.is_empty());
        assert_eq!(service.document.updated_at_ms, base + 1);
        assert!(read_document(scratch.path.as_path())
            .expect("the published document")
            .findings
            .is_empty());
        assert!(
            frontend.read().expect("the emptied document").is_empty(),
            "and the window reads the empty record"
        );

        send(
            &address,
            &report(
                calculator(),
                base + 60_000,
                FrameSite::WindowFrame,
                40,
                &[base + 59_990],
            ),
        );
        service.poll_at(base + 60_000);
        let findings = reported(frontend.read().expect("the new evidence"));
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].timing.frames, 40);
        assert_eq!(findings[0].total_occurrences, 1);
        assert_eq!(findings[0].reports, 1);
    }

    #[test]
    fn a_receiver_from_before_the_button_closes_without_answering() {
        let address = address();
        let listener = UnixListener::bind_addr(&address).expect("an old receiver");
        let old = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("the request");
            let mut bytes = Vec::new();
            (&stream)
                .take(1024)
                .read_to_end(&mut bytes)
                .expect("read the request");
            drop(stream);
            bytes
        });
        assert_eq!(
            request_clear_with(&address, now_millis(), FIXTURE_WAIT, |_| {}),
            Ok(Clearing::Unanswered)
        );
        let bytes = old.join().expect("the old receiver");
        assert!(
            serde_json::from_slice::<StallReport>(&bytes).is_err(),
            "which read it as no report at all and ignored it"
        );
    }

    struct Trickle<'a> {
        bytes: &'a [u8],
        step: usize,
        spent: Duration,
        clock: &'a std::cell::Cell<Instant>,
        timeouts: Vec<Duration>,
    }

    impl Read for Trickle<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.clock.set(self.clock.get() + self.spent);
            let count = self.step.min(self.bytes.len()).min(buffer.len());
            buffer[..count].copy_from_slice(&self.bytes[..count]);
            self.bytes = &self.bytes[count..];
            Ok(count)
        }
    }

    impl TimedRead for Trickle<'_> {
        fn set_read_timeout(&mut self, timeout: Duration) -> io::Result<()> {
            self.timeouts.push(timeout);
            Ok(())
        }
    }

    #[test]
    fn a_message_trickled_a_byte_at_a_time_is_dropped_at_its_one_deadline() {
        let start = Instant::now();
        let clock = std::cell::Cell::new(start);
        let message = [b'x'; 64];
        let mut sender = Trickle {
            bytes: &message,
            step: 1,
            // Each byte arrives inside any per-read timeout of 20 ms.
            spent: Duration::from_millis(19),
            clock: &clock,
            timeouts: Vec::new(),
        };
        assert_eq!(
            read_message(&mut sender, start + READ_TIMEOUT, || clock.get()),
            None
        );
        assert_eq!(
            sender.timeouts,
            [READ_TIMEOUT, READ_TIMEOUT - Duration::from_millis(19)]
        );
        assert_eq!(sender.bytes.len(), message.len() - 2);
    }

    #[test]
    fn a_message_that_ends_before_its_deadline_is_read_whole() {
        let start = Instant::now();
        let clock = std::cell::Cell::new(start);
        let message = br#"{"whole":"message"}"#;
        let mut sender = Trickle {
            bytes: message,
            step: 4,
            spent: Duration::from_millis(1),
            clock: &clock,
            timeouts: Vec::new(),
        };
        assert_eq!(
            read_message(&mut sender, start + READ_TIMEOUT, || clock.get()).as_deref(),
            Some(&message[..])
        );
        let mut empty = Trickle {
            bytes: &[],
            ..sender
        };
        assert_eq!(
            read_message(&mut empty, start + READ_TIMEOUT * 10, || clock.get()),
            None,
            "an empty message is no message"
        );
    }

    #[test]
    fn a_message_larger_than_the_wire_bound_is_dropped_without_reading_it_all() {
        let start = Instant::now();
        let clock = std::cell::Cell::new(start);
        let message = vec![b'x'; MAX_REPORT_BYTES * 2];
        let mut sender = Trickle {
            bytes: &message,
            step: usize::MAX,
            spent: Duration::ZERO,
            clock: &clock,
            timeouts: Vec::new(),
        };
        assert_eq!(
            read_message(&mut sender, start + READ_TIMEOUT, || clock.get()),
            None
        );
        assert_eq!(sender.bytes.len(), MAX_REPORT_BYTES - 1);
    }

    #[test]
    fn a_request_nobody_receives_is_refused_rather_than_waited_for() {
        assert!(request_clear_at(&address()).is_err());
    }

    #[test]
    fn a_request_from_another_process_or_schema_clears_nothing() {
        let (_scratch, address, mut service) = service_at("stall-clear-forged", Some(RUN));
        let base = now_millis();
        send(
            &address,
            &report(
                calculator(),
                base,
                FrameSite::WindowFrame,
                100,
                &[base - 10],
            ),
        );
        service.poll_at(base);
        let genuine = Request {
            schema: stall::SCHEMA,
            request: RequestKind::ClearFrameStalls,
            process_id: std::process::id(),
            sent_at_ms: base,
        };
        let forged = [
            Request {
                process_id: std::process::id() + 1,
                ..genuine.clone()
            },
            Request {
                schema: stall::SCHEMA + 1,
                ..genuine.clone()
            },
            Request {
                sent_at_ms: base - 10 * 60_000,
                ..genuine.clone()
            },
        ];
        for request in forged {
            let exchange = exchange(
                &address,
                serde_json::to_vec(&request).expect("serialize the forged request"),
            );
            assert!(
                answered(&mut service, base + 1, exchange).is_empty(),
                "{request:?} was answered"
            );
            assert_eq!(
                service.document.findings.len(),
                1,
                "{request:?} cleared the record"
            );
        }
        let exchange = exchange(
            &address,
            serde_json::to_vec(&genuine).expect("serialize the request"),
        );
        let answer: Answer = serde_json::from_slice(&answered(&mut service, base + 1, exchange))
            .expect("the answer");
        assert_eq!(
            answer,
            Answer {
                schema: stall::SCHEMA,
                cleared: true,
                kept: false,
            }
        );
        assert!(service.document.findings.is_empty());
    }

    #[test]
    fn the_receiver_wakes_for_a_connection_and_otherwise_sleeps_out_its_wait() {
        let (_scratch, address, service) = service_at("stall-wait", None);
        assert!(
            !service.wait_using(Duration::from_millis(40), |watched, deadline| {
                assert_eq!(watched.len(), 1);
                assert_eq!(deadline.tv_sec, 0);
                assert_eq!(deadline.tv_nsec, 40_000_000);
                Ok(0)
            })
        );
        assert!(!service.wait_using(Duration::from_secs(40), |_, _| Err(Errno::INTR)));
        assert!(!service.wait(Duration::ZERO), "no connection is waiting");
        let _window = UnixStream::connect_addr(&address).expect("a connection");
        assert!(service.wait(FIXTURE_WAIT), "a connection ends the wait");
    }

    #[test]
    fn the_receiver_listens_on_a_socket_file_its_account_alone_can_reach() {
        use std::os::unix::fs::{FileTypeExt, PermissionsExt};
        let scratch = seeddesk_app_storage::test_support::Directory::new("stall-socket-file");
        let runtime = scratch.join("runtime");
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        let path = runtime.join("receiver");
        let listener = stall::listen_at(&path).expect("the receiver's socket file");
        let service = Service::serving(scratch.path.as_path().to_owned(), listener, None, None)
            .expect("the service");
        let found = fs::symlink_metadata(&path).unwrap();
        assert!(found.file_type().is_socket());
        assert_eq!(found.mode() & 0o777, 0o600);
        assert_eq!(
            stall::listen_at(&path).unwrap_err().kind(),
            io::ErrorKind::AddrInUse
        );
        let address = SocketAddr::from_pathname(&path).unwrap();
        let _window = stall::connect(&address).expect("this account's receiver");
        assert!(service.wait(FIXTURE_WAIT), "a connection ends the wait");
        drop(service);
        // The file an ended receiver left is taken over by the next one.
        assert!(fs::symlink_metadata(&path).is_ok());
        stall::listen_at(&path).expect("the next receiver");
    }
}

#[cfg(test)]
#[test]
fn performance_snapshot_location_accepts_only_supplied_absolute_directories() {
    use std::os::unix::ffi::OsStrExt;
    for directory in [
        OsStr::new("/var/lib/seeddesk/performance"),
        OsStr::new("/account/.local/share/seeddesk/runtime/performance"),
        OsStr::from_bytes(b"/account/\xff/performance"),
    ] {
        assert_eq!(
            broker_snapshot_path(Some(directory)),
            Some(Path::new(directory).join("current.json"))
        );
    }
    for directory in [None, Some(OsStr::new("")), Some(OsStr::new("relative"))] {
        assert_eq!(broker_snapshot_path(directory), None);
    }
}
