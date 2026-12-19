//! Content-free frame diagnostics (closed enums/validated IDs + numeric fields only) for desktop,
//! Mutator, and apps; the measured thread never waits on the worker or does I/O.
//! Uses `seeddesk_interaction::clock` (frozen in headless tests) and caller thread-CPU clocks,
//! depending only on `std`, `serde`, `serde_json`, and rustix (peercred/nonblocking probe).

use std::cell::Cell;
use std::io::{self, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The wire and persisted-finding generation.
pub const SCHEMA: u32 = 3;
/// Both each client worker and the central manager enforce this interval.
pub const REPORT_INTERVAL: Duration = Duration::from_secs(60);
/// Bounds window-close wait for the worker's final report so an unreachable receiver cannot hang
/// exit.
/// When no receiver listens, the local socket refuses immediately, so normal close costs only
/// serialization microseconds.
pub const CLOSING_REPORT_WAIT: Duration = Duration::from_secs(2);
/// Reports contain only bounded numeric evidence, but a component with two
/// sites may retain 64 detailed slow frames for each one.
pub const MAX_REPORT_BYTES: usize = 256 * 1024;
pub const MAX_RECENT_OCCURRENCES_PER_FINDING: usize = 64;
/// Max distinct components remembered simultaneously by a receiver; not an allowlist—the least
/// recently heard component is evicted for newcomers.
pub const MAX_COMPONENTS: usize = 64;
/// Max persisted component/site findings (apps usually draw one site, so this fits a session while
/// bounding disk state); least recently drawn record is evicted first.
pub const MAX_COMPONENT_FINDINGS: usize = 48;
/// Four sub-buckets per power of two, starting at one microsecond, cover the
/// complete bounded frame range at about 25 percent resolution.
pub const LATENCY_BUCKETS: usize = 144;

const EVENT_QUEUE: usize = 128;
/// Uses /run/user/<uid> directly instead of XDG_RUNTIME_DIR, which is private to each SeedDesk
/// launch.
const SOCKET_NAME: &str = "seeddesk-task-manager-frame-stalls-v3";
const APPLICATION_SITES: &[FrameSite] = &[FrameSite::WindowFrame, FrameSite::PopupFrame];
const DESKTOP_SITES: &[FrameSite] = &[FrameSite::ShellUpdate];
const MUTATOR_SITES: &[FrameSite] = &[FrameSite::WindowFrame, FrameSite::TrayFrame];
const MAX_FRAME_NS: u64 = 24 * 60 * 60 * 1_000_000_000;

/// Closed render sites keep reports incapable of carrying titles, paths, or
/// any other client-chosen text.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrameSite {
    WindowFrame,
    /// Reserved for native transient surfaces and deterministic fixtures.
    PopupFrame,
    /// One complete Desktop-generation update, including bars and menus.
    ShellUpdate,
    /// A SeedDesk-owned status surface drawn into a desktop bar.
    TrayFrame,
}

impl FrameSite {
    pub const ALL: [Self; 4] = [
        Self::WindowFrame,
        Self::PopupFrame,
        Self::ShellUpdate,
        Self::TrayFrame,
    ];

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::WindowFrame => "window frame",
            Self::PopupFrame => "popup frame",
            Self::ShellUpdate => "shell update",
            Self::TrayFrame => "tray frame",
        }
    }

    #[must_use]
    const fn index(self) -> usize {
        self as usize
    }
}

/// The fixed reason a component began the measured work. More detailed
/// application state is deliberately absent: it could contain user content.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrameTrigger {
    Update,
    Coalesced,
    Animation,
    Restore,
    Keyboard,
    Pointer,
    Clock,
    Window,
    Application,
    Service,
    Capture,
    Session,
    Inspection,
}

impl FrameTrigger {
    #[must_use]
    pub fn coalesce(previous: Option<Self>, next: Self) -> Self {
        match previous {
            None => next,
            Some(previous) if previous == next => previous,
            Some(_) => Self::Coalesced,
        }
    }

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Update => "update",
            Self::Coalesced => "coalesced updates",
            Self::Animation => "animation",
            Self::Restore => "restore",
            Self::Keyboard => "keyboard",
            Self::Pointer => "pointer",
            Self::Clock => "clock",
            Self::Window => "window",
            Self::Application => "application",
            Self::Service => "service",
            Self::Capture => "capture",
            Self::Session => "session",
            Self::Inspection => "inspection",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrameView {
    Primary,
    FileReview,
    VirtualMachine,
    DesktopShell,
    StatusIcon,
}

impl FrameView {
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Primary => "primary view",
            Self::FileReview => "file review",
            Self::VirtualMachine => "virtual machine",
            Self::DesktopShell => "desktop shell",
            Self::StatusIcon => "status icon",
        }
    }
}

/// How the numeric display context differs from the preceding frame at this
/// site. This is derived by the reporter, so even an otherwise generic update
/// identifies startup and resize work without caller bookkeeping.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrameChange {
    First,
    Resized,
    ScaleChanged,
    RefreshChanged,
    ResizedAndScaleChanged,
    ResizedAndRefreshChanged,
    ScaleAndRefreshChanged,
    ResizedScaleAndRefreshChanged,
    Steady,
}

impl FrameChange {
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::First => "first frame",
            Self::Resized => "resized",
            Self::ScaleChanged => "scale changed",
            Self::RefreshChanged => "refresh changed",
            Self::ResizedAndScaleChanged => "resized + scale changed",
            Self::ResizedAndRefreshChanged => "resized + refresh changed",
            Self::ScaleAndRefreshChanged => "scale + refresh changed",
            Self::ResizedScaleAndRefreshChanged => "resized + scale + refresh changed",
            Self::Steady => "steady",
        }
    }
}

/// Fixed non-overlapping spans callers may mark inside one frame.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrameStage {
    Prepare,
    Layout,
    Buffer,
    Raster,
    Copy,
    Encode,
    Send,
    Submit,
    Finalize,
}

impl FrameStage {
    pub const ALL: [Self; 9] = [
        Self::Prepare,
        Self::Layout,
        Self::Buffer,
        Self::Raster,
        Self::Copy,
        Self::Encode,
        Self::Send,
        Self::Submit,
        Self::Finalize,
    ];

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Prepare => "prepare",
            Self::Layout => "layout",
            Self::Buffer => "buffer",
            Self::Raster => "raster",
            Self::Copy => "copy",
            Self::Encode => "encode",
            Self::Send => "send",
            Self::Submit => "submit",
            Self::Finalize => "finalize",
        }
    }

    #[must_use]
    const fn index(self) -> usize {
        self as usize
    }
}

/// The most bytes one application identity may take: the repository app
/// identifier rule `scripts/app_catalog.py` states and `src/repository_apps.rs`
/// compiles in, which every catalog entry already satisfies.
pub const MAX_APPLICATION_ID_BYTES: usize = 48;

/// Inline `Copy` catalog app ID (keeping the measured thread allocation-free).
/// Constructible only from lowercase ASCII/digit words separated by single hyphens, keeping the
/// wire content-free across an open app set without user text.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ApplicationId {
    // Zero-padded, so the derived order is the identifiers' byte order.
    bytes: [u8; MAX_APPLICATION_ID_BYTES],
    len: u8,
}

impl ApplicationId {
    /// The identity `id` names, or nothing when the catalog could not accept
    /// it or it is one of the two built-in components' names.
    #[must_use]
    pub const fn new(id: &str) -> Option<Self> {
        let source = id.as_bytes();
        if source.is_empty() || source.len() > MAX_APPLICATION_ID_BYTES {
            return None;
        }
        let mut bytes = [0; MAX_APPLICATION_ID_BYTES];
        let mut index = 0;
        while index < source.len() {
            let byte = source[index];
            let letter_or_digit = byte.is_ascii_lowercase() || byte.is_ascii_digit();
            let separator =
                byte == b'-' && index > 0 && index + 1 < source.len() && source[index - 1] != b'-';
            if !letter_or_digit && !separator {
                return None;
            }
            bytes[index] = byte;
            index += 1;
        }
        let candidate = Self {
            bytes,
            len: source.len() as u8,
        };
        if candidate.is(DESKTOP_ID) || candidate.is(MUTATOR_ID) {
            return None;
        }
        Some(candidate)
    }

    /// The identity a repository app declares in its `seeddesk-app.toml`,
    /// for `seeddesk_app_ui::this_application!`: a manifest whose `id` this rule
    /// refuses stops the build rather than leaving a window unmeasured.
    #[must_use]
    pub const fn declared(id: &str) -> Self {
        match Self::new(id) {
            Some(id) => id,
            None => panic!("the app manifest's id is not a valid SeedDesk application identifier"),
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        // Construction admitted ASCII alone.
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }

    const fn is(&self, other: &str) -> bool {
        let other = other.as_bytes();
        if other.len() != self.len as usize {
            return false;
        }
        let mut index = 0;
        while index < other.len() {
            if self.bytes[index] != other[index] {
                return false;
            }
            index += 1;
        }
        true
    }
}

impl std::fmt::Debug for ApplicationId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Reads `id = "<value>"` from `seeddesk-app.toml` at compile time so the frame monitor cannot
/// diverge from the catalog.
/// Intentionally scans only that exact top-level line format, which `scripts/app_catalog.py`
/// requires on every manifest.
#[must_use]
pub const fn manifest_id(manifest: &'static str) -> &'static str {
    const KEY: &[u8] = b"id = \"";
    let bytes = manifest.as_bytes();
    let mut line = 0;
    while line < bytes.len() {
        let mut matched = 0;
        while matched < KEY.len()
            && line + matched < bytes.len()
            && bytes[line + matched] == KEY[matched]
        {
            matched += 1;
        }
        if matched == KEY.len() {
            let start = line + KEY.len();
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'"' && bytes[end] != b'\n' {
                end += 1;
            }
            if end < bytes.len() && bytes[end] == b'"' {
                let (_, tail) = bytes.split_at(start);
                let (value, _) = tail.split_at(end - start);
                return match std::str::from_utf8(value) {
                    Ok(value) => value,
                    Err(_) => panic!("the app manifest's id is not text"),
                };
            }
        }
        while line < bytes.len() && bytes[line] != b'\n' {
            line += 1;
        }
        line += 1;
    }
    panic!("the app manifest has no top-level `id = \"...\"` line")
}

const DESKTOP_ID: &str = "desktop";
const MUTATOR_ID: &str = "mutator";

/// All components allowed on the diagnostics wire: the two built-in processes plus any
/// catalog-valid `ApplicationId`.
/// Arbitrary names are refused, yet SeedDesk-compatible apps report without needing a central list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SeedDeskComponent {
    Desktop,
    Mutator,
    Application(ApplicationId),
}

impl SeedDeskComponent {
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            DESKTOP_ID => Some(Self::Desktop),
            MUTATOR_ID => Some(Self::Mutator),
            _ => ApplicationId::new(id).map(Self::Application),
        }
    }

    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Desktop => DESKTOP_ID,
            Self::Mutator => MUTATOR_ID,
            Self::Application(id) => id.as_str(),
        }
    }

    #[must_use]
    pub const fn sites(self) -> &'static [FrameSite] {
        match self {
            Self::Desktop => DESKTOP_SITES,
            Self::Mutator => MUTATOR_SITES,
            Self::Application(_) => APPLICATION_SITES,
        }
    }

    #[must_use]
    pub fn supports(self, site: FrameSite) -> bool {
        self.sites().contains(&site)
    }
}

