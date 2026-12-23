//! What this computer's own graphics card, displays and X11 programs showed while SeedDesk was in
//! use, read from the performance record and the account's crash reports.
//!
//! The Release Gate's checks run in virtual machines, which draw without a graphics card, so none
//! of them proves that a picture of the render daemon reaches a real display or that Xwayland
//! keeps buffers in step with a real driver. A desktop in daily use records both. This module only
//! reads those records: it changes no file, decides no check, and answers "nothing recorded" where
//! a file is missing or unreadable.
//!
//! **Attribution.** Only a snapshot's `interval` is ever read, never `session`, which sums every
//! build since the broker started and would credit an older build's work to a newer one. An
//! interval belongs to the build its snapshot names only if nothing was replaced during it: the
//! same run's preceding snapshot names the same builds and no reload ran. Every other interval is
//! left out, and said to be where it holds a failure.
//!
//! **Failures** count at any uptime. One failing interval makes its area a problem, however many
//! good ones stand beside it.

use crate::{build_id_commit, checkout_git_stdout, git_object_id};
use anyhow::{Context, Result};
use seeddesk_core::performance::{
    BrokerFrameReason, Counter, Phase, RendererTransport, BROKER_FRAMES, CURRENT_FILE,
    DAEMON_FRAME, DAEMON_PAGE_FLIPS, HISTORY_FILE, PREVIOUS_HISTORY_FILE, SNAPSHOT_SCHEMA,
};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};

#[cfg(test)]
mod tests;

/// Four times what the broker lets one history file grow to.
const MAX_RECORD_BYTES: u64 = 4 * seeddesk_core::performance::MAX_HISTORY_BYTES;
const MAX_CRASH_SUMMARY_BYTES: u64 = 256 * 1024;
/// The account keeps at most 32 reports; more entries than this are not its own.
const MAX_CRASH_ENTRIES: usize = 4096;
const CRASH_SUMMARY_FILE: &str = "summary.json";

/// What the broker and the renderer each contribute to showing a picture on real hardware.
const BROKER_PATHS: [&str; 5] = [
    "src/compositor/hardware",
    "src/compositor/rendering",
    "crates/seeddesk-render",
    "crates/seeddesk-gpu",
    "crates/seeddesk-core/src/renderer_protocol*",
];
const RENDERER_PATHS: [&str; 4] = [
    "crates/seeddesk-renderer",
    "crates/seeddesk-render",
    "crates/seeddesk-gpu",
    "crates/seeddesk-core/src/renderer_protocol*",
];

/// Kernel drivers that drive no graphics card: virtual machines and bare framebuffers.
const DRIVERS_WITHOUT_HARDWARE: [&str; 15] = [
    "virtio_gpu",
    "vkms",
    "vgem",
    "bochs_drm",
    "bochs",
    "qxl",
    "cirrus",
    "vmwgfx",
    "vboxvideo",
    "hyperv_drm",
    "simpledrm",
    "efidrm",
    "vesadrm",
    "ofdrm",
    "simple_framebuffer",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing recorded says either way.
    #[default]
    NoEvidence,
    Proven,
    Problem,
}

/// Why the broker drew a frame the render daemon should have shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FallbackCause {
    /// A window's picture has a form the daemon cannot take.
    WindowPicture,
    /// The daemon stopped, refused the frame or is not running.
    Renderer,
    /// The display did not take the daemon's finished frame.
    Display,
    /// The desktop's own images, colours or theme did not reach the daemon.
    DesktopPicture,
    /// A reason this Mutator does not know, recorded by another build.
    Unknown,
}

impl FallbackCause {
    /// The cause a snapshot's reason key names; `None` where the broker draws by design.
    fn of(key: &str) -> Option<Self> {
        use BrokerFrameReason as Reason;
        let Some(reason) = Reason::from_key(key) else {
            return Some(Self::Unknown);
        };
        if reason.is_expected() {
            return None;
        }
        Some(match reason {
            Reason::BufferLayout | Reason::BufferFormat | Reason::BufferRefused => {
                Self::WindowPicture
            }
            Reason::DaemonUnavailable
            | Reason::DaemonFailed
            | Reason::DeviceLost
            | Reason::FrameRejected
            | Reason::FrameError => Self::Renderer,
            Reason::SourceColor | Reason::Raster | Reason::Theme => Self::DesktopPicture,
            _ => Self::Display,
        })
    }
}