impl Serialize for SeedDeskComponent {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.id())
    }
}

impl<'de> Deserialize<'de> for SeedDeskComponent {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let id = std::borrow::Cow::<'de, str>::deserialize(deserializer)?;
        Self::from_id(&id).ok_or_else(|| {
            serde::de::Error::custom("not a SeedDesk component or application identifier")
        })
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FrameStageSummary {
    pub stage: FrameStage,
    pub frames: u64,
    pub total_ns: u64,
    pub max_ns: u64,
}

impl FrameStageSummary {
    #[must_use]
    fn plausible(&self, total_frames: u64, total_elapsed_ns: u64) -> bool {
        self.frames > 0
            && self.frames <= total_frames
            && self.max_ns > 0
            && self.max_ns <= MAX_FRAME_NS
            && self.total_ns >= self.max_ns
            && self.total_ns <= total_elapsed_ns
    }

    fn merge(&mut self, other: &Self) {
        debug_assert_eq!(self.stage, other.stage);
        self.frames = self.frames.saturating_add(other.frames);
        self.total_ns = self.total_ns.saturating_add(other.total_ns);
        self.max_ns = self.max_ns.max(other.max_ns);
    }
}

/// Mergeable raw latency evidence for every frame, not just the slow ones.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FrameDistribution {
    pub frames: u64,
    pub total_elapsed_ns: u64,
    pub min_elapsed_ns: u64,
    pub max_elapsed_ns: u64,
    pub cpu_ns: u64,
    /// Wall time for exactly the frames represented by `cpu_ns`.
    pub cpu_elapsed_ns: u64,
    pub cpu_frames: u64,
    pub latency_buckets: Vec<u64>,
    pub stages: Vec<FrameStageSummary>,
}

impl FrameDistribution {
    /// Rebuild a distribution solely from known, individually measured
    /// frames. This contains no estimate of the frames absent from `events`.
    #[must_use]
    pub fn from_occurrences(events: &[FrameOccurrence]) -> Option<Self> {
        let summary = AtomicFrameSummary::new();
        for event in events {
            if !event.plausible() {
                return None;
            }
            let mut stages = [0; FrameStage::ALL.len()];
            for stage in &event.stages {
                stages[stage.stage.index()] = stage.elapsed_ns;
            }
            summary.record(
                event.occurred_at_ms,
                event.elapsed_ns,
                event.cpu_ns,
                true,
                &stages,
            );
        }
        summary
            .take(FrameSite::WindowFrame)
            .map(|batch| batch.timing)
    }

    #[must_use]
    pub fn plausible(&self) -> bool {
        self.frames > 0
            && self.min_elapsed_ns <= self.max_elapsed_ns
            && self.max_elapsed_ns <= MAX_FRAME_NS
            && self.total_elapsed_ns >= self.max_elapsed_ns
            && self.cpu_frames <= self.frames
            && self.cpu_elapsed_ns <= self.total_elapsed_ns
            && self.cpu_ns <= self.cpu_elapsed_ns
            && (self.cpu_frames > 0 || (self.cpu_ns == 0 && self.cpu_elapsed_ns == 0))
            && self.latency_buckets.len() == LATENCY_BUCKETS
            && self
                .latency_buckets
                .iter()
                .copied()
                .fold(0_u64, u64::saturating_add)
                == self.frames
            && self
                .stages
                .iter()
                .all(|stage| stage.plausible(self.frames, self.total_elapsed_ns))
            && self
                .stages
                .iter()
                .map(|stage| stage.total_ns)
                .fold(0_u64, u64::saturating_add)
                <= self.total_elapsed_ns
            && self.stages.iter().enumerate().all(|(index, stage)| {
                !self.stages[..index]
                    .iter()
                    .any(|earlier| earlier.stage == stage.stage)
            })
    }

    pub fn merge(&mut self, other: &Self) {
        debug_assert_eq!(self.latency_buckets.len(), LATENCY_BUCKETS);
        debug_assert_eq!(other.latency_buckets.len(), LATENCY_BUCKETS);
        self.frames = self.frames.saturating_add(other.frames);
        self.total_elapsed_ns = self.total_elapsed_ns.saturating_add(other.total_elapsed_ns);
        self.min_elapsed_ns = self.min_elapsed_ns.min(other.min_elapsed_ns);
        self.max_elapsed_ns = self.max_elapsed_ns.max(other.max_elapsed_ns);
        self.cpu_ns = self.cpu_ns.saturating_add(other.cpu_ns);
        self.cpu_elapsed_ns = self.cpu_elapsed_ns.saturating_add(other.cpu_elapsed_ns);
        self.cpu_frames = self.cpu_frames.saturating_add(other.cpu_frames);
        for (slot, added) in self.latency_buckets.iter_mut().zip(&other.latency_buckets) {
            *slot = slot.saturating_add(*added);
        }
        for added in &other.stages {
            if let Some(stage) = self
                .stages
                .iter_mut()
                .find(|stage| stage.stage == added.stage)
            {
                stage.merge(added);
            } else {
                self.stages.push(added.clone());
            }
        }
        self.stages.sort_by_key(|stage| stage.stage);
    }

    /// An upper bound on the requested latency quantile.
    #[must_use]
    pub fn quantile_ns(&self, numerator: u64, denominator: u64) -> u64 {
        if denominator == 0 || self.frames == 0 {
            return 0;
        }
        let rank = (u128::from(self.frames) * u128::from(numerator) + u128::from(denominator - 1))
            / u128::from(denominator);
        let rank = u64::try_from(rank).unwrap_or(u64::MAX);
        let mut seen = 0_u64;
        for (index, bucket) in self.latency_buckets.iter().enumerate() {
            seen = seen.saturating_add(*bucket);
            if seen >= rank.max(1) {
                if index == LATENCY_BUCKETS - 1 {
                    return self.max_elapsed_ns;
                }
                return latency_bucket_upper_ns(index).min(self.max_elapsed_ns);
            }
        }
        self.max_elapsed_ns
    }
}

/// One stage's wall time inside a missed frame.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FrameStageTiming {
    pub stage: FrameStage,
    pub elapsed_ns: u64,
}

/// One measured missed frame, with no application or shell content.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FrameOccurrence {
    /// Completion time in Unix milliseconds.
    pub occurred_at_ms: u64,
    /// Monotonic ordinal for this process and frame site.
    pub frame_number: u64,
    /// The authenticated reporting process whose local ordinal this is.
    pub process_id: u32,
    pub trigger: FrameTrigger,
    pub view: FrameView,
    pub change: FrameChange,
    pub elapsed_ns: u64,
    /// Thread CPU consumed during `elapsed_ns`. `None` means the platform clock
    /// could not produce a bounded reading, never zero CPU by assumption.
    pub cpu_ns: Option<u64>,
    pub budget_ns: u64,
    pub refresh_millihertz: u32,
    pub logical_width: u32,
    pub logical_height: u32,
    pub scale_percent: u16,
    pub stages: Vec<FrameStageTiming>,
}

impl FrameOccurrence {
    #[must_use]
    pub fn plausible(&self) -> bool {
        let expected_budget = period_nanos(self.refresh_millihertz);
        self.occurred_at_ms > 0
            && self.frame_number > 0
            && self.process_id > 0
            && self.refresh_millihertz > 0
            && self.refresh_millihertz <= 1_000_000
            && self.budget_ns == expected_budget
            && self.elapsed_ns > self.budget_ns
            && self.elapsed_ns <= MAX_FRAME_NS
            && self.cpu_ns.is_none_or(|cpu| cpu <= self.elapsed_ns)
            && (1..=32_768).contains(&self.logical_width)
            && (1..=32_768).contains(&self.logical_height)
            && (25..=800).contains(&self.scale_percent)
            && self.stages.len() <= FrameStage::ALL.len()
            && self
                .stages
                .iter()
                .all(|stage| stage.elapsed_ns > 0 && stage.elapsed_ns <= self.elapsed_ns)
            && self.stages.iter().enumerate().all(|(index, stage)| {
                !self.stages[..index]
                    .iter()
                    .any(|earlier| earlier.stage == stage.stage)
            })
            && self
                .stages
                .iter()
                .map(|stage| stage.elapsed_ns)
                .fold(0_u64, u64::saturating_add)
                <= self.elapsed_ns
    }

    #[must_use]
    pub fn dominant_stage(&self) -> Option<FrameStage> {
        self.stages
            .iter()
            .max_by_key(|stage| stage.elapsed_ns)
            .map(|stage| stage.stage)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StallBatch {
    pub site: FrameSite,
    pub first_at_ms: u64,
    pub last_at_ms: u64,
    pub total_occurrences: u64,
    /// The newest bounded timestamps and contexts, in chronological order.
    pub recent: Vec<FrameOccurrence>,
    /// The slowest retained occurrence even when it has fallen out of `recent`.
    pub worst: FrameOccurrence,
}

impl StallBatch {
    #[must_use]
    pub fn plausible(&self) -> bool {
        self.first_at_ms > 0
            && self.first_at_ms <= self.last_at_ms
            && self.total_occurrences > 0
            && usize::try_from(self.total_occurrences).is_ok_and(|total| total >= self.recent.len())
            && !self.recent.is_empty()
            && self.recent.len() <= MAX_RECENT_OCCURRENCES_PER_FINDING
            && self.recent.iter().all(FrameOccurrence::plausible)
            && self
                .recent
                .windows(2)
                .all(|pair| pair[0].occurred_at_ms <= pair[1].occurred_at_ms)
            && self
                .recent
                .first()
                .is_some_and(|event| event.occurred_at_ms >= self.first_at_ms)
            && self
                .recent
                .last()
                .is_some_and(|event| event.occurred_at_ms == self.last_at_ms)
            && self.worst.plausible()
            && self.worst.occurred_at_ms >= self.first_at_ms
            && self.worst.occurred_at_ms <= self.last_at_ms
            && self
                .recent
                .iter()
                .all(|event| event.elapsed_ns <= self.worst.elapsed_ns)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FrameBatch {
    pub site: FrameSite,
    pub first_at_ms: u64,
    pub last_at_ms: u64,
    pub missed_frames: u64,
    pub timing: FrameDistribution,
}

impl FrameBatch {
    #[must_use]
    pub fn plausible(&self) -> bool {
        self.first_at_ms > 0
            && self.first_at_ms <= self.last_at_ms
            && self.missed_frames <= self.timing.frames
            && self.timing.plausible()
    }

    fn merge(&mut self, other: &Self) {
        debug_assert_eq!(self.site, other.site);
        self.first_at_ms = self.first_at_ms.min(other.first_at_ms);
        self.last_at_ms = self.last_at_ms.max(other.last_at_ms);
        self.missed_frames = self.missed_frames.saturating_add(other.missed_frames);
        self.timing.merge(&other.timing);
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StallReport {
    pub schema: u32,
    pub component: SeedDeskComponent,
    pub build_id: String,
    pub process_id: u32,
    pub sent_at_ms: u64,
    /// Missed-frame details the measured thread could not enqueue without
    /// waiting. A detail may follow its all-frame summary in the next report
    /// when the worker flips the summary buffer between those two writes.
    pub dropped_observations: u64,
    /// Marks the final report from an exiting component; the receiver exempts one `closing` report
    /// from the rate-limit interval so short-lived windows still record their frames.
    #[serde(default)]
    pub closing: bool,
    pub frames: Vec<FrameBatch>,
    pub findings: Vec<StallBatch>,
}

impl StallReport {
    #[must_use]
    pub fn plausible(&self) -> bool {
        self.schema == SCHEMA
            && valid_build_id(&self.build_id)
            && self.process_id > 0
            && self.sent_at_ms > 0
            && (!self.frames.is_empty() || !self.findings.is_empty())
            && self.frames.len() <= self.component.sites().len()
            && self.findings.len() <= self.component.sites().len()
            && self.frames.iter().all(FrameBatch::plausible)
            && self.findings.iter().all(StallBatch::plausible)
            && self.frames.iter().all(|batch| {
                self.component.supports(batch.site)
                    && batch.last_at_ms <= self.sent_at_ms.saturating_add(1_000)
            })
            && self.findings.iter().all(|batch| {
                self.component.supports(batch.site)
                    && batch.last_at_ms <= self.sent_at_ms.saturating_add(1_000)
                    && batch.worst.process_id == self.process_id
                    && batch
                        .recent
                        .iter()
                        .all(|event| event.process_id == self.process_id)
            })
            && unique_sites(&self.frames, |batch| batch.site)
            && unique_sites(&self.findings, |batch| batch.site)
    }
}

fn unique_sites<T>(items: &[T], site: impl Fn(&T) -> FrameSite) -> bool {
    items.iter().enumerate().all(|(index, item)| {
        !items[..index]
            .iter()
            .any(|earlier| site(earlier) == site(item))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameContext {
    pub site: FrameSite,
    pub trigger: FrameTrigger,
    pub view: FrameView,
    pub refresh_millihertz: u32,
    pub logical_width: i32,
    pub logical_height: i32,
    pub scale_percent: u16,
    /// False until the rendered surface or shell is attached to a real output.
    pub monitored: bool,
}

/// A render obligation whose destructor performs only fixed clock reads,
/// relaxed atomic updates, and (for a miss) one bounded `try_lock`.
pub struct FrameGuard {
    started: Instant,
    started_cpu_ns: Option<u64>,
    budget: Duration,
    monitored: bool,
    frame_number: u64,
    change: FrameChange,
    context: FrameContext,
    stage_elapsed_ns: [Cell<u64>; FrameStage::ALL.len()],
    active_stage: Cell<Option<FrameStage>>,
    thread_cpu_nanoseconds: fn() -> Option<u64>,
    shared: Arc<Shared>,
}

impl FrameGuard {
    /// Time one non-overlapping fixed stage. Nested stages are ignored rather
    /// than double-counted; callers should use adjacent stages instead.
    #[must_use]
    pub fn stage(&self, stage: FrameStage) -> FrameStageGuard<'_> {
        let previous = self.active_stage.replace(Some(stage));
        let measured = self.monitored && previous.is_none();
        if !measured {
            self.active_stage.set(previous);
        }
        FrameStageGuard {
            frame: self,
            stage,
            started: seeddesk_interaction::clock::measurement(),
            measured,
        }
    }

    pub fn measure<T>(&self, stage: FrameStage, work: impl FnOnce() -> T) -> T {
        let _stage = self.stage(stage);
        work()
    }
}

pub struct FrameStageGuard<'a> {
    frame: &'a FrameGuard,
    stage: FrameStage,
    started: Instant,
    measured: bool,
}

impl Drop for FrameStageGuard<'_> {
    fn drop(&mut self) {
        if !self.measured {
            return;
        }
        let elapsed = duration_ns(seeddesk_interaction::clock::measured_since(self.started));
        let slot = &self.frame.stage_elapsed_ns[self.stage.index()];
        slot.set(slot.get().saturating_add(elapsed));
        self.frame.active_stage.set(None);
    }
}

impl Drop for FrameGuard {
    fn drop(&mut self) {
        if !self.monitored {
            return;
        }
        let ended_cpu_ns = (self.thread_cpu_nanoseconds)();
        let elapsed = seeddesk_interaction::clock::measured_since(self.started);
        let elapsed_ns = duration_ns(elapsed).min(MAX_FRAME_NS);
        let cpu_ns = self
            .started_cpu_ns
            .zip(ended_cpu_ns)
            .map(|(started, ended)| ended.saturating_sub(started).min(elapsed_ns));
        let mut bounded_stage_ns = [0_u64; FrameStage::ALL.len()];
        let mut remaining = elapsed_ns;
        for stage in FrameStage::ALL {
            let index = stage.index();
            let stage_ns = self.stage_elapsed_ns[index]
                .get()
                .min(elapsed_ns)
                .min(remaining);
            bounded_stage_ns[index] = stage_ns;
            remaining = remaining.saturating_sub(stage_ns);
        }
        let missed = elapsed > self.budget;
        let occurred_at_ms = unix_millis();
        let occurrence = missed.then(|| FrameOccurrence {
            occurred_at_ms,
            frame_number: self.frame_number,
            process_id: std::process::id(),
            trigger: self.context.trigger,
            view: self.context.view,
            change: self.change,
            elapsed_ns,
            cpu_ns,
            budget_ns: period_nanos(self.context.refresh_millihertz),
            refresh_millihertz: self.context.refresh_millihertz,
            logical_width: bounded_dimension(self.context.logical_width),
            logical_height: bounded_dimension(self.context.logical_height),
            scale_percent: self.context.scale_percent,
            stages: stage_timings(&bounded_stage_ns),
        });
        self.shared.record(FrameRecord {
            site: self.context.site,
            occurred_at_ms,
            elapsed_ns,
            cpu_ns,
            missed,
            stage_elapsed_ns: bounded_stage_ns,
            occurrence,
        });
    }
}

/// Where one worker's finished reports go. Production hands them to the Task
/// Manager over its socket; a test owns the same worker without a receiver,
/// an address every component on the machine shares, or a real minute.
type Transport = Box<dyn FnMut(&StallReport) -> io::Result<()> + Send>;

enum Pace {
    Interval {
        interval: Duration,
        last_attempt: Instant,
    },
    /// One report each time a test says an interval has passed, so a test of
    /// the worker's cadence never races the real clock it would otherwise
    /// wait on.
    #[cfg(test)]
    Ticks(Arc<Ticks>),
}

impl Pace {
    /// Anchors the rate-limit interval to component creation rather than the first frame; reporting
    /// immediately on frame 1 would burn the interval and silence the rest of a short session.
    fn every(interval: Duration) -> Self {
        Self::Interval {
            interval,
            last_attempt: seeddesk_interaction::clock::measurement(),
        }
    }

    /// How long the worker still waits for its next report, read under the
    /// lock a tick is given under. Zero means the report is due now.
    fn remaining(&mut self) -> Duration {
        match self {
            Self::Interval {
                interval,
                last_attempt,
            } => {
                interval.saturating_sub(seeddesk_interaction::clock::measured_since(*last_attempt))
            }
            #[cfg(test)]
            Self::Ticks(ticks) => {
                if ticks.take() {
                    Duration::ZERO
                } else {
                    REPORT_INTERVAL
                }
            }
        }
    }

    /// Stamped after send completes, not at start: the receiver enforces the same interval from
    /// socket read, and the sender has already discarded sent data without knowing if it was
    /// refused.
    fn attempted(&mut self) {
        match self {
            Self::Interval { last_attempt, .. } => {
                *last_attempt = seeddesk_interaction::clock::measurement();
            }
            #[cfg(test)]
            Self::Ticks(_) => {}
        }
    }
}

/// The intervals a test has said passed and its worker has not reported yet.
#[cfg(test)]
#[derive(Default)]
struct Ticks(AtomicU64);

#[cfg(test)]
impl Ticks {
    /// One interval has passed. Given under `events`, where the worker reads
    /// it, so a worker between its check and its wait cannot miss it.
    fn tick(&self, shared: &Shared) {
        let _events = shared.lock_events();
        self.0.fetch_add(1, Ordering::AcqRel);
        shared.ready.notify_all();
    }

    fn take(&self) -> bool {
        self.0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |ticks| {
                ticks.checked_sub(1)
            })
            .is_ok()
    }
}

pub struct Reporter {
    component: SeedDeskComponent,
    thread_cpu_nanoseconds: fn() -> Option<u64>,
    shared: Arc<Shared>,
    frame_numbers: [AtomicU64; FrameSite::ALL.len()],
    previous_contexts: [AtomicU64; FrameSite::ALL.len()],
    /// Whether a worker is running for `shared`, and so whether anything will
    /// ever answer the closing report this reporter asks for as it goes.
    worker: bool,
}

impl Reporter {
    #[must_use]
    pub fn new(
        component: SeedDeskComponent,
        build_id: &'static str,
        thread_cpu_nanoseconds: fn() -> Option<u64>,
    ) -> Self {
        debug_assert!(valid_build_id(build_id));
        Self::with_transport(
            component,
            build_id.to_owned(),
            thread_cpu_nanoseconds,
            Pace::every(REPORT_INTERVAL),
            Box::new(send_report),
        )
    }

    #[must_use]
    fn with_transport(
        component: SeedDeskComponent,
        build_id: String,
        thread_cpu_nanoseconds: fn() -> Option<u64>,
        pace: Pace,
        transport: Transport,
    ) -> Self {
        let shared = Arc::new(Shared::new(EVENT_QUEUE));
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name(format!("{}-stall-reporter", component.id()))
            .spawn(move || run_worker(worker_shared, component, build_id, pace, transport))
            .is_ok();
        Self {
            component,
            thread_cpu_nanoseconds,
            shared,
            frame_numbers: [const { AtomicU64::new(0) }; FrameSite::ALL.len()],
            previous_contexts: [const { AtomicU64::new(0) }; FrameSite::ALL.len()],
            worker,
        }
    }

    /// Begin one render obligation. The returned guard owns everything it
    /// needs, so it does not keep the reporter or its caller borrowed.
    #[must_use]
    pub fn frame(&self, mut context: FrameContext) -> FrameGuard {
        context.refresh_millihertz = context.refresh_millihertz.clamp(1, 1_000_000);
        context.logical_width = context.logical_width.clamp(1, 32_768);
        context.logical_height = context.logical_height.clamp(1, 32_768);
        context.scale_percent = context.scale_percent.clamp(25, 800);
        let monitored = context.monitored && self.component.supports(context.site);
        let site = context.site.index();
        let frame_number = if monitored {
            self.frame_numbers[site]
                .fetch_add(1, Ordering::Relaxed)
                .saturating_add(1)
        } else {
            0
        };
        let encoded = encoded_context(context);
        let previous =
            monitored.then(|| self.previous_contexts[site].swap(encoded, Ordering::Relaxed));
        let change = previous.map_or(FrameChange::Steady, |previous| {
            context_change(frame_number, previous, encoded)
        });
        let started = seeddesk_interaction::clock::measurement();
        let started_cpu_ns = monitored.then(|| (self.thread_cpu_nanoseconds)()).flatten();
        FrameGuard {
            started,
            started_cpu_ns,
            budget: refresh_period(context.refresh_millihertz),
            monitored,
            frame_number,
            change,
            context,
            stage_elapsed_ns: [const { Cell::new(0) }; FrameStage::ALL.len()],
            active_stage: Cell::new(None),
            thread_cpu_nanoseconds: self.thread_cpu_nanoseconds,
            shared: Arc::clone(&self.shared),
        }
    }
}

/// Flushes remaining frames on drop; otherwise windows used for less than a full report interval
/// (e.g. half a minute) lose every frame when the process exits.
impl Drop for Reporter {
    fn drop(&mut self) {
        if !self.worker {
            return;
        }
        self.shared.request_closing();
        self.shared.wait_for_closing_report(CLOSING_REPORT_WAIT);
    }
}

#[derive(Clone)]
struct Event {
    site: FrameSite,
    occurrence: FrameOccurrence,
}

struct FrameRecord {
    site: FrameSite,
    occurred_at_ms: u64,
    elapsed_ns: u64,
    cpu_ns: Option<u64>,
    missed: bool,
    stage_elapsed_ns: [u64; FrameStage::ALL.len()],
    occurrence: Option<FrameOccurrence>,
}

/// Double-buffered atomic summaries make every frame count without putting a
/// worker-owned lock on the render path. The worker flips buffers once per
/// report and waits only for a writer already inside a handful of atomics.
struct AtomicSiteSummary {
    active: AtomicUsize,
    writers: [AtomicU64; 2],
    buffers: [AtomicFrameSummary; 2],
}

impl AtomicSiteSummary {
    const fn new() -> Self {
        Self {
            active: AtomicUsize::new(0),
            writers: [const { AtomicU64::new(0) }; 2],
            buffers: [const { AtomicFrameSummary::new() }; 2],
        }
    }

    fn record(
        &self,
        occurred_at_ms: u64,
        elapsed_ns: u64,
        cpu_ns: Option<u64>,
        missed: bool,
        stage_elapsed_ns: &[u64; FrameStage::ALL.len()],
    ) {
        loop {
            let active = self.active.load(Ordering::Acquire);
            self.writers[active].fetch_add(1, Ordering::AcqRel);
            if self.active.load(Ordering::Acquire) == active {
                self.buffers[active].record(
                    occurred_at_ms,
                    elapsed_ns,
                    cpu_ns,
                    missed,
                    stage_elapsed_ns,
                );
                self.writers[active].fetch_sub(1, Ordering::Release);
                return;
            }
            self.writers[active].fetch_sub(1, Ordering::Release);
            // Lock-free double-buffer swap retry on the frame hot path; never polls an external event.
            #[allow(clippy::disallowed_methods)]
            std::hint::spin_loop();
        }
    }

    fn take(&self, site: FrameSite) -> Option<FrameBatch> {
        let previous = self.active.fetch_xor(1, Ordering::AcqRel);
        while self.writers[previous].load(Ordering::Acquire) != 0 {
            thread::yield_now();
        }
        self.buffers[previous].take(site)
    }
}

struct AtomicFrameSummary {
    frames: AtomicU64,
    total_elapsed_ns: AtomicU64,
    min_elapsed_ns: AtomicU64,
    max_elapsed_ns: AtomicU64,
    cpu_ns: AtomicU64,
    cpu_elapsed_ns: AtomicU64,
    cpu_frames: AtomicU64,
    missed_frames: AtomicU64,
    first_at_ms: AtomicU64,
    last_at_ms: AtomicU64,
    latency_buckets: [AtomicU64; LATENCY_BUCKETS],
    stage_frames: [AtomicU64; FrameStage::ALL.len()],
    stage_total_ns: [AtomicU64; FrameStage::ALL.len()],
    stage_max_ns: [AtomicU64; FrameStage::ALL.len()],
}

impl AtomicFrameSummary {
    const fn new() -> Self {
        Self {
            frames: AtomicU64::new(0),
            total_elapsed_ns: AtomicU64::new(0),
            min_elapsed_ns: AtomicU64::new(u64::MAX),
            max_elapsed_ns: AtomicU64::new(0),
            cpu_ns: AtomicU64::new(0),
            cpu_elapsed_ns: AtomicU64::new(0),
            cpu_frames: AtomicU64::new(0),
            missed_frames: AtomicU64::new(0),
            first_at_ms: AtomicU64::new(u64::MAX),
            last_at_ms: AtomicU64::new(0),
            latency_buckets: [const { AtomicU64::new(0) }; LATENCY_BUCKETS],
            stage_frames: [const { AtomicU64::new(0) }; FrameStage::ALL.len()],
            stage_total_ns: [const { AtomicU64::new(0) }; FrameStage::ALL.len()],
            stage_max_ns: [const { AtomicU64::new(0) }; FrameStage::ALL.len()],
        }
    }

    fn record(
        &self,
        occurred_at_ms: u64,
        elapsed_ns: u64,
        cpu_ns: Option<u64>,
        missed: bool,
        stage_elapsed_ns: &[u64; FrameStage::ALL.len()],
    ) {
        saturating_increment(&self.frames);
        saturating_add(&self.total_elapsed_ns, elapsed_ns);
        self.min_elapsed_ns.fetch_min(elapsed_ns, Ordering::Relaxed);
        self.max_elapsed_ns.fetch_max(elapsed_ns, Ordering::Relaxed);
        self.first_at_ms
            .fetch_min(occurred_at_ms, Ordering::Relaxed);
        self.last_at_ms.fetch_max(occurred_at_ms, Ordering::Relaxed);
        saturating_increment(&self.latency_buckets[latency_bucket_index(elapsed_ns)]);
        if let Some(cpu_ns) = cpu_ns {
            saturating_add(&self.cpu_ns, cpu_ns);
            saturating_add(&self.cpu_elapsed_ns, elapsed_ns);
            saturating_increment(&self.cpu_frames);
        }
        if missed {
            saturating_increment(&self.missed_frames);
        }
        for stage in FrameStage::ALL {
            let index = stage.index();
            let elapsed_ns = stage_elapsed_ns[index];
            if elapsed_ns == 0 {
                continue;
            }
            saturating_increment(&self.stage_frames[index]);
            saturating_add(&self.stage_total_ns[index], elapsed_ns);
            self.stage_max_ns[index].fetch_max(elapsed_ns, Ordering::Relaxed);
        }
    }

    fn take(&self, site: FrameSite) -> Option<FrameBatch> {
        let frames = self.frames.swap(0, Ordering::Relaxed);
        if frames == 0 {
            return None;
        }
        let mut latency_buckets = vec![0; LATENCY_BUCKETS];
        for (slot, bucket) in latency_buckets.iter_mut().zip(&self.latency_buckets) {
            *slot = bucket.swap(0, Ordering::Relaxed);
        }
        let mut stages = Vec::with_capacity(FrameStage::ALL.len());
        for stage in FrameStage::ALL {
            let index = stage.index();
            let stage_frames = self.stage_frames[index].swap(0, Ordering::Relaxed);
            let total_ns = self.stage_total_ns[index].swap(0, Ordering::Relaxed);
            let max_ns = self.stage_max_ns[index].swap(0, Ordering::Relaxed);
            if stage_frames > 0 {
                stages.push(FrameStageSummary {
                    stage,
                    frames: stage_frames,
                    total_ns,
                    max_ns,
                });
            }
        }
        Some(FrameBatch {
            site,
            first_at_ms: self.first_at_ms.swap(u64::MAX, Ordering::Relaxed),
            last_at_ms: self.last_at_ms.swap(0, Ordering::Relaxed),
            missed_frames: self.missed_frames.swap(0, Ordering::Relaxed),
            timing: FrameDistribution {
                frames,
                total_elapsed_ns: self.total_elapsed_ns.swap(0, Ordering::Relaxed),
                min_elapsed_ns: self.min_elapsed_ns.swap(u64::MAX, Ordering::Relaxed),
                max_elapsed_ns: self.max_elapsed_ns.swap(0, Ordering::Relaxed),
                cpu_ns: self.cpu_ns.swap(0, Ordering::Relaxed),
                cpu_elapsed_ns: self.cpu_elapsed_ns.swap(0, Ordering::Relaxed),
                cpu_frames: self.cpu_frames.swap(0, Ordering::Relaxed),
                latency_buckets,
                stages,
            },
        })
    }
}

/// A preallocated queue retains detailed slow-frame context. Every-frame
/// summaries use the double-buffered atomics above.
struct Shared {
    events: Mutex<Vec<Event>>,
    /// Condvar waited on by the worker between reports and during handover; both states are read
    /// under `events` so a request between check and wait cannot be missed.
    ready: Condvar,
    closing: Mutex<Closing>,
    /// Signalled once the closing report has been sent. It is its own
    /// condition variable because it waits on `closing` rather than `events`.
    closed: Condvar,
    dropped: AtomicU64,
    summaries: [AtomicSiteSummary; FrameSite::ALL.len()],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Closing {
    No,
    Requested,
    Reported,
}

impl Shared {
    fn new(capacity: usize) -> Self {
        Self {
            events: Mutex::new(Vec::with_capacity(capacity)),
            ready: Condvar::new(),
            closing: Mutex::new(Closing::No),
            closed: Condvar::new(),
            dropped: AtomicU64::new(0),
            summaries: [const { AtomicSiteSummary::new() }; FrameSite::ALL.len()],
        }
    }

    fn record(&self, record: FrameRecord) {
        self.summaries[record.site.index()].record(
            record.occurred_at_ms,
            record.elapsed_ns,
            record.cpu_ns,
            record.missed,
            &record.stage_elapsed_ns,
        );
        if let Some(occurrence) = record.occurrence {
            self.enqueue(Event {
                site: record.site,
                occurrence,
            });
        }
    }

    fn lock_closing(&self) -> MutexGuard<'_, Closing> {
        self.closing
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Ask the worker for one last report. Taking `events` first is what makes
    /// the request unmissable: the worker reads the same state under that lock
    /// and only ever releases it inside the wait this notify reaches.
    fn request_closing(&self) {
        {
            let _events = self.lock_events();
            let mut closing = self.lock_closing();
            if *closing == Closing::No {
                *closing = Closing::Requested;
            }
        }
        self.ready.notify_all();
    }

    fn wait_for_closing_report(&self, budget: Duration) {
        let deadline = seeddesk_interaction::clock::measurement() + budget;
        let mut closing = self.lock_closing();
        while *closing != Closing::Reported {
            let remaining =
                deadline.saturating_duration_since(seeddesk_interaction::clock::measurement());
            if remaining.is_zero() {
                return;
            }
            // Bounded shutdown wait for the worker's closing report; standalone stall-client stays free of seeddesk-wait.
            #[allow(clippy::disallowed_methods)]
            let (guard, _) = self
                .closed
                .wait_timeout(closing, remaining)
                .unwrap_or_else(|error| error.into_inner());
            closing = guard;
        }
    }

    fn note_closing_report(&self) {
        *self.lock_closing() = Closing::Reported;
        self.closed.notify_all();
    }

    fn enqueue(&self, event: Event) {
        let mut events = match self.events.try_lock() {
            Ok(events) => events,
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
            Err(TryLockError::WouldBlock) => {
                saturating_increment(&self.dropped);
                return;
            }
        };
        if events.len() >= events.capacity() {
            saturating_increment(&self.dropped);
            return;
        }
        events.push(event);
    }

    fn lock_events(&self) -> MutexGuard<'_, Vec<Event>> {
        self.events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn take_frames(&self, component: SeedDeskComponent) -> Vec<FrameBatch> {
        component
            .sites()
            .iter()
            .filter_map(|site| self.summaries[site.index()].take(*site))
            .collect()
    }
}

struct BatchBuilder {
    first_at_ms: u64,
    last_at_ms: u64,
    total_occurrences: u64,
    recent: Vec<FrameOccurrence>,
    worst: Option<FrameOccurrence>,
}

impl Default for BatchBuilder {
    fn default() -> Self {
        Self {
            first_at_ms: 0,
            last_at_ms: 0,
            total_occurrences: 0,
            recent: Vec::with_capacity(MAX_RECENT_OCCURRENCES_PER_FINDING),
            worst: None,
        }
    }
}

impl BatchBuilder {
    fn add(&mut self, event: FrameOccurrence) {
        if self.total_occurrences == 0 {
            self.first_at_ms = event.occurred_at_ms;
        } else {
            self.first_at_ms = self.first_at_ms.min(event.occurred_at_ms);
        }
        self.last_at_ms = self.last_at_ms.max(event.occurred_at_ms);
        self.total_occurrences = self.total_occurrences.saturating_add(1);
        if self
            .worst
            .as_ref()
            .is_none_or(|worst| event.elapsed_ns > worst.elapsed_ns)
        {
            self.worst = Some(event.clone());
        }
        self.recent.push(event);
        self.recent.sort_by(|left, right| {
            left.occurred_at_ms
                .cmp(&right.occurred_at_ms)
                .then_with(|| left.process_id.cmp(&right.process_id))
                .then_with(|| left.frame_number.cmp(&right.frame_number))
        });
        while self.recent.len() > MAX_RECENT_OCCURRENCES_PER_FINDING {
            self.recent.remove(0);
        }
    }

    fn batch(&self, site: FrameSite) -> Option<StallBatch> {
        Some(StallBatch {
            site,
            first_at_ms: self.first_at_ms,
            last_at_ms: self.last_at_ms,
            total_occurrences: self.total_occurrences,
            recent: self.recent.clone(),
            worst: self.worst.clone()?,
        })
    }
}

#[derive(Default)]
struct Aggregation {
    frames: Vec<FrameBatch>,
    findings: Vec<(FrameSite, BatchBuilder)>,
}

impl Aggregation {
    fn add_frame(&mut self, batch: FrameBatch, component: SeedDeskComponent) -> bool {
        if !component.supports(batch.site) || !batch.plausible() {
            return false;
        }
        if let Some(existing) = self
            .frames
            .iter_mut()
            .find(|frame| frame.site == batch.site)
        {
            existing.merge(&batch);
            return true;
        }
        if self.frames.len() >= component.sites().len() {
            return false;
        }
        self.frames.push(batch);
        true
    }

    fn add_event(&mut self, event: Event, component: SeedDeskComponent) -> bool {
        if !component.supports(event.site) {
            return false;
        }
        if let Some((_, batch)) = self
            .findings
            .iter_mut()
            .find(|(site, _)| *site == event.site)
        {
            batch.add(event.occurrence);
            return true;
        }
        if self.findings.len() >= component.sites().len() {
            return false;
        }
        let mut batch = BatchBuilder::default();
        batch.add(event.occurrence);
        self.findings.push((event.site, batch));
        true
    }

    fn report(
        &self,
        component: SeedDeskComponent,
        build_id: &str,
        dropped_observations: u64,
        closing: bool,
    ) -> StallReport {
        StallReport {
            schema: SCHEMA,
            component,
            build_id: build_id.to_owned(),
            process_id: std::process::id(),
            sent_at_ms: unix_millis(),
            dropped_observations,
            closing,
            frames: self.frames.clone(),
            findings: self
                .findings
                .iter()
                .filter_map(|(site, batch)| batch.batch(*site))
                .collect(),
        }
    }

    fn clear(&mut self) {
        self.frames.clear();
        self.findings.clear();
    }

    fn is_empty(&self) -> bool {
        self.frames.is_empty() && self.findings.is_empty()
    }
}

// Report work happens at most once per minute and is never on a render path.
#[cold]
#[inline(never)]
fn run_worker(
    shared: Arc<Shared>,
    component: SeedDeskComponent,
    build_id: String,
    mut pace: Pace,
    mut transport: Transport,
) {
    let mut aggregation = Aggregation::default();
    let mut pending = Vec::with_capacity(EVENT_QUEUE);
    loop {
        let mut events = shared.lock_events();
        // Lock events before reading closing and pace so request_closing cannot be missed between
        // check and wait.
        let closing = loop {
            let closing = *shared.lock_closing() == Closing::Requested;
            let wait = pace.remaining();
            if closing || wait.is_zero() {
                break closing;
            }
            // Bounded report-cadence wait woken immediately on closing request; standalone stall-client stays free of seeddesk-wait.
            #[allow(clippy::disallowed_methods)]
            let (guard, _) = shared
                .ready
                .wait_timeout(events, wait)
                .unwrap_or_else(|error| error.into_inner());
            events = guard;
        };
        std::mem::swap(&mut *events, &mut pending);
        drop(events);

        for event in pending.drain(..) {
            if !aggregation.add_event(event, component) {
                saturating_increment(&shared.dropped);
            }
        }
        for frame in shared.take_frames(component) {
            if !aggregation.add_frame(frame, component) {
                saturating_increment(&shared.dropped);
            }
        }
        if !aggregation.is_empty() {
            let dropped_observations = shared.dropped.swap(0, Ordering::Relaxed);
            let report = aggregation.report(component, &build_id, dropped_observations, closing);
            if transport(&report).is_ok() {
                aggregation.clear();
            } else if dropped_observations > 0 {
                saturating_add(&shared.dropped, dropped_observations);
            }
        }
        pace.attempted();
        if closing {
            shared.note_closing_report();
            return;
        }
    }
}

#[cold]
#[inline(never)]
fn send_report(report: &StallReport) -> io::Result<()> {
    let bytes = serde_json::to_vec(report)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if bytes.len() > MAX_REPORT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the bounded frame-diagnostics report exceeded its wire limit",
        ));
    }
    let address = socket_address()?;
    let mut stream = connect(&address)?;
    stream.set_write_timeout(Some(Duration::from_millis(100)))?;
    stream.write_all(&bytes)?;
    stream.shutdown(std::net::Shutdown::Write)
}

pub fn socket_path(uid: u32) -> PathBuf {
    PathBuf::from(format!("/run/user/{uid}/{SOCKET_NAME}"))
}

pub fn socket_address() -> io::Result<SocketAddr> {
    SocketAddr::from_pathname(socket_path(std::fs::metadata("/proc/self")?.uid()))
}

pub fn listen() -> io::Result<UnixListener> {
    listen_at(&socket_path(std::fs::metadata("/proc/self")?.uid()))
}

/// Binds the account's sole receiver socket at `path`: requires a directory owned by and private to
/// this UID, refusing live listeners and replacing stale socket files.
pub fn listen_at(path: &Path) -> io::Result<UnixListener> {
    let uid = std::fs::metadata("/proc/self")?.uid();
    let directory = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the frame-diagnostics socket has no directory",
        )
    })?;
    let found = std::fs::symlink_metadata(directory)?;
    if !found.file_type().is_dir() || found.uid() != uid || found.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the frame-diagnostics socket's directory is not this account's private directory",
        ));
    }
    match std::fs::symlink_metadata(path) {
        Ok(found) if found.file_type().is_socket() => {
            if listener_answers(path)? {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "another frame-diagnostics receiver already listens",
                ));
            }
            match std::fs::remove_file(path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "something other than a socket has the frame-diagnostics receiver's name",
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Whether a listener still accepts connections at the socket file `path`.
/// The probe never waits: a full backlog belongs to a live listener too.
fn listener_answers(path: &Path) -> io::Result<bool> {
    use rustix::{
        io::Errno,
        net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType},
    };
    let probe = net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    match net::connect(&probe, &SocketAddrUnix::new(path)?) {
        Ok(()) | Err(Errno::AGAIN | Errno::INPROGRESS) => Ok(true),
        Err(Errno::CONNREFUSED | Errno::NOENT) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Connects to Task Manager's receiver only after verifying via kernel peer credentials that the
/// listener runs as the same UID, before writing any bytes.
pub fn connect(address: &SocketAddr) -> io::Result<UnixStream> {
    let uid = std::fs::metadata("/proc/self")?.uid();
    verified_connection(UnixStream::connect_addr(address)?, uid, peer_uid)
}

fn verified_connection(
    stream: UnixStream,
    uid: u32,
    peer_uid: impl FnOnce(&UnixStream) -> io::Result<u32>,
) -> io::Result<UnixStream> {
    let refusal = match peer_uid(&stream) {
        Ok(peer_uid) if peer_uid == uid => return Ok(stream),
        Ok(_) => io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the frame-diagnostics receiver belongs to another user",
        ),
        Err(error) => error,
    };
    // End the refused connection even if a concurrent fork copied its fd.
    let _ = stream.shutdown(std::net::Shutdown::Both);
    Err(refusal)
}

fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    Ok(rustix::net::sockopt::socket_peercred(stream)?.uid.as_raw())
}