/// One display over every interval that counts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayEvidence {
    /// The connector as the performance record names it, such as `card1_dp_2`.
    pub output: String,
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: u32,
    /// The daemon's frames whose page flip completed.
    pub flips: u64,
    /// The frames the daemon drew.
    pub drawn: u64,
    /// The frames the broker drew by design.
    pub expected_fallbacks: u64,
    pub unexpected_fallbacks: u64,
    /// The daemon drew for this display and no flip ever showed it.
    pub missing_flips: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphicsEvidence {
    /// The kernel's name for the driver, such as `amdgpu`.
    pub driver: String,
    /// `None` where the broker did not record it.
    pub transport: Option<RendererTransport>,
}

/// Whether the render daemon's pictures reach the displays.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScreensEvidence {
    pub verdict: Verdict,
    pub graphics: Vec<GraphicsEvidence>,
    pub displays: Vec<DisplayEvidence>,
    /// Frames drawn by the broker for a reason that is a defect, by cause.
    pub fallbacks: BTreeMap<FallbackCause, u64>,
    /// Whether the broker counted completed flips at all.
    pub flips_recorded: bool,
}

impl ScreensEvidence {
    pub fn expected_fallbacks(&self) -> u64 {
        self.displays
            .iter()
            .map(|display| display.expected_fallbacks)
            .sum()
    }
}

/// Whether Xwayland hands buffers over with explicit synchronization.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XwaylandEvidence {
    pub verdict: Verdict,
    pub explicit: u64,
    pub implicit: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CrashEvidence {
    pub verdict: Verdict,
    /// Crash reports of this build's broker.
    pub broker: u64,
    /// A start later than anything recorded crashed, so its build never appears above.
    pub later_start: bool,
    /// Frames the broker drew because the render daemon had failed or lost its device. A renderer
    /// writes no crash report of its own, so this is its only trace.
    pub renderer_failures: u64,
    /// Whether the crash reports could be read; an unreadable place is no proof of no crash.
    pub reports_read: bool,
}

/// How the observed build stands to canonical's newest commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Freshness {
    /// Broker, desktop and renderer are all canonical's newest commit.
    Newest,
    /// At least one is another commit. What worked there is no proof for the newest one; these
    /// files, which decide what reaches a display, differ between the two.
    Another { changed: Vec<String> },
    /// The two could not be compared.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedBuild {
    pub broker: String,
    pub generation: String,
    /// The running daemons' builds; empty where none ran or none was recorded.
    pub renderers: Vec<String>,
    pub last_seen_unix_seconds: u64,
    /// How long the intervals that count cover together.
    pub recorded_seconds: u64,
    /// Intervals left out because a build was replaced during them.
    pub left_out: u64,
    /// One of those holds a failure, which may be either build's.
    pub left_out_problem: bool,
    pub freshness: Freshness,
    pub screens: ScreensEvidence,
    pub xwayland: XwaylandEvidence,
    pub crashes: CrashEvidence,
}

impl ObservedBuild {
    pub fn has_problem(&self) -> bool {
        self.left_out_problem
            || [
                self.screens.verdict,
                self.xwayland.verdict,
                self.crashes.verdict,
            ]
            .contains(&Verdict::Problem)
    }
}

/// Why no build was observed on hardware.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Absence {
    #[default]
    NothingRecorded,
    Unreadable,
    /// Every record comes from a machine without a graphics card.
    NoGraphicsCard,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HardwareEvidence {
    Absent(Absence),
    /// The newest build observed on hardware, whatever canonical moved on to.
    Observed(Box<ObservedBuild>),
}

impl Default for HardwareEvidence {
    fn default() -> Self {
        Self::Absent(Absence::NothingRecorded)
    }
}

impl HardwareEvidence {
    pub fn has_problem(&self) -> bool {
        matches!(self, Self::Observed(build) if build.has_problem())
    }
}

/// The part of a performance snapshot this module reads. The record grows without it: unlike the
/// broker's own strict reader, unknown fields pass and absent ones stay absent.
#[derive(Deserialize)]
struct Snapshot {
    schema: u32,
    sequence: u64,
    run_id: String,
    broker_build_id: String,
    generation_build_id: String,
    #[serde(default)]
    generation_candidate_id: String,
    captured_unix_seconds: u64,
    interval_seconds: f64,
    #[serde(default)]
    private: bool,
    graphics: Graphics,
    interval: Interval,
}

#[derive(Clone, Deserialize)]
struct Graphics {
    #[serde(default)]
    devices: Vec<Device>,
    #[serde(default)]
    displays: Vec<Display>,
}

#[derive(Clone, Deserialize)]
struct Device {
    driver: String,
    #[serde(default)]
    renderer: Option<Renderer>,
}

#[derive(Clone, Deserialize)]
struct Renderer {
    transport: RendererTransport,
    #[serde(default)]
    build_id: Option<String>,
}

#[derive(Clone, Deserialize)]
struct Display {
    output: String,
    width: i32,
    height: i32,
    refresh_mhz: u32,
    #[serde(default)]
    device: Option<usize>,
}

#[derive(Deserialize)]
struct Interval {
    #[serde(default)]
    phases: BTreeMap<String, Tally>,
    #[serde(default)]
    counters: BTreeMap<String, u64>,
    #[serde(default)]
    outputs: BTreeMap<String, Tally>,
}

#[derive(Deserialize)]
struct Tally {
    count: u64,
}

#[derive(Clone, Default)]
struct OutputFrames {
    flips: u64,
    drawn: u64,
    /// Frames the broker drew, by the key of their reason.
    broker: BTreeMap<String, u64>,
}

/// One snapshot, reduced to what the evaluation asks of it.
#[derive(Clone)]
struct Record {
    run_id: String,
    sequence: u64,
    broker: String,
    generation: String,
    candidate: String,
    renderers: BTreeSet<String>,
    captured_unix_seconds: u64,
    seconds: f64,
    private: bool,
    reloaded: bool,
    graphics: Graphics,
    outputs: BTreeMap<String, OutputFrames>,
    explicit: u64,
    implicit: u64,
}

fn drives_hardware(driver: &str) -> bool {
    let driver = driver.to_ascii_lowercase().replace('-', "_");
    !driver.is_empty() && !DRIVERS_WITHOUT_HARDWARE.contains(&driver.as_str())
}

impl From<Snapshot> for Record {
    fn from(snapshot: Snapshot) -> Self {
        let counter = |counter: Counter| {
            snapshot
                .interval
                .counters
                .get(counter.name())
                .copied()
                .unwrap_or(0)
        };
        let mut outputs = BTreeMap::<String, OutputFrames>::new();
        for (key, tally) in &snapshot.interval.outputs {
            let Some((output, measured)) = key.split_once('.') else {
                continue;
            };
            if measured == DAEMON_PAGE_FLIPS {
                outputs.entry(output.to_owned()).or_default().flips = tally.count;
            } else if measured == DAEMON_FRAME {
                outputs.entry(output.to_owned()).or_default().drawn = tally.count;
            } else if let Some((BROKER_FRAMES, reason)) = measured.split_once('.') {
                outputs
                    .entry(output.to_owned())
                    .or_default()
                    .broker
                    .insert(reason.to_owned(), tally.count);
            }
        }
        Self {
            explicit: counter(Counter::XwaylandDmabufCommitsExplicit),
            implicit: counter(Counter::XwaylandDmabufCommitsImplicit),
            reloaded: snapshot
                .interval
                .phases
                .contains_key(Phase::GenerationReload.name()),
            renderers: snapshot
                .graphics
                .devices
                .iter()
                .filter_map(|device| device.renderer.as_ref()?.build_id.clone())
                .collect(),
            outputs,
            run_id: snapshot.run_id,
            sequence: snapshot.sequence,
            broker: snapshot.broker_build_id,
            generation: snapshot.generation_build_id,
            candidate: snapshot.generation_candidate_id,
            captured_unix_seconds: snapshot.captured_unix_seconds,
            seconds: snapshot.interval_seconds,
            private: snapshot.private,
            graphics: snapshot.graphics,
        }
    }
}

/// Whether two snapshots' renderers may be one build: the same, or one of them without a running
/// daemon, as before its start and after a crash.
fn renderers_agree(one: &BTreeSet<String>, other: &BTreeSet<String>) -> bool {
    one.is_empty() || other.is_empty() || one == other
}