fn refresh_period(refresh_millihertz: u32) -> Duration {
    Duration::from_nanos(period_nanos(refresh_millihertz))
}

fn period_nanos(refresh_millihertz: u32) -> u64 {
    1_000_000_000_000_u64 / u64::from(refresh_millihertz.max(1))
}

fn bounded_dimension(value: i32) -> u32 {
    u32::try_from(value.clamp(1, 32_768)).unwrap_or(1)
}

fn duration_ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn unix_millis() -> u64 {
    seeddesk_interaction::clock::measurement_wall()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

fn encoded_context(context: FrameContext) -> u64 {
    let width = u64::from(bounded_dimension(context.logical_width));
    let height = u64::from(bounded_dimension(context.logical_height));
    let scale = u64::from(context.scale_percent);
    let refresh = u64::from(context.refresh_millihertz);
    width | (height << 16) | (scale << 32) | (refresh << 42)
}

fn context_change(frame_number: u64, previous: u64, current: u64) -> FrameChange {
    if frame_number == 1 || previous == 0 {
        return FrameChange::First;
    }
    let mask16 = (1_u64 << 16) - 1;
    let mask10 = (1_u64 << 10) - 1;
    let resized = previous & mask16 != current & mask16
        || (previous >> 16) & mask16 != (current >> 16) & mask16;
    let scale = (previous >> 32) & mask10 != (current >> 32) & mask10;
    let refresh = previous >> 42 != current >> 42;
    match (resized, scale, refresh) {
        (true, true, true) => FrameChange::ResizedScaleAndRefreshChanged,
        (true, true, false) => FrameChange::ResizedAndScaleChanged,
        (true, false, true) => FrameChange::ResizedAndRefreshChanged,
        (false, true, true) => FrameChange::ScaleAndRefreshChanged,
        (true, false, false) => FrameChange::Resized,
        (false, true, false) => FrameChange::ScaleChanged,
        (false, false, true) => FrameChange::RefreshChanged,
        (false, false, false) => FrameChange::Steady,
    }
}

fn stage_timings(stage_elapsed_ns: &[u64; FrameStage::ALL.len()]) -> Vec<FrameStageTiming> {
    FrameStage::ALL
        .iter()
        .filter_map(|stage| {
            let elapsed_ns = stage_elapsed_ns[stage.index()];
            (elapsed_ns > 0).then_some(FrameStageTiming {
                stage: *stage,
                elapsed_ns,
            })
        })
        .collect()
}

fn latency_bucket_index(nanoseconds: u64) -> usize {
    const SUB_BUCKET_BITS: u32 = 2;
    const SUB_BUCKETS: u64 = 1 << SUB_BUCKET_BITS;
    let micros = nanoseconds.saturating_add(999) / 1_000;
    if micros < SUB_BUCKETS {
        return usize::try_from(micros).unwrap_or(0);
    }
    let octave = u64::from(63 - micros.leading_zeros());
    let sub = (micros >> (octave - u64::from(SUB_BUCKET_BITS))) - SUB_BUCKETS;
    let index = (octave - u64::from(SUB_BUCKET_BITS) + 1) * SUB_BUCKETS + sub;
    usize::try_from(index)
        .unwrap_or(LATENCY_BUCKETS - 1)
        .min(LATENCY_BUCKETS - 1)
}

fn latency_bucket_upper_ns(index: usize) -> u64 {
    const SUB_BUCKET_BITS: u64 = 2;
    const SUB_BUCKETS: u64 = 1 << SUB_BUCKET_BITS;
    let index = u64::try_from(index).unwrap_or(u64::MAX);
    let upper_micros = if index < SUB_BUCKETS {
        index.max(1)
    } else {
        let octave = index / SUB_BUCKETS + SUB_BUCKET_BITS - 1;
        let sub = index % SUB_BUCKETS;
        let shift = octave - SUB_BUCKET_BITS;
        ((SUB_BUCKETS + sub) << shift).saturating_add(1 << shift)
    };
    upper_micros.saturating_mul(1_000)
}

/// Accepts `<commit>[-dirty][-fault]`: `-fault` covers fault executables run by VM fault cases and
/// headless sessions, matching the root library's performance samples.
#[must_use]
pub fn valid_build_id(value: &str) -> bool {
    let build = value.strip_suffix("-fault").unwrap_or(value);
    let revision = build.strip_suffix("-dirty").unwrap_or(build);
    revision.len() == 40 && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn saturating_increment(value: &AtomicU64) {
    let _ = value.try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
        Some(current.saturating_add(1))
    });
}