impl Record {
    fn on_hardware(&self) -> bool {
        self.graphics
            .devices
            .iter()
            .any(|device| drives_hardware(&device.driver))
    }

    /// Whether nothing was replaced during this interval, so all of it is the named builds' work.
    /// `before` is the preceding record, whatever run it is of. A run's first snapshot is taken as
    /// its broker starts, before anything could be replaced.
    fn is_of_one_build(&self, before: Option<&Self>) -> bool {
        if self.reloaded {
            return false;
        }
        if self.sequence <= 1 {
            return true;
        }
        before.is_some_and(|before| {
            before.run_id == self.run_id
                && before.sequence + 1 == self.sequence
                && before.broker == self.broker
                && before.generation == self.generation
                && before.candidate == self.candidate
                && renderers_agree(&before.renderers, &self.renderers)
        })
    }

    fn display(&self, output: &str) -> Option<&Display> {
        self.graphics
            .displays
            .iter()
            .find(|display| display.output == output)
    }

    /// The device `output` hangs on; a record without that link names it only with one device.
    fn device_of(&self, output: &str) -> Option<&Device> {
        match self.display(output).and_then(|display| display.device) {
            Some(index) => self.graphics.devices.get(index),
            None if self.graphics.devices.len() == 1 => self.graphics.devices.first(),
            None => None,
        }
    }

    /// Whether any display hangs on the device at `index`. A second graphics card without one
    /// needs no renderer. A record without that link leaves every device in.
    fn drives_a_display(&self, index: usize) -> bool {
        self.graphics
            .displays
            .iter()
            .any(|display| display.device.is_none_or(|device| device == index))
    }

    /// Whether a frame count of `output` comes from a real display. An unknown device counts:
    /// a failure there must not go unseen.
    fn output_on_hardware(&self, output: &str) -> bool {
        self.device_of(output).map_or_else(
            || self.on_hardware(),
            |device| drives_hardware(&device.driver),
        )
    }

    /// Whether the broker counted completed flips for `output`; an older one did not, and its
    /// silence must not read as no flips.
    fn counts_flips(&self, output: &str) -> bool {
        match self.device_of(output) {
            Some(device) => device.renderer.is_some(),
            None => self
                .graphics
                .devices
                .iter()
                .all(|device| device.renderer.is_some()),
        }
    }

    fn fails_by_itself(&self) -> bool {
        self.implicit > 0
            || self.outputs.iter().any(|(output, frames)| {
                self.output_on_hardware(output)
                    && (frames
                        .broker
                        .iter()
                        .any(|(reason, count)| *count > 0 && FallbackCause::of(reason).is_some())
                        || (self.counts_flips(output) && frames.flips == 0 && frames.drawn >= 2))
            })
    }
}

/// One broker crash report's identity.
#[derive(Clone, Debug, Deserialize)]
struct CrashReport {
    #[serde(default)]
    run_id: String,
    #[serde(default)]
    build_id: String,
    #[serde(default)]
    launch_unix_seconds: u64,
}

#[derive(Clone, Debug, Default)]
struct CrashReports {
    read: bool,
    reports: Vec<CrashReport>,
}

/// Judge `records`, oldest first, for the newest build among them that ran on hardware. The
/// comparison with canonical is the caller's to fill in.
fn evaluate(records: &[Record], crashes: &CrashReports) -> HardwareEvidence {
    let Some(newest) = records.iter().rev().find(|record| record.on_hardware()) else {
        return HardwareEvidence::Absent(if records.is_empty() {
            Absence::NothingRecorded
        } else {
            Absence::NoGraphicsCard
        });
    };
    let is_observed = |record: &Record| {
        record.broker == newest.broker
            && record.generation == newest.generation
            && record.on_hardware()
    };
    // A reload replaces the renderer a little later than the desktop, so the same two builds may
    // first have run with the renderer before.
    let renderers = records
        .iter()
        .rev()
        .filter(|record| is_observed(record))
        .map(|record| &record.renderers)
        .find(|renderers| !renderers.is_empty())
        .cloned()
        .unwrap_or_default();

    let mut screens = ScreensEvidence::default();
    let mut displays = BTreeMap::<String, DisplayEvidence>::new();
    let mut xwayland = XwaylandEvidence::default();
    let mut runs = BTreeSet::new();
    let (mut seconds, mut counted, mut left_out, mut left_out_problem) = (0.0, 0_u64, 0, false);
    let mut renderer_failures = 0;
    // The displays whose one drawn frame had not flipped when the last interval ended.
    let mut waiting = BTreeSet::<String>::new();
    for (index, record) in records.iter().enumerate() {
        let waited = std::mem::take(&mut waiting);
        if !is_observed(record) {
            continue;
        }
        runs.insert(record.run_id.as_str());
        // A private interval is empty by design and says nothing either way.
        if record.private {
            continue;
        }
        let before = index.checked_sub(1).map(|before| &records[before]);
        if !record.is_of_one_build(before) {
            left_out += 1;
            left_out_problem |= record.fails_by_itself();
            continue;
        }
        // All of it is the work of the renderer before, whose failures are its own too.
        if !renderers_agree(&record.renderers, &renderers) {
            left_out += 1;
            continue;
        }
        counted += 1;
        seconds += record.seconds.max(0.0);
        xwayland.explicit += record.explicit;
        xwayland.implicit += record.implicit;
        screens.graphics = record
            .graphics
            .devices
            .iter()
            .enumerate()
            .filter(|(index, device)| {
                drives_hardware(&device.driver) && record.drives_a_display(*index)
            })
            .map(|(_, device)| GraphicsEvidence {
                driver: device.driver.clone(),
                transport: device.renderer.as_ref().map(|renderer| renderer.transport),
            })
            .collect();
        for (output, frames) in &record.outputs {
            if !record.output_on_hardware(output) {
                continue;
            }
            let display = displays.entry(output.clone()).or_default();
            display.output.clone_from(output);
            if let Some(shown) = record
                .display(output)
                .or_else(|| before.and_then(|before| before.display(output)))
            {
                display.width = shown.width;
                display.height = shown.height;
                display.refresh_mhz = shown.refresh_mhz;
            }
            display.flips += frames.flips;
            display.drawn += frames.drawn;
            for (reason, count) in frames.broker.iter().filter(|(_, count)| **count > 0) {
                match FallbackCause::of(reason) {
                    Some(cause) => {
                        display.unexpected_fallbacks += count;
                        *screens.fallbacks.entry(cause).or_default() += count;
                    }
                    None => display.expected_fallbacks += count,
                }
                if matches!(
                    BrokerFrameReason::from_key(reason),
                    Some(BrokerFrameReason::DaemonFailed | BrokerFrameReason::DeviceLost)
                ) {
                    renderer_failures += count;
                }
            }
            if record.counts_flips(output) {
                screens.flips_recorded = true;
                // A display takes its next frame only after the last one flipped, so at most one
                // drawn frame is still on its way when an interval ends.
                if frames.flips == 0 {
                    display.missing_flips |= frames.drawn >= 2 || waited.contains(output);
                    if frames.drawn > 0 {
                        waiting.insert(output.clone());
                    }
                }
            }
        }
        // A frame that never flips leaves its display with nothing more to count.
        for output in waited {
            if !record.outputs.contains_key(&output) && record.display(&output).is_some() {
                if let Some(display) = displays.get_mut(&output) {
                    display.missing_flips = true;
                }
            }
        }
    }
    screens.displays = displays.into_values().collect();
    screens.verdict = if !screens.fallbacks.is_empty()
        || screens.displays.iter().any(|display| display.missing_flips)
    {
        Verdict::Problem
    } else if screens.displays.iter().any(|display| display.flips > 0) {
        Verdict::Proven
    } else {
        Verdict::NoEvidence
    };
    xwayland.verdict = match (xwayland.explicit, xwayland.implicit) {
        (_, 1..) => Verdict::Problem,
        (1.., 0) => Verdict::Proven,
        (0, 0) => Verdict::NoEvidence,
    };

    let broker = crashes
        .reports
        .iter()
        .filter(|report| report.build_id == newest.broker || runs.contains(report.run_id.as_str()))
        .count() as u64;
    let later_start = crashes.reports.iter().any(|report| {
        report.build_id != newest.broker
            && !runs.contains(report.run_id.as_str())
            && report.launch_unix_seconds > newest.captured_unix_seconds
    });
    let crashes = CrashEvidence {
        verdict: if broker > 0 || later_start || renderer_failures > 0 {
            Verdict::Problem
        } else if crashes.read && counted > 0 {
            Verdict::Proven
        } else {
            Verdict::NoEvidence
        },
        broker,
        later_start,
        renderer_failures,
        reports_read: crashes.read,
    };
    HardwareEvidence::Observed(Box::new(ObservedBuild {
        broker: newest.broker.clone(),
        generation: newest.generation.clone(),
        renderers: renderers.into_iter().collect(),
        last_seen_unix_seconds: newest.captured_unix_seconds,
        recorded_seconds: seconds as u64,
        left_out,
        left_out_problem,
        freshness: Freshness::Unknown,
        screens,
        xwayland,
        crashes,
    }))
}