fn saturating_add(value: &AtomicU64, amount: u64) {
    let _ = value.try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
        Some(current.saturating_add(amount))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const CALCULATOR: SeedDeskComponent =
        SeedDeskComponent::Application(ApplicationId::declared("calculator"));
    const STOPWATCH: SeedDeskComponent =
        SeedDeskComponent::Application(ApplicationId::declared("stopwatch"));
    use std::collections::BTreeSet;

    const BUILD: &str = "0123456789abcdef0123456789abcdef01234567";

    fn occurrence(at: u64, frame: u64, elapsed_us: u64) -> FrameOccurrence {
        FrameOccurrence {
            occurred_at_ms: at,
            frame_number: frame,
            process_id: std::process::id(),
            trigger: FrameTrigger::Update,
            view: FrameView::Primary,
            change: if frame == 1 {
                FrameChange::First
            } else {
                FrameChange::Steady
            },
            elapsed_ns: elapsed_us * 1_000,
            cpu_ns: Some(elapsed_us.saturating_sub(1_000) * 1_000),
            budget_ns: period_nanos(60_000),
            refresh_millihertz: 60_000,
            logical_width: 800,
            logical_height: 600,
            scale_percent: 100,
            stages: vec![FrameStageTiming {
                stage: FrameStage::Raster,
                elapsed_ns: elapsed_us.saturating_sub(2_000) * 1_000,
            }],
        }
    }

    fn event(site: FrameSite, at: u64, frame: u64, elapsed_us: u64) -> Event {
        Event {
            site,
            occurrence: occurrence(at, frame, elapsed_us),
        }
    }

    fn stage_array(stages: &[FrameStageTiming]) -> [u64; FrameStage::ALL.len()] {
        let mut elapsed = [0; FrameStage::ALL.len()];
        for stage in stages {
            elapsed[stage.stage.index()] = stage.elapsed_ns;
        }
        elapsed
    }

    fn frame_batch(site: FrameSite, at: u64, samples_us: &[u64]) -> FrameBatch {
        let summary = AtomicFrameSummary::new();
        for sample in samples_us {
            let stages = stage_array(&[FrameStageTiming {
                stage: FrameStage::Raster,
                elapsed_ns: sample.saturating_sub(2_000) * 1_000,
            }]);
            summary.record(
                at,
                sample * 1_000,
                Some(sample.saturating_sub(1_000) * 1_000),
                *sample > 16_666,
                &stages,
            );
        }
        summary.take(site).expect("a frame batch")
    }

    #[test]
    fn deterministic_fixture_keeps_denominator_quantiles_cpu_and_slow_context() {
        let mut fixture = Aggregation::default();
        assert!(fixture.add_frame(
            frame_batch(
                FrameSite::WindowFrame,
                2_000,
                &[1_000, 4_000, 20_000, 40_000]
            ),
            CALCULATOR,
        ));
        assert!(fixture.add_event(event(FrameSite::WindowFrame, 1_000, 3, 20_000), CALCULATOR,));
        assert!(fixture.add_event(event(FrameSite::WindowFrame, 2_000, 4, 40_000), CALCULATOR,));

        let report = fixture.report(CALCULATOR, BUILD, 0, false);
        assert!(report.plausible());
        assert_eq!(report.frames[0].timing.frames, 4);
        assert_eq!(report.frames[0].missed_frames, 2);
        assert!(report.frames[0].timing.quantile_ns(99, 100) >= 40_000_000);
        assert_eq!(report.frames[0].timing.cpu_frames, 4);
        assert_eq!(report.frames[0].timing.cpu_elapsed_ns, 65_000_000);
        assert_eq!(report.findings[0].total_occurrences, 2);
        assert_eq!(report.findings[0].worst.frame_number, 4);
        assert_eq!(
            report.findings[0].worst.dominant_stage(),
            Some(FrameStage::Raster)
        );
    }

    #[test]
    fn a_fault_executable_reports_under_its_fault_identity() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        for build in [
            commit.to_owned(),
            format!("{commit}-dirty"),
            format!("{commit}-fault"),
            format!("{commit}-dirty-fault"),
        ] {
            assert!(valid_build_id(&build), "{build}");
            let mut fixture = Aggregation::default();
            assert!(fixture.add_frame(
                frame_batch(FrameSite::WindowFrame, 2_000, &[1_000, 40_000]),
                CALCULATOR,
            ));
            assert!(
                fixture.report(CALCULATOR, &build, 0, false).plausible(),
                "{build}"
            );
        }
        for build in [
            commit[..39].to_owned(),
            format!("{commit}-fault-dirty"),
            format!("{commit}-fault-fault"),
            format!("{commit}-faulty"),
            "x".repeat(40),
            String::new(),
        ] {
            assert!(!valid_build_id(&build), "{build}");
        }
    }

    #[test]
    fn component_wire_ids_and_legal_sites_are_closed_and_unique() {
        let mut ids = BTreeSet::new();
        let mut pairs = BTreeSet::new();
        for component in [
            SeedDeskComponent::Desktop,
            SeedDeskComponent::Mutator,
            CALCULATOR,
            STOPWATCH,
        ] {
            assert!(ids.insert(component.id().to_owned()));
            let wire = serde_json::to_string(&component).expect("serialize a SeedDesk component");
            assert_eq!(wire, format!("\"{}\"", component.id()));
            assert_eq!(
                serde_json::from_str::<SeedDeskComponent>(&wire).expect("read it back"),
                component
            );
            for site in component.sites() {
                assert!(pairs.insert((component, *site)));
                assert!(component.supports(*site));
            }
        }
        assert!(!SeedDeskComponent::Desktop.supports(FrameSite::WindowFrame));
        assert!(!CALCULATOR.supports(FrameSite::ShellUpdate));
        assert_eq!(
            FrameTrigger::coalesce(Some(FrameTrigger::Keyboard), FrameTrigger::Keyboard),
            FrameTrigger::Keyboard
        );
        assert_eq!(
            FrameTrigger::coalesce(Some(FrameTrigger::Keyboard), FrameTrigger::Pointer),
            FrameTrigger::Coalesced
        );
    }

    #[test]
    fn every_catalog_identifier_is_an_application_and_nothing_else_is() {
        for id in [
            "star-chart",
            "9-lives",
            "a",
            "x1-y2-z3",
            &"a".repeat(MAX_APPLICATION_ID_BYTES),
        ] {
            let component = SeedDeskComponent::from_id(id).expect("a catalog identifier");
            assert!(
                matches!(component, SeedDeskComponent::Application(_)),
                "{id}"
            );
            assert_eq!(component.id(), id);
            assert_eq!(component.sites(), APPLICATION_SITES);
        }
        assert_eq!(
            SeedDeskComponent::from_id("desktop"),
            Some(SeedDeskComponent::Desktop)
        );
        assert_eq!(
            SeedDeskComponent::from_id("mutator"),
            Some(SeedDeskComponent::Mutator)
        );
        for refused in [
            "",
            "Star",
            "star_chart",
            "star--chart",
            "-star",
            "star-",
            "star chart",
            "../../notes/private.txt",
            "caf\u{e9}",
            &"a".repeat(MAX_APPLICATION_ID_BYTES + 1),
        ] {
            assert_eq!(SeedDeskComponent::from_id(refused), None, "{refused:?}");
            assert!(
                serde_json::from_value::<SeedDeskComponent>(serde_json::json!(refused)).is_err(),
                "{refused:?}"
            );
        }
        assert_eq!(ApplicationId::new("desktop"), None);
        assert_eq!(ApplicationId::new("mutator"), None);
    }

    #[test]
    fn the_manifest_names_the_application() {
        assert_eq!(
            manifest_id("schema = 1\nid = \"star-chart\"\ntitle = \"Star Chart\"\n"),
            "star-chart"
        );
        assert_eq!(
            manifest_id("schema = 1\nbinary_id = \"x\"\nid = \"sky-map\"\n"),
            "sky-map"
        );
    }

    #[test]
    fn context_changes_identify_first_resize_scale_refresh_and_steady_frames() {
        let base = FrameContext {
            site: FrameSite::WindowFrame,
            trigger: FrameTrigger::Update,
            view: FrameView::Primary,
            refresh_millihertz: 60_000,
            logical_width: 800,
            logical_height: 600,
            scale_percent: 100,
            monitored: true,
        };
        let encoded = encoded_context(base);
        assert_eq!(context_change(1, 0, encoded), FrameChange::First);
        assert_eq!(context_change(2, encoded, encoded), FrameChange::Steady);
        assert_eq!(
            context_change(
                2,
                encoded,
                encoded_context(FrameContext {
                    logical_width: 900,
                    ..base
                })
            ),
            FrameChange::Resized
        );
        assert_eq!(
            context_change(
                2,
                encoded,
                encoded_context(FrameContext {
                    scale_percent: 175,
                    ..base
                })
            ),
            FrameChange::ScaleChanged
        );
        assert_eq!(
            context_change(
                2,
                encoded,
                encoded_context(FrameContext {
                    refresh_millihertz: 144_000,
                    ..base
                })
            ),
            FrameChange::RefreshChanged
        );
        assert_eq!(
            context_change(
                2,
                encoded,
                encoded_context(FrameContext {
                    logical_width: 900,
                    scale_percent: 175,
                    refresh_millihertz: 144_000,
                    ..base
                })
            ),
            FrameChange::ResizedScaleAndRefreshChanged
        );
    }

    #[test]
    fn the_last_latency_bucket_reports_the_observed_tail_instead_of_understating_it() {
        let batch = frame_batch(FrameSite::WindowFrame, 1_000, &[1_000, 86_400_000_000]);
        assert_eq!(batch.timing.quantile_ns(99, 100), MAX_FRAME_NS);
    }

    #[test]
    fn exactly_one_refresh_period_is_not_a_stall() {
        let refresh = 144_000;
        let budget = refresh_period(refresh);
        assert_eq!(budget.as_nanos(), 6_944_444);
        assert_eq!(duration_ns(budget), period_nanos(refresh));
        assert!(!(budget > refresh_period(refresh)));
        assert!(budget + Duration::from_micros(1) > refresh_period(refresh));
    }

    #[test]
    fn reports_refuse_content_shaped_identity_and_impossible_component_sites() {
        let mut fixture = Aggregation::default();
        fixture.add_frame(
            frame_batch(FrameSite::WindowFrame, 1_000, &[20_000]),
            CALCULATOR,
        );
        fixture.add_event(event(FrameSite::WindowFrame, 1_000, 1, 20_000), CALCULATOR);
        let mut report = fixture.report(CALCULATOR, BUILD, 0, false);
        let mut arbitrary = serde_json::to_value(&report).expect("serialize the fixture report");
        arbitrary["component"] = serde_json::json!("../../notes/private.txt");
        assert!(serde_json::from_value::<StallReport>(arbitrary).is_err());

        report.component = SeedDeskComponent::Desktop;
        assert!(!report.plausible());
        report.component = CALCULATOR;

        let mut foreign_process = report.clone();
        foreign_process.findings[0].recent[0].process_id =
            foreign_process.process_id.saturating_add(1);
        assert!(!foreign_process.plausible());
        foreign_process = report.clone();
        foreign_process.findings[0].worst.process_id = foreign_process.process_id.saturating_add(1);
        assert!(!foreign_process.plausible());

        report.findings[0].recent[0].elapsed_ns = 1;
        assert!(!report.plausible());
    }

    #[test]
    fn a_full_detail_queue_keeps_the_denominator_and_counts_the_missing_context() {
        let shared = Shared::new(1);
        shared.events.lock().expect("the fixture queue").push(event(
            FrameSite::WindowFrame,
            1_000,
            1,
            20_000,
        ));
        let second = occurrence(2_000, 2, 30_000);
        let stages = stage_array(&second.stages);
        shared.record(FrameRecord {
            site: FrameSite::WindowFrame,
            occurred_at_ms: 2_000,
            elapsed_ns: second.elapsed_ns,
            cpu_ns: second.cpu_ns,
            missed: true,
            stage_elapsed_ns: stages,
            occurrence: Some(second.clone()),
        });
        assert_eq!(shared.dropped.load(Ordering::Relaxed), 1);
        let frames = shared.take_frames(CALCULATOR);
        assert_eq!(frames[0].timing.frames, 1);
        assert_eq!(frames[0].missed_frames, 1);
    }

    #[test]
    fn a_detail_may_follow_its_summary_after_the_worker_flips_buffers() {
        let mut fixture = Aggregation::default();
        fixture.add_event(event(FrameSite::WindowFrame, 1_000, 1, 20_000), CALCULATOR);

        let report = fixture.report(CALCULATOR, BUILD, 0, false);
        assert!(report.frames.is_empty());
        assert_eq!(report.findings[0].total_occurrences, 1);
        assert!(report.plausible());
    }

    /// Drives a real `Reporter` and worker using `Ticks` and an in-process transport (avoiding a
    /// real minute wait and shared user socket), returning `(reports, closing_answered)`.
    /// Every `frames` entry except the last is followed by a tick; the last is drawn right before
    /// `drop(reporter)` to simulate window close.
    fn drive_reporter(frames: &[u64]) -> (Vec<StallReport>, bool) {
        let (sent, received) = std::sync::mpsc::channel();
        let ticks = Arc::new(Ticks::default());
        let reporter = Reporter::with_transport(
            STOPWATCH,
            BUILD.to_owned(),
            || None,
            Pace::Ticks(Arc::clone(&ticks)),
            Box::new(move |report| {
                let _ = sent.send(report.clone());
                Ok(())
            }),
        );
        assert!(reporter.worker, "the fixture's worker started");
        let shared = Arc::clone(&reporter.shared);
        let context = FrameContext {
            site: FrameSite::WindowFrame,
            trigger: FrameTrigger::Clock,
            view: FrameView::Primary,
            refresh_millihertz: 60_000,
            logical_width: 400,
            logical_height: 300,
            scale_percent: 100,
            monitored: true,
        };
        let draw = |count: u64| {
            for _ in 0..count {
                drop(reporter.frame(context));
            }
        };
        let (leaving, intervals) = frames.split_last().expect("the fixture draws something");
        let mut reports = Vec::new();
        for &count in intervals {
            draw(count);
            ticks.tick(&shared);
            if count > 0 {
                reports.push(received.recv().expect("the worker reports its interval"));
            }
        }
        draw(*leaving);
        drop(reporter);
        // The worker drops its transport as it ends, which ends this.
        reports.extend(received);
        let answered = *shared.lock_closing() == Closing::Reported;
        (reports, answered)
    }

    fn report_frames(report: &StallReport) -> u64 {
        report.frames.iter().map(|batch| batch.timing.frames).sum()
    }

    #[test]
    fn every_frame_drawn_across_several_intervals_is_reported() {
        // Guards against losing tail frames drawn after the last whole interval when a window
        // closes, which would leave only a fraction of its frames recorded.
        let (reports, answered) = drive_reporter(&[5, 7, 3]);
        assert_eq!(
            reports.iter().map(report_frames).collect::<Vec<_>>(),
            [5, 7, 3],
            "every frame drawn belongs on record by the time the reporter is gone"
        );
        assert_eq!(
            reports
                .iter()
                .map(|report| report.closing)
                .collect::<Vec<_>>(),
            [false, false, true],
            "the last report a leaving component sends says so, or the receiver refuses it"
        );
        assert!(answered);
    }

    #[test]
    fn a_component_leaving_right_after_an_interval_report_sends_no_empty_closing_report() {
        // Guards the boundary where an interval ends right before exit: no empty closing report is
        // sent, yet the worker still answers shutdown so exit doesn't stall for the closing budget.
        let (reports, answered) = drive_reporter(&[5, 0]);
        assert_eq!(reports.len(), 1);
        assert_eq!(report_frames(&reports[0]), 5);
        assert!(!reports[0].closing);
        assert!(answered, "the worker answered the request to leave");
    }

    #[test]
    fn a_session_shorter_than_one_interval_still_reports_every_frame() {
        // Short sessions must flush buffered frames on close rather than reporting only frame 1
        // when the rate-limit interval outlives the window.
        let (reports, answered) = drive_reporter(&[6]);
        assert_eq!(
            reports.len(),
            1,
            "one session inside one interval is one report"
        );
        assert_eq!(
            report_frames(&reports[0]),
            6,
            "a window closed inside one interval still drew 6 frames"
        );
        assert!(reports[0].closing);
        assert!(answered);
    }

    #[test]
    fn a_reporter_with_nothing_to_hand_over_still_leaves_promptly() {
        // Leaving waits for the worker's answer, so a worker that answered
        // only once it had something to send would hold every window that
        // drew nothing for the whole closing budget.
        let (reports, answered) = drive_reporter(&[0]);
        assert!(reports.is_empty(), "there was nothing to report");
        assert!(answered, "the worker answered with nothing to send");
    }

    #[test]
    fn an_unmapped_frame_has_no_guessed_monitor_deadline_or_denominator() {
        // Own the summaries here: a live reporter would both leave a worker
        // behind and race this assertion by draining an incorrectly recorded
        // frame before the test can inspect it.
        let reporter = Reporter {
            component: CALCULATOR,
            thread_cpu_nanoseconds: || None,
            shared: Arc::new(Shared::new(EVENT_QUEUE)),
            frame_numbers: [const { AtomicU64::new(0) }; FrameSite::ALL.len()],
            previous_contexts: [const { AtomicU64::new(0) }; FrameSite::ALL.len()],
            worker: false,
        };
        let context = FrameContext {
            site: FrameSite::WindowFrame,
            trigger: FrameTrigger::Update,
            view: FrameView::Primary,
            refresh_millihertz: 60_000,
            logical_width: 800,
            logical_height: 600,
            scale_percent: 100,
            monitored: false,
        };
        let frame = reporter.frame(context);
        let shared = Arc::clone(&frame.shared);
        drop(frame);
        assert!(shared.take_frames(CALCULATOR).is_empty());
        drop(reporter.frame(FrameContext {
            monitored: true,
            ..context
        }));
        let frames = shared.take_frames(CALCULATOR);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].timing.frames, 1);
    }

    #[test]
    fn a_receiver_running_as_this_account_is_connected() {
        use std::io::Read;
        let (stream, mut receiver) = UnixStream::pair().expect("a socket pair");
        let uid = std::fs::metadata("/proc/self").expect("own uid").uid();
        let mut stream =
            verified_connection(stream, uid, peer_uid).expect("this account's receiver");
        stream.write_all(b"report").expect("send");
        stream.shutdown(std::net::Shutdown::Write).expect("finish");
        let mut received = Vec::new();
        receiver.read_to_end(&mut received).expect("receive");
        assert_eq!(received, b"report");
    }

    #[test]
    fn a_receiver_running_as_another_account_is_refused_before_any_byte() {
        use std::io::Read;
        let (stream, mut receiver) = UnixStream::pair().expect("a socket pair");
        let _copy = stream.try_clone().expect("a second descriptor");
        let error = verified_connection(stream, 1000, |_| Ok(1001))
            .expect_err("another account's receiver");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        // Nonblocking, so a connection left open would fail the read rather
        // than wait: the refusal ended it although a copy of the descriptor
        // is still open, and the receiver saw nothing before its end.
        receiver.set_nonblocking(true).expect("nonblocking");
        assert_eq!(receiver.read(&mut [0; 8]).expect("end of stream"), 0);
    }

    #[test]
    fn unreadable_credentials_refuse_the_connection() {
        use std::io::Read;
        let (stream, mut receiver) = UnixStream::pair().expect("a socket pair");
        let error = verified_connection(stream, 1000, |_| Err(rustix::io::Errno::IO.into()))
            .expect_err("no credentials");
        assert_eq!(
            error.raw_os_error(),
            Some(rustix::io::Errno::IO.raw_os_error())
        );
        receiver.set_nonblocking(true).expect("nonblocking");
        assert_eq!(receiver.read(&mut [0; 8]).expect("end of stream"), 0);
    }

    #[test]
    fn the_declared_report_bounds_fit_the_wire_bound() {
        let occurrence = FrameOccurrence {
            occurred_at_ms: u64::MAX,
            frame_number: u64::MAX,
            process_id: u32::MAX,
            trigger: FrameTrigger::Inspection,
            view: FrameView::VirtualMachine,
            change: FrameChange::RefreshChanged,
            elapsed_ns: MAX_FRAME_NS,
            cpu_ns: Some(MAX_FRAME_NS),
            budget_ns: 1_000_000,
            refresh_millihertz: 1_000_000,
            logical_width: 32_768,
            logical_height: 32_768,
            scale_percent: 800,
            stages: vec![FrameStageTiming {
                stage: FrameStage::Raster,
                elapsed_ns: MAX_FRAME_NS,
            }],
        };
        let timing = FrameDistribution {
            frames: u64::MAX,
            total_elapsed_ns: u64::MAX,
            min_elapsed_ns: 0,
            max_elapsed_ns: MAX_FRAME_NS,
            cpu_ns: u64::MAX,
            cpu_elapsed_ns: u64::MAX,
            cpu_frames: u64::MAX,
            latency_buckets: {
                let mut buckets = vec![0; LATENCY_BUCKETS];
                buckets[LATENCY_BUCKETS - 1] = u64::MAX;
                buckets
            },
            stages: Vec::new(),
        };
        let report = StallReport {
            schema: SCHEMA,
            component: SeedDeskComponent::Mutator,
            build_id: format!("{}-dirty", "f".repeat(40)),
            process_id: u32::MAX,
            sent_at_ms: u64::MAX,
            dropped_observations: u64::MAX,
            closing: true,
            frames: SeedDeskComponent::Mutator
                .sites()
                .iter()
                .map(|site| FrameBatch {
                    site: *site,
                    first_at_ms: u64::MAX,
                    last_at_ms: u64::MAX,
                    missed_frames: u64::MAX,
                    timing: timing.clone(),
                })
                .collect(),
            findings: SeedDeskComponent::Mutator
                .sites()
                .iter()
                .map(|site| StallBatch {
                    site: *site,
                    first_at_ms: u64::MAX,
                    last_at_ms: u64::MAX,
                    total_occurrences: u64::MAX,
                    recent: vec![occurrence.clone(); MAX_RECENT_OCCURRENCES_PER_FINDING],
                    worst: occurrence.clone(),
                })
                .collect(),
        };
        assert!(report.plausible());
        let bytes = serde_json::to_vec(&report).expect("serialize the maximum report");
        assert!(
            bytes.len() <= MAX_REPORT_BYTES,
            "the maximum report is {} bytes, above its {MAX_REPORT_BYTES}-byte wire bound",
            bytes.len()
        );
    }

    #[test]
    fn the_receiver_is_a_socket_file_in_the_accounts_runtime_directory() {
        assert_eq!(
            socket_path(1000),
            Path::new("/run/user/1000/seeddesk-task-manager-frame-stalls-v3")
        );
        let address = socket_address().unwrap();
        let uid = std::fs::metadata("/proc/self").unwrap().uid();
        assert_eq!(address.as_pathname(), Some(socket_path(uid).as_path()));
    }

    #[test]
    fn a_receiver_takes_over_only_a_socket_file_nothing_answers_on() {
        use std::os::unix::fs::DirBuilderExt;
        let directory = std::env::temp_dir().join(format!("stall{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .unwrap();
        let path = directory.join("receiver");
        let first = listen_at(&path).unwrap();
        assert_eq!(
            listen_at(&path).unwrap_err().kind(),
            io::ErrorKind::AddrInUse
        );
        drop(first);
        let second = listen_at(&path).unwrap();
        let _stream = connect(&SocketAddr::from_pathname(&path).unwrap()).unwrap();
        second.accept().unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            listen_at(&directory.join("other")).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        let _ = std::fs::remove_dir_all(&directory);
    }
}