/// Whether `path` can change what reaches a display; a test or a job mapping cannot.
fn changes_behaviour(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name != "tjm.json" && !name.ends_with("tests.rs") && !path.contains("/tests/")
}

/// Compare the observed build with canonical's newest commit, reading Git only.
fn freshness(repository: &Path, build: &ObservedBuild, newest: &str) -> Freshness {
    let generation = std::slice::from_ref(&build.generation);
    let renderers = if build.renderers.is_empty() {
        generation
    } else {
        &build.renderers
    };
    if std::iter::once(&build.broker)
        .chain(generation)
        .chain(renderers)
        .all(|build| build == newest)
    {
        return Freshness::Newest;
    }
    let mut changed = BTreeSet::new();
    let compared = std::iter::once((&build.broker, &BROKER_PATHS[..]))
        .chain(renderers.iter().map(|build| (build, &RENDERER_PATHS[..])))
        .filter(|(build, _)| build.as_str() != newest)
        .try_for_each(|(build, paths)| {
            let commit = git_object_id(build).with_context(|| {
                format!(
                    "{} was built with changes no commit holds",
                    build_id_commit(build).unwrap_or(build)
                )
            })?;
            let mut arguments = vec![
                "diff",
                "--name-only",
                "--no-renames",
                "--no-ext-diff",
                "-z",
                commit,
                newest,
                "--",
            ];
            arguments.extend(paths);
            let listed = checkout_git_stdout(
                repository,
                &arguments,
                "compare the build seen on hardware with canonical",
            )?;
            changed.extend(
                listed
                    .split('\0')
                    .filter(|path| !path.is_empty() && changes_behaviour(path))
                    .map(str::to_owned),
            );
            anyhow::Ok(())
        });
    match compared {
        Ok(()) => Freshness::Another {
            changed: changed.into_iter().collect(),
        },
        Err(_) => Freshness::Unknown,
    }
}

/// What tells one state of a file from another without reading it.
type Stamp = (u64, u64, u64, i64, i64);

fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = fs::symlink_metadata(path).ok()?;
    Some((
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
    ))
}

/// The snapshots of one file; a line that is none, such as one still being written, is skipped.
fn parse_records(bytes: &[u8]) -> Vec<Record> {
    bytes
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Snapshot>(line).ok())
        .filter(|snapshot| snapshot.schema == SNAPSHOT_SCHEMA)
        .map(Record::from)
        .collect()
}

fn read_crash_reports(directory: &Path) -> io::Result<Vec<CrashReport>> {
    let mut reports = Vec::new();
    for entry in fs::read_dir(directory)?.take(MAX_CRASH_ENTRIES) {
        let entry = entry?;
        let name = entry.file_name();
        // Every report's directory is named after the run that crashed, so a report whose summary
        // is missing or damaged still names its run.
        let Some(run) = name
            .to_str()
            .filter(|name| uuid::Uuid::parse_str(name).is_ok())
        else {
            continue;
        };
        let summary = crate::flake_hunt::read_bounded(
            &entry.path().join(CRASH_SUMMARY_FILE),
            MAX_CRASH_SUMMARY_BYTES,
            "a crash report",
        )
        .ok()
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<CrashReport>(&bytes).ok());
        reports.push(CrashReport {
            run_id: run.to_owned(),
            ..summary.unwrap_or(CrashReport {
                run_id: String::new(),
                build_id: String::new(),
                launch_unix_seconds: 0,
            })
        });
    }
    Ok(reports)
}

/// Where the records are.
#[derive(Clone, Debug)]
pub struct Sources {
    pub performance: PathBuf,
    pub reports: PathBuf,
}

impl Sources {
    fn of_session() -> Result<Self> {
        use seeddesk_core::locations::{RuntimeLocations, PERFORMANCE_DIRECTORY, REPORT_DIRECTORY};
        let layout = RuntimeLocations::from_session()?;
        Ok(Self {
            performance: layout.resolve(PERFORMANCE_DIRECTORY),
            reports: layout.resolve(REPORT_DIRECTORY),
        })
    }
}

/// Reads the evidence again and again for an open page. The history grows once a minute and is
/// megabytes long, so a file that did not change is not read again, nor is Git asked twice about
/// the same commits.
#[derive(Default)]
pub struct Reader {
    sources: Option<Sources>,
    files: BTreeMap<&'static str, (Stamp, Arc<Vec<Record>>)>,
    compared: Option<(Vec<String>, String, Freshness)>,
}

impl Reader {
    /// A reader of `sources` in place of the running session's own.
    pub fn over(sources: Sources) -> Self {
        Self {
            sources: Some(sources),
            ..Self::default()
        }
    }

    /// One file's snapshots; `None` where it is missing, an error where it cannot be read.
    fn file(&mut self, directory: &Path, name: &'static str) -> Result<Option<Arc<Vec<Record>>>> {
        let path = directory.join(name);
        // Taken before reading: a file that grows meanwhile is read again next time.
        let stamp = stamp(&path);
        if let Some((known, records)) = self.files.get(name) {
            if Some(*known) == stamp {
                return Ok(Some(records.clone()));
            }
        }
        let Some(bytes) =
            crate::flake_hunt::read_bounded(&path, MAX_RECORD_BYTES, "a performance record")?
        else {
            self.files.remove(name);
            return Ok(None);
        };
        let records = Arc::new(parse_records(&bytes));
        if let Some(stamp) = stamp {
            self.files.insert(name, (stamp, records.clone()));
        }
        Ok(Some(records))
    }

    /// What the records hold now, compared with `canonical`'s newest commit in `repository`.
    pub fn read(&mut self, repository: &Path, canonical: Option<&str>) -> HardwareEvidence {
        let Some(sources) = self.sources.clone().or_else(|| Sources::of_session().ok()) else {
            return HardwareEvidence::default();
        };
        let mut records = Vec::new();
        let mut unreadable = false;
        // `current.json` holds the newest snapshot, which the history repeats a moment later.
        for name in [PREVIOUS_HISTORY_FILE, HISTORY_FILE, CURRENT_FILE] {
            match self.file(&sources.performance, name) {
                Ok(Some(read)) => records.extend(read.iter().cloned()),
                Ok(None) => {}
                Err(_) => unreadable = true,
            }
        }
        let mut seen = BTreeSet::new();
        records.retain(|record: &Record| seen.insert((record.run_id.clone(), record.sequence)));
        if records.is_empty() && unreadable {
            return HardwareEvidence::Absent(Absence::Unreadable);
        }
        let crashes = read_crash_reports(&sources.reports).map_or_else(
            |_| CrashReports::default(),
            |reports| CrashReports {
                read: true,
                reports,
            },
        );
        let mut evidence = evaluate(&records, &crashes);
        if let (HardwareEvidence::Observed(build), Some(newest)) = (&mut evidence, canonical) {
            build.freshness = self.compare(repository, build, newest);
        }
        evidence
    }

    fn compare(&mut self, repository: &Path, build: &ObservedBuild, newest: &str) -> Freshness {
        let builds = [&build.broker, &build.generation]
            .into_iter()
            .chain(&build.renderers)
            .cloned()
            .collect::<Vec<_>>();
        if let Some((known, against, answer)) = &self.compared {
            if *known == builds && against == newest {
                return answer.clone();
            }
        }
        let answer = freshness(repository, build, newest);
        // A failed comparison is asked again: the commit may be fetched meanwhile.
        self.compared =
            (answer != Freshness::Unknown).then(|| (builds, newest.to_owned(), answer.clone()));
        answer
    }
}
