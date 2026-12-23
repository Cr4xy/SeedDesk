//! Always-on performance measurement for the whole SeedDesk session.
//!
//! The broker records how long every phase of its own work takes, counts the
//! events that drive that work, samples what each part of the session costs the
//! machine, and folds the desktop generation's and authenticated applications'
//! self-reported samples into the same picture. Once a minute the accumulated
//! measurements are written to [`crate::system::PERFORMANCE_DIRECTORY`], where they
//! outlive the session and can be read back without a running desktop.
//!
//! # No user content, ever
//!
//! A snapshot is written to a world-readable location and is meant to be handed
//! to whoever is diagnosing the desktop, so it must never carry what the user is
//! doing — only what it costs. That is a structural rule here, not a review
//! habit: every string a snapshot can contain comes from a fixed set the source
//! declares. Window titles, application-supplied names, clipboard contents, file
//! paths, command lines, and process names are all absent by construction:
//!
//! - phase and counter names are `&'static str` constants of [`Phase`] and
//!   [`Counter`];
//! - keyed names are validated against [`valid_sample_name`]; the generation
//!   may only report compile-time constants and applications may only select a
//!   fixed phase whose registry identity the broker prepends;
//! - output names come from the connector the kernel discovered (`eDP-1`);
//! - application names are the generation's own declared registry identities;
//! - every process outside that registry is aggregated into anonymous totals
//!   that name no process and expose no PID.
//!
//! Anything added here must keep that property. A measurement that can only be
//! explained by naming what the user opened does not belong in the snapshot.

use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, AtomicU8, Ordering},
        Mutex, OnceLock,
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::{bail, Context, Result};
use seeddesk_ui_contract::ApplicationPhase;
use serde::{Deserialize, Serialize};

use crate::application_frames::{ApplicationFrames, ApplicationFramesReport, FrameObservation};
use crate::application_performance_protocol::interactions::{InteractionBatch, InteractionReport};
use crate::application_performance_protocol::operations::{
    OperationBatch, OperationDistribution, Operations,
};
use crate::application_performance_protocol::{ApplicationProcessRole, ApplicationProcessRoleRoot};

pub mod background_io;
mod snapshot_worker;
pub mod stall_watch;
pub use background_io::{BackgroundIoReport, BackgroundIoSampler};
pub use snapshot_worker::SnapshotWorker;

/// Version 8 omits flip_cadence when a display's vblank counter does not advance; readers must not
/// treat absence as zero presentations.
pub const SNAPSHOT_SCHEMA: u32 = 8;

/// A separate bound keeps interaction distributions from multiplying the
/// ordinary phase groups by window, build, view or model size.
const MAX_INTERACTION_GROUPS: usize = 64;

/// Every registered application, and the one key everything else shares.
const MAX_APPLICATION_FRAME_GROUPS: usize = crate::desktop_protocol::MAX_APPLICATIONS + 1;

pub const SNAPSHOT_INTERVAL: Duration = Duration::from_secs(60);

/// Env override for snapshot cadence (used by fast automated runs that outpace the 60s default);
/// validated and clamped so it cannot create a busy loop or starve snapshots.
pub const SNAPSHOT_INTERVAL_ENV: &str = "SEEDDESK_PERFORMANCE_SNAPSHOT_SECONDS";
pub const MIN_SNAPSHOT_INTERVAL_SECONDS: u64 = 1;
pub const MAX_SNAPSHOT_INTERVAL_SECONDS: u64 = 3_600;

/// Poll tick for snapshot completion (unannounced) and cadence re-reads so runtime capture windows
/// take effect immediately instead of waiting up to 60s; 100ms keeps jitter under 10% of the 1s min
/// cadence.
pub const SNAPSHOT_TICK: Duration = Duration::from_millis(100);

/// Capture interval bounds: 1s floor avoids `/proc` scan overhead distorting timing (10Hz would
/// outweigh the stall) while still isolating 50-500ms stalls from 60s averages.
pub const MIN_CAPTURE_INTERVAL_SECONDS: u64 = MIN_SNAPSHOT_INTERVAL_SECONDS;
pub const MAX_CAPTURE_INTERVAL_SECONDS: u64 = 60;
/// Max capture window before reverting to normal cadence: history rotates at `MAX_HISTORY_BYTES`
/// with one retired file, so 5 min of 1s snapshots trades away the oldest retained session minutes.
pub const MAX_CAPTURE_WINDOW_SECONDS: u64 = 300;

/// One bounded request to record faster than this session's ordinary cadence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureWindow {
    pub interval: Duration,
    pub duration: Duration,
}

impl CaptureWindow {
    /// Validates an explicit capture request and returns an error if out of bounds, unlike
    /// `snapshot_interval_from` which silently falls back on env typos so env errors never disable
    /// recording.
    pub fn declared(interval_seconds: u64, window_seconds: u64) -> Result<Self> {
        if !(MIN_CAPTURE_INTERVAL_SECONDS..=MAX_CAPTURE_INTERVAL_SECONDS)
            .contains(&interval_seconds)
        {
            bail!(
                "a capture window records every {MIN_CAPTURE_INTERVAL_SECONDS} to \
                 {MAX_CAPTURE_INTERVAL_SECONDS} seconds, not every {interval_seconds}"
            );
        }
        if !(interval_seconds..=MAX_CAPTURE_WINDOW_SECONDS).contains(&window_seconds) {
            bail!(
                "a capture window lasts from its own interval up to \
                 {MAX_CAPTURE_WINDOW_SECONDS} seconds, not {window_seconds}"
            );
        }
        Ok(Self {
            interval: Duration::from_secs(interval_seconds),
            duration: Duration::from_secs(window_seconds),
        })
    }
}

/// Cached once at startup because the cadence is installed on an event-loop timer, ensuring callers
/// and the timer never disagree.
#[must_use]
pub fn snapshot_interval() -> Duration {
    static RESOLVED: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *RESOLVED
        .get_or_init(|| snapshot_interval_from(std::env::var_os(SNAPSHOT_INTERVAL_ENV).as_deref()))
}

/// Falls back to `SNAPSHOT_INTERVAL` on unreadable, empty, non-numeric, or out-of-range env values
/// so a typo never stops diagnostic recording.
#[must_use]
pub fn snapshot_interval_from(declared: Option<&std::ffi::OsStr>) -> Duration {
    let Some(declared) = declared.and_then(|value| value.to_str()) else {
        return SNAPSHOT_INTERVAL;
    };
    let declared = declared.trim();
    let Ok(seconds) = declared.parse::<u64>() else {
        return SNAPSHOT_INTERVAL;
    };
    if !(MIN_SNAPSHOT_INTERVAL_SECONDS..=MAX_SNAPSHOT_INTERVAL_SECONDS).contains(&seconds) {
        return SNAPSHOT_INTERVAL;
    }
    Duration::from_secs(seconds)
}

/// The newest snapshot, replaced atomically, so a reader always sees a complete
/// document.
pub const CURRENT_FILE: &str = "current.json";
pub const HISTORY_FILE: &str = "history.jsonl";
/// The history file that rotation retired, kept so a rotation never loses the
/// minutes right before the interesting one.
pub const PREVIOUS_HISTORY_FILE: &str = "history.previous.jsonl";

/// History rotates at this size, so the directory holds at most twice this plus
/// one current snapshot however long a session runs.
pub const MAX_HISTORY_BYTES: u64 = 8 * 1024 * 1024;

/// Snapshot files are deliberately world-readable: reading what the desktop
/// costs is not a privilege, and a Mutator chat runs as the desktop user.
const SNAPSHOT_FILE_MODE: u32 = 0o644;
/// The directory itself is world-readable and world-traversable for the same
/// reason, and root-owned because only the broker may write it.
const SNAPSHOT_DIRECTORY_MODE: u32 = 0o755;

/// Default cap for keyed groups (app-backed groups scale in `KeyedGroup::max_names`); groups stop
/// accepting new names at the cap and report refusals so truncation is never mistaken for
/// completeness.
const MAX_ORDINARY_KEYED_NAMES: usize = 64;

pub const MAX_GENERATION_SAMPLES: usize = 32;
/// The longest keyed sample name. Sixty-four bytes of application ID plus the
/// longest fixed application phase suffix fit without truncation.
pub const MAX_SAMPLE_NAME_BYTES: usize = 80;

/// Phases nest, so their totals overlap and must not be summed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Phase {
    LoopDispatch,
    ClientFlush,
    /// Reaping and reconciling application processes and their windows. The
    /// frames a client's own damage then asks for are not part of this; they
    /// are `FrameRender`, timed where they happen.
    WindowMaintenance,
    /// Sampling and publishing the bounded machine-wide cgroup network map.
    /// This runs on the compositor loop, so its tail matters even when the
    /// packet-counting programs themselves stay cheap.
    NetworkAccounting,
    /// One libinput event on the dedicated pointer thread through publishing its position; never
    /// renders, so frame cost cannot leak in and it must stay far below the mouse reporting
    /// interval.
    InputEvent,
    /// Applies a loop turn's batch of pointer-thread observations (motion, buttons, round trips,
    /// crossed-output frames); counted per loop turn carrying input rather than per event.
    InputDeliver,
    GenerationEvent,
    GenerationKey,
    GenerationRestore,
    GenerationHello,
    GenerationEncode,
    /// Writing a request and waiting for the response line: the pipe, the
    /// scheduler, and the generation's own work, without either side's JSON.
    GenerationTransfer,
    GenerationDecode,
    StateSnapshot,
    StateValidate,
    StateApply,
    /// Reconciling canonical windows with the ones the generation returned:
    /// geometry, presentation, stacking order, and keyboard focus. Nested
    /// inside `StateApply`.
    StateWindows,
    /// Moving the canonical pointer and re-resolving what it is over. Nested
    /// inside `StateApply`.
    StatePointer,
    /// Diffs returned scene/pointer to mark dirty outputs (decision only; resulting `FrameRender`
    /// is timed separately, though still inside `StateApply`).
    StateDamage,
    ActionHandle,
    FrameCompose,
    /// Renders changed shell composition into a cached texture (paid on shell changes, not per
    /// frame); compare with `frame_draw` for uncached fallback draws.
    ShellRepaint,
    FrameRender,
    FrameSubmit,
    /// Pre-draw phase at start of `FramePaint`: walks elements for geometry/occlusion, tests
    /// hardware planes (including buffer allocs/atomic tests), and binds target buffer; isolates
    /// list/planning cost from `FrameDraw`.
    FramePlan,
    /// Renderer share inside `FrameSubmit` (damage tracking, plane assignment, drawing, driver
    /// wait); frames with no damage stop after this.
    FramePaint,
    /// Summed element draw time inside `FramePaint`; accumulated rather than spanned (too frequent,
    /// so no `cpu_ms`), leaving `FramePaint` minus `FrameDraw` as renderer bookkeeping.
    FrameDraw,
    /// End of `FramePaint` after the last element draws: GPU flush, fence acquisition, and
    /// atomic-commit clip list; time here is driver wait that simplifying the desktop cannot
    /// reduce.
    FrameFinish,
    /// Queueing a painted frame for scanout: the atomic DRM commit alone.
    /// Nested inside `FrameSubmit`, and reached only by a frame that had
    /// damage to show.
    FrameQueue,
    /// One completed page flip, including the frame callbacks it sends.
    PageFlip,
    FrameCallbacks,
    /// The once-a-second wall-clock tick, including its generation round trip.
    WallClockTick,
    /// Generation-requested wake-up including its round trip; measures animation loop cost and
    /// stays empty when the desktop is idle.
    DesktopWake,
    StorePersist,
    /// Copying and hashing a published generation on the bounded preparation
    /// worker. This is deliberately outside the compositor event loop.
    GenerationSnapshot,
    /// Copying and hashing the candidate's executables into the broker's
    /// private snapshot. Nested inside `GenerationSnapshot`; a wall time far
    /// above its CPU time is a disk that could not keep up.
    GenerationSnapshotCopy,
    /// Asking every copied application its build identity. Nested inside
    /// `GenerationSnapshot`; the probes are short processes run a few at a
    /// time, so this is what starting them costs.
    GenerationSnapshotIdentity,
    /// Comparing the snapshot with the executables the active generation
    /// runs. Nested inside `GenerationSnapshot`; it reads only until the first
    /// difference, so a revision that changes the desktop worker costs little.
    GenerationSnapshotCompare,
    GenerationReload,
    ApplicationSpawn,
    /// Composes and delivers one capture-stream frame on the displays' shared renderer at the
    /// stream's own rate, reflecting screen-recording cost on the live session.
    CaptureFrame,
    PerformanceSnapshot,
    /// Copying the broker-owned context on the event loop; no process or file I/O.
    PerformanceContext,
    PerformanceDrain,
    PerformanceSample,
    PerformanceReport,
    PerformanceEncode,
    PerformancePublish,
    PerformanceHistory,
    /// Copies/links a bundled executable into the active registry (startup copies; reloads lease
    /// snapshot inodes); runs in a child process, so thread CPU time excludes the copy work.
    ApplicationRegistryCopy,
    /// Reading one active registry executable's build identity, or verifying
    /// its prepared snapshot identity. Thread CPU excludes the probe child.
    ApplicationRegistryIdentity,
    /// Loading Vulkan drivers, enumerating and ranking render adapters, and
    /// refreshing the session's GPU launch environment.
    GpuPolicyRefresh,
    /// Prepares all scene GPU programs across all rendering devices before state changes; steady
    /// state is a lookup, while theme switches pay shader compilation here (broken down in
    /// `gpu_programs`).
    GpuProgramPrepare,
}

impl Phase {
    /// Every phase, in declaration order. The array index is the storage slot.
    pub const ALL: [Self; 53] = [
        Self::LoopDispatch,
        Self::ClientFlush,
        Self::WindowMaintenance,
        Self::NetworkAccounting,
        Self::InputEvent,
        Self::InputDeliver,
        Self::GenerationEvent,
        Self::GenerationKey,
        Self::GenerationRestore,
        Self::GenerationHello,
        Self::GenerationEncode,
        Self::GenerationTransfer,
        Self::GenerationDecode,
        Self::StateSnapshot,
        Self::StateValidate,
        Self::StateApply,
        Self::StateWindows,
        Self::StatePointer,
        Self::StateDamage,
        Self::ActionHandle,
        Self::FrameCompose,
        Self::ShellRepaint,
        Self::FrameRender,
        Self::FrameSubmit,
        Self::FramePlan,
        Self::FramePaint,
        Self::FrameDraw,
        Self::FrameFinish,
        Self::FrameQueue,
        Self::PageFlip,
        Self::FrameCallbacks,
        Self::WallClockTick,
        Self::DesktopWake,
        Self::StorePersist,
        Self::GenerationSnapshot,
        Self::GenerationSnapshotCopy,
        Self::GenerationSnapshotIdentity,
        Self::GenerationSnapshotCompare,
        Self::GenerationReload,
        Self::ApplicationSpawn,
        Self::CaptureFrame,
        Self::PerformanceSnapshot,
        Self::PerformanceContext,
        Self::PerformanceDrain,
        Self::PerformanceSample,
        Self::PerformanceReport,
        Self::PerformanceEncode,
        Self::PerformancePublish,
        Self::PerformanceHistory,
        Self::ApplicationRegistryCopy,
        Self::ApplicationRegistryIdentity,
        Self::GpuPolicyRefresh,
        Self::GpuProgramPrepare,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::LoopDispatch => "loop_dispatch",
            Self::ClientFlush => "client_flush",
            Self::WindowMaintenance => "window_maintenance",
            Self::NetworkAccounting => "network_accounting",
            Self::InputEvent => "input_event",
            Self::InputDeliver => "input_deliver",
            Self::GenerationEvent => "generation_event",
            Self::GenerationKey => "generation_key",
            Self::GenerationRestore => "generation_restore",
            Self::GenerationHello => "generation_hello",
            Self::GenerationEncode => "generation_encode",
            Self::GenerationTransfer => "generation_transfer",
            Self::GenerationDecode => "generation_decode",
            Self::StateSnapshot => "state_snapshot",
            Self::StateValidate => "state_validate",
            Self::StateApply => "state_apply",
            Self::StateWindows => "state_windows",
            Self::StatePointer => "state_pointer",
            Self::StateDamage => "state_damage",
            Self::ActionHandle => "action_handle",
            Self::FrameCompose => "frame_compose",
            Self::ShellRepaint => "shell_repaint",
            Self::FrameRender => "frame_render",
            Self::FrameSubmit => "frame_submit",
            Self::FramePlan => "frame_plan",
            Self::FramePaint => "frame_paint",
            Self::FrameDraw => "frame_draw",
            Self::FrameFinish => "frame_finish",
            Self::FrameQueue => "frame_queue",
            Self::PageFlip => "page_flip",
            Self::FrameCallbacks => "frame_callbacks",
            Self::WallClockTick => "wall_clock_tick",
            Self::DesktopWake => "desktop_wake",
            Self::StorePersist => "store_persist",
            Self::GenerationSnapshot => "generation_snapshot",
            Self::GenerationSnapshotCopy => "generation_snapshot_copy",
            Self::GenerationSnapshotIdentity => "generation_snapshot_identity",
            Self::GenerationSnapshotCompare => "generation_snapshot_compare",
            Self::GenerationReload => "generation_reload",
            Self::ApplicationSpawn => "application_spawn",
            Self::CaptureFrame => "capture_frame",
            Self::PerformanceSnapshot => "performance_snapshot",
            Self::PerformanceContext => "performance_context",
            Self::PerformanceDrain => "performance_drain",
            Self::PerformanceSample => "performance_sample",
            Self::PerformanceReport => "performance_report",
            Self::PerformanceEncode => "performance_encode",
            Self::PerformancePublish => "performance_publish",
            Self::PerformanceHistory => "performance_history",
            Self::ApplicationRegistryCopy => "application_registry_copy",
            Self::ApplicationRegistryIdentity => "application_registry_identity",
            Self::GpuPolicyRefresh => "gpu_policy_refresh",
            Self::GpuProgramPrepare => "gpu_program_prepare",
        }
    }

    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Counter {
    InputEvents,
    /// Raw pointer motion events, before coalescing.
    PointerMotions,
    /// Pointer motions dropped because a newer position arrived before the
    /// pending one had been delivered. A large share here means the mouse is
    /// outrunning the frame, which is exactly what coalescing exists for.
    PointerMotionsCoalesced,
    PointerButtons,
    PointerButtonsDelivered,
    /// Button transitions held back from the seat: swallowed by a modal
    /// generation plane, or taken whole by a client's press trigger.
    PointerButtonsClaimed,
    PointerButtonsUnfocused,
    /// Scroll events libinput reported, wheel and touchpad alike. This is what
    /// the hand did; the three counts below say where each of those scrolls
    /// went, and together they account for this one.
    PointerScrolls,
    PointerScrollsDelivered,
    /// Scrolls a modal generation plane swallowed at the point they arrived
    /// at, which is the promise a modal tool makes: the client underneath
    /// keeps drawing its hover but cannot be scrolled while the tool is open.
    PointerScrollsClaimed,
    /// Scrolls dropped for lack of seat pointer focus; unlike motion, scrolls often arrive with a
    /// stationary pointer, so a high ratio to `pointer_scrolls` signals a stale pointer route.
    PointerScrollsUnfocused,
    KeyboardEvents,
    GenerationRequests,
    GenerationRequestBytes,
    GenerationResponseBytes,
    GenerationFailures,
    FramesQueued,
    /// Frames composed that carried no damage and produced no flip.
    FramesEmpty,
    /// Render attempts skipped because the output was still awaiting a flip or
    /// had nothing to redraw.
    FramesSkipped,
    /// Frames whose whole render took longer than the refresh period of the
    /// display showing it. This is the count that says the desktop is not
    /// reaching its refresh rate, and it is a share of `FramesQueued`.
    FramesOverBudget,
    /// Frames the renderer could not hand the kernel a fence for, so nothing
    /// but the CPU can wait for the GPU to finish them. On such a frame the
    /// driver's own wait lands inside `frame_paint` and reads as work.
    FramesUnfenced,
    /// Frames whose damage covered the whole display, making cost scale with display size
    /// regardless of element or rect counts.
    FramesFullRepaint,
    /// Hardware-plane scanout bypasses: full primary frame (`FramesScannedOut`), element overlay
    /// (`FramesOverlayPlaned`), and cursor plane (`FramesCursorPlaned`; << `FramesQueued` during
    /// motion means cursor moves force repaints).
    FramesScannedOut,
    FramesOverlayPlaned,
    FramesCursorPlaned,
    /// Total render elements considered across composed frames; divide by frames to see scene
    /// complexity (e.g. anti-aliased shell art) behind an over-budget `frame_paint`.
    RenderElements,
    /// Actual element draws requested across composed frames; compare with `RenderElements` for
    /// culling effectiveness and `frame_draw` for per-draw cost.
    RenderDraws,
    /// Device pixels those draws covered, summed over the damage each one was
    /// given. A pixel drawn by two elements counts once for each, because that
    /// is what the renderer pays; this is fill, not screen area.
    RenderPixelsDrawn,
    /// Scene elements the generation declared, summed over every state it
    /// returned. Divided by `state_apply`'s count this is how large the
    /// composed desktop currently is, which is what opening shell UI grows.
    SceneElements,
    /// Scene runs whose colour or box differed from the frame before, summed
    /// over every frame composed. Against `SceneElements` this is how much of
    /// the desktop one event actually changes.
    SceneRunsChanged,
    /// Coalesced damage rects from `SceneRunsChanged`; renderer walks this list repeatedly
    /// (shaping, clearing, clipping elements), so compare with `SceneRunsChanged` for coalescing
    /// ratio.
    SceneDamageRects,
    /// The area of those rectangles. Against `SceneDamageRects` it is what
    /// coalescing cost: merging two rectangles removes one from every list the
    /// renderer walks and adds the gap between them to the fill.
    SceneDamagePixels,
    /// Same three damage metrics for the pointer cursor element alone, split out so ~100 moving
    /// anti-aliased arrow runs do not drown scene metrics (2 rects per move = old and new bounds).
    CursorRunsChanged,
    CursorDamageRects,
    CursorDamagePixels,
    /// Damage rects the renderer passed back to the scene to repaint, after renderer shaping and
    /// buffer-age damage from prior frames.
    FrameDamageRects,
    /// The area of those rectangles: how much of the display one frame
    /// actually repaints, against the `scanout_pixels` it could.
    FrameDamagePixels,
    PageFlips,
    /// Vblanks completed without a flip while damage was already pending at the previous flip;
    /// mid-gap arrivals are excluded so idle vblanks are never miscounted as misses.
    VblanksMissed,
    SurfaceCommits,
    /// DMA-BUF commits with a linux-drm-syncobj acquire point, split by wait outcome so
    /// already-signaled points are not mistaken for unsynchronized commits.
    DmabufCommitsExplicit,
    ExplicitAcquireAlreadySignaled,
    ExplicitAcquireWaits,
    ExplicitAcquireFallbackWaits,
    ExplicitAcquireWaitSetupFailures,
    /// DMA-BUF commits without an explicit acquire point, and the result of
    /// polling the buffer's planes for an implicit read fence.
    DmabufCommitsImplicit,
    /// Poll-ready cannot distinguish a signalled implicit fence from a buffer with no fence (NVIDIA
    /// attaches none).
    ImplicitAcquirePollReady,
    ImplicitAcquireWaits,
    ImplicitAcquireWaitSetupFailures,
    /// Explicit/implicit DMA-BUF split for SeedDesk's own Xwayland servers; SeedDesk builds
    /// Xwayland with `linux-drm-syncobj-v1`, so implicit commits mean a fallback that can leave X11
    /// windows showing stale frames on fence-less drivers.
    XwaylandDmabufCommitsExplicit,
    XwaylandDmabufCommitsImplicit,
    /// Surface trees considered while routing frame callbacks. Kept apart
    /// from `FrameCallbacks`, which counts the actual `wl_callback.done`
    /// events drained from those trees.
    FrameCallbackTreesVisited,
    FrameCallbacks,
    FrameCallbacksWithFlip,
    /// Frame callbacks drained via no-damage frames instead of a page flip so waiting clients do
    /// not stall; compare with `frames_empty` to see timer-paced vs vblank-paced client drawing.
    FrameCallbacksWithoutFlip,
    /// Empty-frame timers invalidated because a real page flip supplied the
    /// callback first. A stale timer must never drain a callback the client
    /// requested in response to that flip.
    IdleFrameCallbackTimersCancelled,
    /// Pending callbacks deliberately left for a surface tree's selected
    /// output instead of being drained by another output the tree overlaps.
    CrossOutputFrameCallbacksSuppressed,
    /// Presentation-time feedback completed from a DRM page-flip event, or
    /// discarded because its commit never reached one.
    PresentationFeedbackPresented,
    PresentationFeedbackDiscarded,
    /// Generation or application samples refused because they were malformed
    /// or their keyed group was full.
    SamplesRefused,
    /// Capture frames streamed vs dropped because the consumer fell behind; capture never blocks
    /// the compositor loop on the encoder, so drops appear as repeated frames in recordings.
    CaptureFramesStreamed,
    CaptureFramesDropped,
    /// Desktop work folded into an already-queued unsent generation request, valid because each
    /// request reads live desktop state at send time.
    DesktopWorkCoalesced,
    /// Extra catch-up wake-ups sent ahead of input or client events when animation wakes lag by a
    /// refresh or more; none are sent while idle.
    DesktopWakesCaughtUp,
    /// Backdrop blur recomputes vs cached reuses; rising `BackdropBlurs` under a static veil means
    /// something behind it (e.g. clock or app) keeps changing, forcing full-display blurs.
    BackdropBlurs,
    BackdropBlursKept,
    /// Frames painted on a device without GPU timing (software renderer or GLES lacking timer
    /// queries), leaving `gpu_passes` and output `.gpu` empty; see `graphics.devices[].gpu_timing`.
    GpuTimingsUnavailable,
    /// Driver disjoint events (power-state change, context switch, counter wrap) where pending GPU
    /// timings were discarded rather than published.
    GpuTimingsDisjoint,
    /// GPU program compiles, failures, and cache hits; hits increment only when declared programs
    /// change (e.g. theme switch), not on steady-state answers.
    GpuProgramsCompiled,
    GpuProgramCacheHits,
    GpuProgramCompileFailures,
    /// Intervals during which the lock screen, machine lock, or administrator
    /// password prompt held the keyboard. Counted directly in session totals
    /// without merging interval measurements.
    PrivateIntervals,
}

impl Counter {
    pub const ALL: [Self; 72] = [
        Self::InputEvents,
        Self::PointerMotions,
        Self::PointerMotionsCoalesced,
        Self::PointerButtons,
        Self::PointerButtonsDelivered,
        Self::PointerButtonsClaimed,
        Self::PointerButtonsUnfocused,
        Self::PointerScrolls,
        Self::PointerScrollsDelivered,
        Self::PointerScrollsClaimed,
        Self::PointerScrollsUnfocused,
        Self::KeyboardEvents,
        Self::GenerationRequests,
        Self::GenerationRequestBytes,
        Self::GenerationResponseBytes,
        Self::GenerationFailures,
        Self::FramesQueued,
        Self::FramesEmpty,
        Self::FramesSkipped,
        Self::FramesOverBudget,
        Self::FramesUnfenced,
        Self::FramesFullRepaint,
        Self::FramesScannedOut,
        Self::FramesOverlayPlaned,
        Self::FramesCursorPlaned,
        Self::RenderElements,
        Self::RenderDraws,
        Self::RenderPixelsDrawn,
        Self::SceneElements,
        Self::SceneRunsChanged,
        Self::SceneDamageRects,
        Self::SceneDamagePixels,
        Self::CursorRunsChanged,
        Self::CursorDamageRects,
        Self::CursorDamagePixels,
        Self::FrameDamageRects,
        Self::FrameDamagePixels,
        Self::PageFlips,
        Self::VblanksMissed,
        Self::SurfaceCommits,
        Self::DmabufCommitsExplicit,
        Self::ExplicitAcquireAlreadySignaled,
        Self::ExplicitAcquireWaits,
        Self::ExplicitAcquireFallbackWaits,
        Self::ExplicitAcquireWaitSetupFailures,
        Self::DmabufCommitsImplicit,
        Self::ImplicitAcquirePollReady,
        Self::ImplicitAcquireWaits,
        Self::ImplicitAcquireWaitSetupFailures,
        Self::XwaylandDmabufCommitsExplicit,
        Self::XwaylandDmabufCommitsImplicit,
        Self::FrameCallbackTreesVisited,
        Self::FrameCallbacks,
        Self::FrameCallbacksWithFlip,
        Self::FrameCallbacksWithoutFlip,
        Self::IdleFrameCallbackTimersCancelled,
        Self::CrossOutputFrameCallbacksSuppressed,
        Self::PresentationFeedbackPresented,
        Self::PresentationFeedbackDiscarded,
        Self::SamplesRefused,
        Self::CaptureFramesStreamed,
        Self::CaptureFramesDropped,
        Self::DesktopWorkCoalesced,
        Self::DesktopWakesCaughtUp,
        Self::BackdropBlurs,
        Self::BackdropBlursKept,
        Self::GpuTimingsUnavailable,
        Self::GpuTimingsDisjoint,
        Self::GpuProgramsCompiled,
        Self::GpuProgramCacheHits,
        Self::GpuProgramCompileFailures,
        Self::PrivateIntervals,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::InputEvents => "input_events",
            Self::PointerMotions => "pointer_motions",
            Self::PointerMotionsCoalesced => "pointer_motions_coalesced",
            Self::PointerButtons => "pointer_buttons",
            Self::PointerButtonsDelivered => "pointer_buttons_delivered",
            Self::PointerButtonsClaimed => "pointer_buttons_claimed",
            Self::PointerButtonsUnfocused => "pointer_buttons_unfocused",
            Self::PointerScrolls => "pointer_scrolls",
            Self::PointerScrollsDelivered => "pointer_scrolls_delivered",
            Self::PointerScrollsClaimed => "pointer_scrolls_claimed",
            Self::PointerScrollsUnfocused => "pointer_scrolls_unfocused",
            Self::KeyboardEvents => "keyboard_events",
            Self::GenerationRequests => "generation_requests",
            Self::GenerationRequestBytes => "generation_request_bytes",
            Self::GenerationResponseBytes => "generation_response_bytes",
            Self::GenerationFailures => "generation_failures",
            Self::DesktopWorkCoalesced => "desktop_work_coalesced",
            Self::DesktopWakesCaughtUp => "desktop_wakes_caught_up",
            Self::FramesQueued => "frames_queued",
            Self::FramesEmpty => "frames_empty",
            Self::FramesSkipped => "frames_skipped",
            Self::FramesOverBudget => "frames_over_budget",
            Self::FramesUnfenced => "frames_unfenced",
            Self::FramesFullRepaint => "frames_full_repaint",
            Self::FramesScannedOut => "frames_scanned_out",
            Self::FramesOverlayPlaned => "frames_overlay_planed",
            Self::FramesCursorPlaned => "frames_cursor_planed",
            Self::RenderElements => "render_elements",
            Self::RenderDraws => "render_draws",
            Self::RenderPixelsDrawn => "render_pixels_drawn",
            Self::SceneElements => "scene_elements",
            Self::SceneRunsChanged => "scene_runs_changed",
            Self::SceneDamageRects => "scene_damage_rects",
            Self::SceneDamagePixels => "scene_damage_pixels",
            Self::CursorRunsChanged => "cursor_runs_changed",
            Self::CursorDamageRects => "cursor_damage_rects",
            Self::CursorDamagePixels => "cursor_damage_pixels",
            Self::FrameDamageRects => "frame_damage_rects",
            Self::FrameDamagePixels => "frame_damage_pixels",
            Self::PageFlips => "page_flips",
            Self::VblanksMissed => "vblanks_missed",
            Self::SurfaceCommits => "surface_commits",
            Self::DmabufCommitsExplicit => "dmabuf_commits_explicit",
            Self::ExplicitAcquireAlreadySignaled => "explicit_acquire_already_signaled",
            Self::ExplicitAcquireWaits => "explicit_acquire_waits",
            Self::ExplicitAcquireFallbackWaits => "explicit_acquire_fallback_waits",
            Self::ExplicitAcquireWaitSetupFailures => "explicit_acquire_wait_setup_failures",
            Self::DmabufCommitsImplicit => "dmabuf_commits_implicit",
            Self::ImplicitAcquirePollReady => "implicit_acquire_poll_ready",
            Self::ImplicitAcquireWaits => "implicit_acquire_waits",
            Self::ImplicitAcquireWaitSetupFailures => "implicit_acquire_wait_setup_failures",
            Self::XwaylandDmabufCommitsExplicit => "xwayland_dmabuf_commits_explicit",
            Self::XwaylandDmabufCommitsImplicit => "xwayland_dmabuf_commits_implicit",
            Self::FrameCallbackTreesVisited => "frame_callback_trees_visited",
            Self::FrameCallbacks => "frame_callbacks",
            Self::FrameCallbacksWithFlip => "frame_callbacks_with_flip",
            Self::FrameCallbacksWithoutFlip => "frame_callbacks_without_flip",
            Self::IdleFrameCallbackTimersCancelled => "idle_frame_callback_timers_cancelled",
            Self::CrossOutputFrameCallbacksSuppressed => "cross_output_frame_callbacks_suppressed",
            Self::PresentationFeedbackPresented => "presentation_feedback_presented",
            Self::PresentationFeedbackDiscarded => "presentation_feedback_discarded",
            Self::SamplesRefused => "samples_refused",
            Self::CaptureFramesStreamed => "capture_frames_streamed",
            Self::CaptureFramesDropped => "capture_frames_dropped",
            Self::BackdropBlurs => "backdrop_blurs",
            Self::BackdropBlursKept => "backdrop_blurs_kept",
            Self::GpuTimingsUnavailable => "gpu_timings_unavailable",
            Self::GpuTimingsDisjoint => "gpu_timings_disjoint",
            Self::GpuProgramsCompiled => "gpu_programs_compiled",
            Self::GpuProgramCacheHits => "gpu_program_cache_hits",
            Self::GpuProgramCompileFailures => "gpu_program_compile_failures",
            Self::PrivateIntervals => "private_intervals",
        }
    }

    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Measures end-to-end wait gaps rather than phase time (catching syscalls/gaps between phases);
/// each stall is only armed when work is owed so idle desktops never trigger false stalls, and uses
/// single-word atomics to survive session-ending freezes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stall {
    /// Top-of-turn to top-of-turn loop period (unlike `loop_dispatch`, includes inter-turn gaps);
    /// because the loop wakes on its dispatch timeout even when idle, large values prove the broker
    /// stalled.
    LoopTurn,
    /// Pointer motion to cursor-plane presentation on the pointer's current output; abandoned
    /// unrecorded if the cursor is hidden or moves to another output so unseen cursors never report
    /// stalls (also per `<output>.cursor_plane`).
    CursorPlane,
    /// Flip-to-flip delay for frames already queued at the previous flip; needs no working vblank
    /// counter, is only armed when work is owed, and pairs with `presentation_intervals`.
    FrameWait,
    /// Queue wait before sending to the single-flight desktop generation; high wait despite fast
    /// generation answers means the broker loop is blocked elsewhere (recording, frame, or slow
    /// answer).
    DesktopWorkWait,
}

impl Stall {
    /// Every stall, in declaration order. The array index is the storage slot.
    pub const ALL: [Self; 4] = [
        Self::LoopTurn,
        Self::CursorPlane,
        Self::FrameWait,
        Self::DesktopWorkWait,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::LoopTurn => "loop_turn",
            Self::CursorPlane => "cursor_plane",
            Self::FrameWait => "frame_wait",
            Self::DesktopWorkWait => "desktop_work_wait",
        }
    }

    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum KeyedGroup {
    /// Per-output frame work, keyed by the connector name.
    Output,
    Generation,
    /// App launch-to-visible wait keyed by `<application id>.<stage>`; unlike phases, this includes
    /// the app's own startup (broker share is `application_spawn`).
    ApplicationLaunch,
    /// Work an authenticated application measured in its own event loop,
    /// keyed by `<application id>.<fixed phase>`.
    ApplicationWork,
    /// Inter-frame presentation interval per connector on the broker's own clock, remaining valid
    /// when the display's vblank counter is broken.
    PresentationInterval,
    /// Shader compile wall time keyed by fixed `GpuProgramKind` only; theme shader source and
    /// digests are never recorded.
    GpuProgram,
}

impl KeyedGroup {
    pub const ALL: [Self; 6] = [
        Self::Output,
        Self::Generation,
        Self::ApplicationLaunch,
        Self::ApplicationWork,
        Self::PresentationInterval,
        Self::GpuProgram,
    ];

    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[must_use]
    pub const fn max_names(self) -> usize {
        match self {
            // Each display's broker-drawn frames are counted by reason, and the
            // render daemon's completed flips, beside its ordinary measurements.
            Self::Output => {
                MAX_ORDINARY_KEYED_NAMES
                    + BROKER_FRAME_DISPLAYS * (BrokerFrameReason::ALL.len() + 1)
            }
            Self::Generation => MAX_GENERATION_SAMPLES,
            // Registered apps plus installed desktop entries, with four stages.
            Self::ApplicationLaunch => (crate::desktop_protocol::MAX_APPLICATIONS + 256) * 4,
            Self::ApplicationWork => {
                crate::desktop_protocol::MAX_APPLICATIONS * ApplicationPhase::ALL.len()
            }
            Self::PresentationInterval => MAX_ORDINARY_KEYED_NAMES,
            Self::GpuProgram => GpuProgramKind::ALL.len(),
        }
    }
}

macro_rules! broker_frame_reasons {
    ($($(#[$doc:meta])* $variant:ident => $key:literal,)+) => {
        /// Closed vocabulary for why the broker drew a frame instead of the render daemon, logged
        /// under `<output>.broker_frames.<key>` without untrusted names.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub enum BrokerFrameReason {
            $($(#[$doc])* $variant,)+
        }

        impl BrokerFrameReason {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            #[must_use]
            pub const fn key(self) -> &'static str {
                match self {
                    $(Self::$variant => $key,)+
                }
            }

            /// The reason a snapshot's key names; `None` for one this build does not know.
            #[must_use]
            pub fn from_key(key: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|reason| reason.key() == key)
            }
        }
    };
}

broker_frame_reasons! {
    /// The display cannot scan out a daemon swapchain at all.
    NotScannedOut => "not_scanned_out",
    /// KMS refused this daemon swapchain, which is not offered again.
    SwapchainRefused => "swapchain_refused",
    SwapchainWithoutFramebuffers => "swapchain_without_framebuffers",
    /// The desktop declared no retained scene to draw.
    NoScene => "no_scene",
    /// The daemon needs a full scene before it can draw another frame.
    SceneReset => "scene_reset",
    /// No daemon runs on this device in this render mode, or it was given up.
    DaemonUnavailable => "daemon_unavailable",
    DaemonStarting => "daemon_starting",
    DaemonFailed => "daemon_failed",
    /// Preparing or submitting the frame failed in the broker.
    FrameError => "frame_error",
    /// A fullscreen client buffer may go straight to KMS.
    DirectScanout => "direct_scanout",
    /// The daemon's copied frames are not shown in this render mode.
    UploadNotShown => "upload_not_shown",
    /// The daemon's copied frame could not be shown.
    UploadFailed => "upload_failed",
    /// The display's colour resources are not ready.
    OutputColor => "output_color",
    /// Colour management needs what this daemon or plane cannot do.
    ColorManaged => "color_managed",
    HeldDesktop => "held_desktop",
    BrokerNotice => "broker_notice",
    Magnified => "magnified",
    Mirrored => "mirrored",
    /// The display is rotated or flipped.
    Rotated => "rotated",
    WindowEffect => "window_effect",
    WindowDeform => "window_deform",
    WindowFitted => "window_fitted",
    /// A run of the shell's art is faded, scaled, moved, bent or drawn
    /// through an effect, as a window's title bar is while the window opens,
    /// closes or flies: the daemon draws the art only where it was composed.
    ShellArtPresented => "shell_art_presented",
    /// A shown surface's buffer is rotated or flipped.
    SurfaceTransform => "surface_transform",
    /// More surfaces are shown than one daemon frame holds.
    TooManySurfaces => "too_many_surfaces",
    /// A shown DMA-BUF has a layout the daemon did not list as importable.
    BufferLayout => "buffer_layout",
    /// A shown shared-memory buffer has a format the daemon cannot read.
    BufferFormat => "buffer_format",
    /// The daemon was asked to import a shown buffer and refused.
    BufferRefused => "buffer_refused",
    /// A source colour description could not be given to the daemon.
    SourceColor => "source_color",
    /// A desktop image could not be given to the daemon.
    Raster => "raster",
    /// The theme could not be given to the daemon.
    Theme => "theme",
    NoCursorPlane => "no_cursor_plane",
    /// A screen effect bends the pointer with the screen.
    CursorBent => "cursor_bent",
    /// The pointer's playful effects draw around it: a falling-asleep
    /// pointer's letters, a dizzy one's stars or a comet's tail, which the
    /// broker plays and the daemon's frame does not hold.
    PointerEffects => "pointer_effects",
    /// The desktop's particle emitters are in flight, typing sparks or a
    /// theme's flourishes: the broker simulates their particles and the
    /// daemon's frame cannot draw an emitter.
    SceneParticles => "scene_particles",
    /// The desktop's own arrow could not be put on the cursor plane.
    CursorArrow => "cursor_arrow",
    /// A client cursor needs a colour transform.
    CursorColor => "cursor_color",
    CursorSubsurfaces => "cursor_subsurfaces",
    /// A client cursor is no shared-memory image.
    CursorBuffer => "cursor_buffer",
    /// A client cursor does not fit the cursor plane, or is scaled on it.
    CursorSize => "cursor_size",
    /// The cursor plane's buffers could not be made or written.
    CursorPlane => "cursor_plane",
    /// The display cannot hold a frame off glass until it is drawn.
    NoFence => "no_fence",
    FrameRejected => "frame_rejected",
    DeviceLost => "device_lost",
    FlipRefused => "flip_refused",
    FlipBusy => "flip_busy",
    DisplayGone => "display_gone",
}

impl BrokerFrameReason {
    /// Whether the broker draws this frame by design: what is shown needs it, or the moment
    /// passes by itself. Every other reason means the daemon's frame should have reached the
    /// display and did not.
    #[must_use]
    pub const fn is_expected(self) -> bool {
        match self {
            // What the desktop shows is the broker's to draw.
            Self::NoScene
            | Self::DirectScanout
            | Self::HeldDesktop
            | Self::BrokerNotice
            | Self::Magnified
            | Self::Mirrored
            | Self::Rotated
            | Self::WindowEffect
            | Self::WindowDeform
            | Self::WindowFitted
            | Self::ShellArtPresented
            | Self::SurfaceTransform
            | Self::TooManySurfaces
            | Self::ColorManaged
            | Self::CursorBent
            | Self::PointerEffects
            | Self::SceneParticles
            | Self::CursorColor
            | Self::CursorSubsurfaces
            | Self::CursorBuffer
            | Self::CursorSize
            // Passing moments: a start, a display still being set up or going away.
            | Self::SceneReset
            | Self::DaemonStarting
            | Self::OutputColor
            | Self::FlipBusy
            | Self::DisplayGone => true,
            Self::NotScannedOut
            | Self::SwapchainRefused
            | Self::SwapchainWithoutFramebuffers
            | Self::DaemonUnavailable
            | Self::DaemonFailed
            | Self::FrameError
            | Self::UploadNotShown
            | Self::UploadFailed
            | Self::BufferLayout
            | Self::BufferFormat
            | Self::BufferRefused
            | Self::SourceColor
            | Self::Raster
            | Self::Theme
            | Self::NoCursorPlane
            | Self::CursorArrow
            | Self::CursorPlane
            | Self::NoFence
            | Self::FrameRejected
            | Self::DeviceLost
            | Self::FlipRefused => false,
        }
    }
}

/// What follows a display's name in the `outputs` key counting the render daemon's frames whose
/// page flip completed on it. `daemon_frame` counts frames drawn, which proves no flip.
pub const DAEMON_PAGE_FLIPS: &str = "daemon_page_flips";
/// What follows a display's name in the `outputs` key counting frames the daemon drew.
pub const DAEMON_FRAME: &str = "daemon_frame";
/// What stands between a display's name and a [`BrokerFrameReason`] key in `outputs`.
pub const BROKER_FRAMES: &str = "broker_frames";

/// The displays whose broker-drawn frames and daemon page flips are counted
/// without taking names from the group's other measurements.
const BROKER_FRAME_DISPLAYS: usize = 8;

/// GPU-timed pass work complementing CPU phases (what `frame_finish` and unfenced `frame_paint`
/// wait for).
/// Closed vocabulary: theme programs are timed under the pass they draw in, never their own names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum GpuPass {
    /// The shell's own art: shaped boxes, retained shell textures and the
    /// shell art drawn into a frame.
    Shell,
    /// Client windows' surfaces drawn as they stand, or moved and scaled by
    /// a presentation.
    Windows,
    /// Composing what stands behind a frosted backdrop and blurring it, and
    /// drawing a blur a backdrop kept.
    BackdropBlur,
    /// A theme's full-screen effect: composing the display and drawing it
    /// through the effect's program.
    ScreenEffect,
    LivingBackground,
    Particles,
    /// Taking a frame through the display's colour pipeline: a physical SDR
    /// transform or the colour-managed working space's output encoding.
    ColorTransform,
    /// Composing one frame of a desktop capture stream.
    Capture,
}

impl GpuPass {
    /// Every pass, in declaration order. The array index is the storage slot.
    pub const ALL: [Self; 8] = [
        Self::Shell,
        Self::Windows,
        Self::BackdropBlur,
        Self::ScreenEffect,
        Self::LivingBackground,
        Self::Particles,
        Self::ColorTransform,
        Self::Capture,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Windows => "windows",
            Self::BackdropBlur => "backdrop_blur",
            Self::ScreenEffect => "screen_effect",
            Self::LivingBackground => "living_background",
            Self::Particles => "particles",
            Self::ColorTransform => "color_transform",
            Self::Capture => "capture",
        }
    }

    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Fixed shader compilation keys for snapshots; theme programs are grouped by kind so source text,
/// hashes, and origin repositories never enter the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum GpuProgramKind {
    ShapedBox,
    Particle,
    BackdropBlur,
    ScreenEffect,
    LivingBackground,
    RetainedShell,
    ColorTransform,
    ColorEncoding,
}

impl GpuProgramKind {
    pub const ALL: [Self; 8] = [
        Self::ShapedBox,
        Self::Particle,
        Self::BackdropBlur,
        Self::ScreenEffect,
        Self::LivingBackground,
        Self::RetainedShell,
        Self::ColorTransform,
        Self::ColorEncoding,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::ShapedBox => "shaped_box",
            Self::Particle => "particle",
            Self::BackdropBlur => "backdrop_blur",
            Self::ScreenEffect => "screen_effect",
            Self::LivingBackground => "living_background",
            Self::RetainedShell => "retained_shell",
            Self::ColorTransform => "color_transform",
            Self::ColorEncoding => "color_encoding",
        }
    }
}

/// Sub-buckets per power of two (~25% resolution, separating 1 ms from 4 ms at low cost).
/// Values below 4 are exact so the same shape counts refresh periods and nanoseconds.
const SUB_BUCKET_BITS: u32 = 2;
const SUB_BUCKETS: u64 = 1 << SUB_BUCKET_BITS;
/// Covers durations below 2^40 ns, a little over eighteen minutes. Anything
/// longer is counted in the last bucket, and `max_ns` still reports it exactly.
const BUCKETS: usize = 160;

#[must_use]
fn bucket_index(value: u64) -> usize {
    if value < SUB_BUCKETS {
        return usize::try_from(value).expect("a value below four fits usize");
    }
    let octave = u64::from(63 - value.leading_zeros());
    let sub = (value >> (octave - u64::from(SUB_BUCKET_BITS))) - SUB_BUCKETS;
    let index = (octave - u64::from(SUB_BUCKET_BITS) + 1) * SUB_BUCKETS + sub;
    usize::try_from(index)
        .unwrap_or(BUCKETS - 1)
        .min(BUCKETS - 1)
}

/// The largest value a bucket holds, used as the reported quantile. Every
/// quantile is therefore an upper bound on the true one, never an
/// understatement.
#[must_use]
fn bucket_upper_value(index: usize) -> u64 {
    let index = u64::try_from(index).expect("a bucket index fits u64");
    if index < SUB_BUCKETS {
        return index;
    }
    let octave = index / SUB_BUCKETS + u64::from(SUB_BUCKET_BITS) - 1;
    let sub = index % SUB_BUCKETS;
    let shift = octave - u64::from(SUB_BUCKET_BITS);
    let low = (SUB_BUCKETS + sub) << shift;
    low + (1 << shift) - 1
}

/// The value at or below which `fraction` of a histogram's samples fall,
/// rounded up to the enclosing bucket and never above the exact maximum the
/// distribution kept beside its buckets.
#[must_use]
fn bucket_quantile(buckets: &[u64; BUCKETS], count: u64, maximum: u64, fraction: f64) -> u64 {
    if count == 0 {
        return 0;
    }
    let rank = (fraction * count as f64).ceil().max(1.0);
    let mut seen = 0_u64;
    for (index, bucket) in buckets.iter().enumerate() {
        seen = seen.saturating_add(*bucket);
        if seen as f64 >= rank {
            return bucket_upper_value(index).min(maximum);
        }
    }
    maximum
}

/// A phase's accumulated durations, kept as raw histogram state so intervals can
/// be folded into a session total without losing quantiles.
#[derive(Clone, Debug)]
pub struct Measurement {
    count: u64,
    total_ns: u64,
    min_ns: u64,
    max_ns: u64,
    cpu_ns: u64,
    /// How many samples carried one. A phase timed by accumulation rather than
    /// by a span has none, and reports no `cpu_ms` at all rather than a zero
    /// that would read as time spent waiting.
    cpu_samples: u64,
    buckets: [u64; BUCKETS],
}

impl Measurement {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            count: 0,
            total_ns: 0,
            min_ns: u64::MAX,
            max_ns: 0,
            cpu_ns: 0,
            cpu_samples: 0,
            buckets: [0; BUCKETS],
        }
    }

    pub fn record(&mut self, nanoseconds: u64) {
        self.record_with_cpu(nanoseconds, None);
    }

    fn record_with_cpu(&mut self, nanoseconds: u64, cpu_nanoseconds: Option<u64>) {
        if let Some(cpu_nanoseconds) = cpu_nanoseconds {
            self.cpu_ns = self.cpu_ns.saturating_add(cpu_nanoseconds);
            self.cpu_samples = self.cpu_samples.saturating_add(1);
        }
        self.count = self.count.saturating_add(1);
        self.total_ns = self.total_ns.saturating_add(nanoseconds);
        self.min_ns = self.min_ns.min(nanoseconds);
        self.max_ns = self.max_ns.max(nanoseconds);
        let bucket = &mut self.buckets[bucket_index(nanoseconds)];
        *bucket = bucket.saturating_add(1);
    }

    pub fn merge(&mut self, other: &Self) {
        self.count = self.count.saturating_add(other.count);
        self.total_ns = self.total_ns.saturating_add(other.total_ns);
        self.min_ns = self.min_ns.min(other.min_ns);
        self.max_ns = self.max_ns.max(other.max_ns);
        self.cpu_ns = self.cpu_ns.saturating_add(other.cpu_ns);
        self.cpu_samples = self.cpu_samples.saturating_add(other.cpu_samples);
        for (slot, added) in self.buckets.iter_mut().zip(other.buckets.iter()) {
            *slot = slot.saturating_add(*added);
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[must_use]
    fn quantile_ns(&self, fraction: f64) -> u64 {
        bucket_quantile(&self.buckets, self.count, self.max_ns, fraction)
    }

    #[must_use]
    pub fn report(&self) -> PhaseReport {
        PhaseReport {
            count: self.count,
            total_ms: milliseconds(self.total_ns),
            mean_ms: self
                .total_ns
                .checked_div(self.count)
                .map_or(0.0, milliseconds),
            p50_ms: milliseconds(self.quantile_ns(0.50)),
            p90_ms: milliseconds(self.quantile_ns(0.90)),
            p99_ms: milliseconds(self.quantile_ns(0.99)),
            min_ms: milliseconds(if self.count == 0 { 0 } else { self.min_ns }),
            max_ms: milliseconds(self.max_ns),
            cpu_ms: (self.cpu_samples != 0).then(|| milliseconds(self.cpu_ns)),
        }
    }
}

impl Default for Measurement {
    fn default() -> Self {
        Self::new()
    }
}

#[must_use]
fn milliseconds(nanoseconds: u64) -> f64 {
    nanoseconds as f64 / 1_000_000.0
}

/// A keyed measurement, without the histogram a fixed phase can afford.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tally {
    count: u64,
    total_ns: u64,
    max_ns: u64,
}

impl Tally {
    pub fn record(&mut self, nanoseconds: u64) {
        self.count = self.count.saturating_add(1);
        self.total_ns = self.total_ns.saturating_add(nanoseconds);
        self.max_ns = self.max_ns.max(nanoseconds);
    }

    pub fn merge(&mut self, other: Self) {
        self.count = self.count.saturating_add(other.count);
        self.total_ns = self.total_ns.saturating_add(other.total_ns);
        self.max_ns = self.max_ns.max(other.max_ns);
    }

    #[must_use]
    pub fn report(self) -> TallyReport {
        TallyReport {
            count: self.count,
            total_ms: milliseconds(self.total_ns),
            mean_ms: self
                .total_ns
                .checked_div(self.count)
                .map_or(0.0, milliseconds),
            max_ms: milliseconds(self.max_ns),
        }
    }
}

/// Flip-to-flip intervals in display refresh periods (hardware vblank counter, kernel connector
/// name; no screen content) to compare cadence across refresh rates.
/// Standard buckets keep 1..=7 periods exact and >7 at quarter-octave resolution.
#[derive(Clone, Debug)]
pub struct CadenceDistribution {
    /// Flip-to-flip intervals measured. One fewer than the frames they came
    /// from, because the first presented frame follows nothing.
    intervals: u64,
    periods: u64,
    max: u64,
    buckets: [u64; BUCKETS],
}

impl CadenceDistribution {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            intervals: 0,
            periods: 0,
            max: 0,
            buckets: [0; BUCKETS],
        }
    }

    /// Adds one interval. A gap of no periods at all is not an interval
    /// between two presented frames, so the floor is one refresh.
    pub fn record(&mut self, periods: u64) {
        let periods = periods.max(1);
        self.intervals = self.intervals.saturating_add(1);
        self.periods = self.periods.saturating_add(periods);
        self.max = self.max.max(periods);
        let bucket = &mut self.buckets[bucket_index(periods)];
        *bucket = bucket.saturating_add(1);
    }

    pub fn merge(&mut self, other: &Self) {
        self.intervals = self.intervals.saturating_add(other.intervals);
        self.periods = self.periods.saturating_add(other.periods);
        self.max = self.max.max(other.max);
        for (slot, added) in self.buckets.iter_mut().zip(other.buckets.iter()) {
            *slot = slot.saturating_add(*added);
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.intervals == 0
    }

    #[must_use]
    fn quantile(&self, fraction: f64) -> u64 {
        bucket_quantile(&self.buckets, self.intervals, self.max, fraction)
    }

    #[must_use]
    pub fn report(&self) -> FlipCadenceReport {
        FlipCadenceReport {
            intervals: self.intervals,
            periods: self.periods,
            skipped_periods: self.periods.saturating_sub(self.intervals),
            // An interval of exactly one refresh lands in the bucket that
            // holds only the value one, so this share is exact rather than
            // a quantile's upper bound.
            on_clock: self.buckets[bucket_index(1)],
            mean_periods: if self.intervals == 0 {
                0.0
            } else {
                self.periods as f64 / self.intervals as f64
            },
            p50_periods: self.quantile(0.50),
            p90_periods: self.quantile(0.90),
            p99_periods: self.quantile(0.99),
            max_periods: self.max,
        }
    }
}

impl Default for CadenceDistribution {
    fn default() -> Self {
        Self::new()
    }
}

/// Duration reported by the desktop generation (broker enforces only shape and bounds).
/// `name` must be a compile-time constant, never derived from windows, clients, or user input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenerationSample {
    pub name: String,
    pub count: u64,
    pub total_ns: u64,
    pub max_ns: u64,
}

/// Validates keyed measurement names against a narrow charset (lowercase, digits, `_`, `-`, `.`) to
/// keep keys machine-readable and prevent paths, titles, or sentences from leaking.
#[must_use]
pub fn valid_sample_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_SAMPLE_NAME_BYTES
        && name.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || character == '_'
                || matches!(character, '.' | '-')
        })
}

/// Normalizes broker-discovered hardware/kernel names (e.g. connectors) into valid snapshot keys.
/// Never use on generation-declared names—normalizing them would hide mistakes
/// [`valid_sample_name`] must catch.
#[must_use]
pub fn normalized_key(name: &str) -> String {
    let key = name
        .chars()
        .take(MAX_SAMPLE_NAME_BYTES)
        .map(|character| {
            let character = character.to_ascii_lowercase();
            if character.is_ascii_lowercase() || character.is_ascii_digit() || character == '.' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if key.is_empty() {
        "unnamed".to_owned()
    } else {
        key
    }
}

/// One phase's complete aggregate, recorded and drained under the same guard.
/// No guard crosses merging, reporting, tracing or file writing.
struct LockedMeasurement(Mutex<Measurement>);

impl LockedMeasurement {
    const fn new() -> Self {
        Self(Mutex::new(Measurement::new()))
    }

    fn record(&self, nanoseconds: u64, cpu_nanoseconds: Option<u64>) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_with_cpu(nanoseconds, cpu_nanoseconds);
    }

    fn take(&self) -> Measurement {
        std::mem::take(
            &mut *self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

#[derive(Clone, Debug)]
pub struct Measurements {
    phases: Vec<Measurement>,
    stalls: Vec<Measurement>,
    gpu_passes: Vec<Measurement>,
    counters: Vec<u64>,
    keyed: Vec<BTreeMap<String, Tally>>,
    flip_cadence: BTreeMap<String, CadenceDistribution>,
    /// Each display's own share of [`Stall::CursorPlane`].
    cursor_planes: BTreeMap<String, Measurement>,
    interactions: BTreeMap<String, InteractionBatch>,
    operations: BTreeMap<String, Operations>,
    application_frames: BTreeMap<String, ApplicationFrames>,
}

impl Measurements {
    #[must_use]
    pub fn new() -> Self {
        Self {
            phases: vec![Measurement::new(); Phase::ALL.len()],
            stalls: vec![Measurement::new(); Stall::ALL.len()],
            gpu_passes: vec![Measurement::new(); GpuPass::ALL.len()],
            counters: vec![0; Counter::ALL.len()],
            keyed: vec![BTreeMap::new(); KeyedGroup::ALL.len()],
            flip_cadence: BTreeMap::new(),
            cursor_planes: BTreeMap::new(),
            interactions: BTreeMap::new(),
            operations: BTreeMap::new(),
            application_frames: BTreeMap::new(),
        }
    }

    pub fn merge(&mut self, other: &Self) {
        for (key, added) in &other.operations {
            if let Some(existing) = self.operations.get_mut(key) {
                existing.merge(added);
            } else if self.operations.len() < MAX_INTERACTION_GROUPS {
                self.operations.insert(key.clone(), added.clone());
            } else {
                self.counters[Counter::SamplesRefused.index()] =
                    self.counters[Counter::SamplesRefused.index()].saturating_add(1);
            }
        }
        for (key, added) in &other.interactions {
            if let Some(existing) = self.interactions.get_mut(key) {
                existing.merge(added);
            } else if self.interactions.len() < MAX_INTERACTION_GROUPS {
                self.interactions.insert(key.clone(), added.clone());
            } else {
                self.counters[Counter::SamplesRefused.index()] =
                    self.counters[Counter::SamplesRefused.index()].saturating_add(1);
            }
        }
        for (slot, added) in self.phases.iter_mut().zip(other.phases.iter()) {
            slot.merge(added);
        }
        for (slot, added) in self.stalls.iter_mut().zip(other.stalls.iter()) {
            slot.merge(added);
        }
        for (slot, added) in self.gpu_passes.iter_mut().zip(other.gpu_passes.iter()) {
            slot.merge(added);
        }
        for (slot, added) in self.counters.iter_mut().zip(other.counters.iter()) {
            *slot = slot.saturating_add(*added);
        }
        let mut refused = 0_u64;
        for (name, added) in &other.application_frames {
            if let Some(existing) = self.application_frames.get_mut(name) {
                existing.merge(added);
            } else if self.application_frames.len() < MAX_APPLICATION_FRAME_GROUPS {
                self.application_frames.insert(name.clone(), added.clone());
            } else {
                refused = refused.saturating_add(1);
            }
        }
        for (name, added) in &other.flip_cadence {
            if let Some(existing) = self.flip_cadence.get_mut(name) {
                existing.merge(added);
            } else if self.flip_cadence.len() < MAX_ORDINARY_KEYED_NAMES {
                self.flip_cadence.insert(name.clone(), added.clone());
            } else {
                refused = refused.saturating_add(1);
            }
        }
        for (name, added) in &other.cursor_planes {
            if let Some(existing) = self.cursor_planes.get_mut(name) {
                existing.merge(added);
            } else if self.cursor_planes.len() < MAX_ORDINARY_KEYED_NAMES {
                self.cursor_planes.insert(name.clone(), added.clone());
            } else {
                refused = refused.saturating_add(1);
            }
        }
        for (index, (slot, added)) in self.keyed.iter_mut().zip(other.keyed.iter()).enumerate() {
            let limit = KeyedGroup::ALL[index].max_names();
            for (name, tally) in added {
                if let Some(existing) = slot.get_mut(name) {
                    existing.merge(*tally);
                } else if slot.len() < limit {
                    slot.insert(name.clone(), *tally);
                } else {
                    // Count each rejected already-batched keyed entry as a refusal so hitting a
                    // session-wide cardinality limit can never look like a complete record.
                    refused = refused.saturating_add(1);
                }
            }
        }
        self.counters[Counter::SamplesRefused.index()] =
            self.counters[Counter::SamplesRefused.index()].saturating_add(refused);
    }

    #[must_use]
    pub fn report(&self) -> MeasurementReport {
        let phases = Phase::ALL
            .iter()
            .filter(|phase| !self.phases[phase.index()].is_empty())
            .map(|phase| (phase.name().to_owned(), self.phases[phase.index()].report()))
            .collect();
        let stalls = Stall::ALL
            .iter()
            .filter(|stall| !self.stalls[stall.index()].is_empty())
            .map(|stall| (stall.name().to_owned(), self.stalls[stall.index()].report()))
            .chain(self.cursor_planes.iter().map(|(output, measured)| {
                (
                    format!("{output}.{}", Stall::CursorPlane.name()),
                    measured.report(),
                )
            }))
            .collect();
        let gpu_passes = GpuPass::ALL
            .iter()
            .filter(|pass| !self.gpu_passes[pass.index()].is_empty())
            .map(|pass| {
                (
                    pass.key().to_owned(),
                    self.gpu_passes[pass.index()].report(),
                )
            })
            .collect();
        let counters = Counter::ALL
            .iter()
            .filter(|counter| self.counters[counter.index()] != 0)
            .map(|counter| (counter.name().to_owned(), self.counters[counter.index()]))
            .collect();
        let keyed = |group: KeyedGroup| {
            self.keyed[group.index()]
                .iter()
                .map(|(name, tally)| (name.clone(), tally.report()))
                .collect::<BTreeMap<_, _>>()
        };
        MeasurementReport {
            phases,
            stalls,
            counters,
            outputs: keyed(KeyedGroup::Output),
            presentation_intervals: keyed(KeyedGroup::PresentationInterval),
            gpu_passes,
            gpu_programs: keyed(KeyedGroup::GpuProgram),
            flip_cadence: self
                .flip_cadence
                .iter()
                .filter(|(_, distribution)| !distribution.is_empty())
                .map(|(name, distribution)| (name.clone(), distribution.report()))
                .collect(),
            generation: keyed(KeyedGroup::Generation),
            application_launch: keyed(KeyedGroup::ApplicationLaunch),
            application_work: keyed(KeyedGroup::ApplicationWork),
            application_operations: self
                .operations
                .iter()
                .map(|(key, operations)| (key.clone(), operations.report()))
                .collect(),
            application_interactions: self
                .interactions
                .iter()
                .map(|(key, batch)| (key.clone(), batch.report()))
                .collect(),
            application_frames: self
                .application_frames
                .iter()
                .map(|(key, frames)| (key.clone(), frames.report()))
                .collect(),
        }
    }
}

impl Default for Measurements {
    fn default() -> Self {
        Self::new()
    }
}

const PRIVATE_INPUT_NOW: u8 = 1;
const PRIVATE_INPUT_SEEN: u8 = 2;

/// The process-wide recorder. Every measured path writes here; the writer drains
/// it once a minute.
///
/// Recording holds only the measured phase or stall slot's short mutex guard,
/// keeping each sample whole across an interval drain. Measurement is unconditional: there is no sampling mode to forget
/// to turn on, and a report can never be missing the minute that mattered.
pub struct Recorder {
    phases: [LockedMeasurement; Phase::ALL.len()],
    stalls: [LockedMeasurement; Stall::ALL.len()],
    gpu_passes: [LockedMeasurement; GpuPass::ALL.len()],
    counters: [AtomicU64; Counter::ALL.len()],
    /// Two-bit latch (`PRIVATE_INPUT_NOW` and `PRIVATE_INPUT_SEEN`) tracking
    /// whether the lock screen, machine lock, or administrator password prompt
    /// holds the keyboard now or did so during the current interval. Keeping
    /// both bits in one atomic avoids races between transitions and drains.
    private_input: AtomicU8,
    keyed: Mutex<Vec<BTreeMap<String, Tally>>>,
    /// Separate from `keyed` because cadence requires a histogram while `Tally` has none; one lock
    /// per presented frame per display matches existing per-output flip counts.
    flip_cadence: Mutex<BTreeMap<String, CadenceDistribution>>,
    /// Each display's share of [`Stall::CursorPlane`]. A map rather than a
    /// fixed slot, because the displays are discovered.
    cursor_planes: Mutex<BTreeMap<String, Measurement>>,
    interactions: Mutex<BTreeMap<String, InteractionBatch>>,
    operations: Mutex<BTreeMap<String, Operations>>,
    /// What the broker observed of each application's frames. One lock per
    /// client frame is the cost the per-output counts already pay per flip.
    application_frames: Mutex<BTreeMap<String, ApplicationFrames>>,
    /// The theme the desktop generation last said it draws with. A gauge
    /// rather than a measurement: a snapshot states it, and no drain clears
    /// it.
    theme: Mutex<Option<crate::desktop_protocol::ThemeTag>>,
}

impl Recorder {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phases: [const { LockedMeasurement::new() }; Phase::ALL.len()],
            stalls: [const { LockedMeasurement::new() }; Stall::ALL.len()],
            gpu_passes: [const { LockedMeasurement::new() }; GpuPass::ALL.len()],
            counters: [const { AtomicU64::new(0) }; Counter::ALL.len()],
            private_input: AtomicU8::new(0),
            keyed: Mutex::new(Vec::new()),
            flip_cadence: Mutex::new(BTreeMap::new()),
            cursor_planes: Mutex::new(BTreeMap::new()),
            interactions: Mutex::new(BTreeMap::new()),
            operations: Mutex::new(BTreeMap::new()),
            application_frames: Mutex::new(BTreeMap::new()),
            theme: Mutex::new(None),
        }
    }

    /// Records a phase's wall time and optional thread CPU time: wall time measures total duration
    /// inside the phase, while CPU time distinguishes slow work from waiting on hardware.
    pub fn record(&self, phase: Phase, elapsed: Duration, cpu: Option<Duration>) {
        self.phases[phase.index()].record(nanoseconds_of(elapsed), cpu.map(nanoseconds_of));
    }

    /// Records a wait for something the desktop already owed; passes no CPU reading because no
    /// thread was doing work during the stall.
    pub fn record_stall(&self, stall: Stall, waited: Duration) {
        self.stalls[stall.index()].record(nanoseconds_of(waited), None);
        // Logs immediately at `PHASE_STALL_THRESHOLD` (matching `phase_stalled`, 1s freeze) because
        // a session that dies inside a stall never writes the minute's snapshot.
        if waited >= PHASE_STALL_THRESHOLD {
            tracing::warn!(
                event = "desktop_stalled",
                stall = stall.name(),
                millis = waited.as_millis(),
                "the desktop owed this and did not deliver it for longer than a turn of the loop"
            );
        }
    }

    pub fn record_cursor_plane(&self, output: &str, waited: Duration) {
        self.record_stall(Stall::CursorPlane, waited);
        if !valid_sample_name(output) {
            self.increment(Counter::SamplesRefused);
            return;
        }
        let Ok(mut displays) = self.cursor_planes.lock() else {
            return;
        };
        if let Some(measured) = displays.get_mut(output) {
            measured.record(nanoseconds_of(waited));
        } else if displays.len() < MAX_ORDINARY_KEYED_NAMES {
            displays
                .entry(output.to_owned())
                .or_default()
                .record(nanoseconds_of(waited));
        } else {
            self.increment(Counter::SamplesRefused);
        }
    }

    pub fn count(&self, counter: Counter, amount: u64) {
        self.counters[counter.index()].fetch_add(amount, Ordering::Relaxed);
    }

    /// Records how long the GPU itself spent on one pass of a frame, as its
    /// own timer queries measured it once they completed. No CPU reading
    /// accompanies it: the GPU did this work, not the thread that asked.
    pub fn record_gpu_pass(&self, pass: GpuPass, elapsed: Duration) {
        self.gpu_passes[pass.index()].record(nanoseconds_of(elapsed), None);
    }

    pub fn record_output_gpu(&self, output: &str, elapsed: Duration) {
        self.record_keyed_duration(KeyedGroup::Output, &format!("{output}.gpu"), elapsed);
    }

    /// Records daemon-reported frame timings: `<output>.daemon_frame` (`SubmitFrame` to reply,
    /// incl. uploads/encoding) and `<output>.daemon_gpu` (submission to render-done fence, read 1
    /// frame later; unlike broker `<output>.gpu` timestamps, includes device queue wait).
    pub fn record_daemon_frame(
        &self,
        output: &str,
        drawn: bool,
        timings: &crate::renderer_protocol::RendererPassTimings,
    ) {
        if drawn {
            self.record_keyed_duration(
                KeyedGroup::Output,
                &format!("{output}.{DAEMON_FRAME}"),
                Duration::from_micros(timings.total_us),
            );
        }
        if let Some(gpu) = timings.completed_gpu.filter(|gpu| gpu.frames > 0) {
            self.record_keyed(
                KeyedGroup::Output,
                &format!("{output}.daemon_gpu"),
                gpu.frames,
                gpu.total_us.saturating_mul(1_000),
                gpu.max_us.saturating_mul(1_000),
            );
        }
    }

    /// Counts one page flip that put a render daemon's frame on `output`'s display. The kernel
    /// reported it complete, unlike a frame the daemon only drew.
    pub fn record_daemon_page_flip(&self, output: &str) {
        self.record_keyed(
            KeyedGroup::Output,
            &format!("{output}.{DAEMON_PAGE_FLIPS}"),
            1,
            0,
            0,
        );
    }

    pub fn record_gpu_program_compiled(&self, kind: GpuProgramKind, elapsed: Duration) {
        self.increment(Counter::GpuProgramsCompiled);
        self.record_keyed_duration(KeyedGroup::GpuProgram, kind.key(), elapsed);
    }

    /// States which theme the desktop generation draws with. A built-in
    /// theme's tag that is not a valid keyed name is never stored: it becomes
    /// `Unknown`, and the refusal is counted.
    pub fn report_theme(&self, theme: crate::desktop_protocol::ThemeTag) {
        let theme = match theme {
            crate::desktop_protocol::ThemeTag::BuiltIn(name) if !valid_sample_name(&name) => {
                self.increment(Counter::SamplesRefused);
                crate::desktop_protocol::ThemeTag::Unknown
            }
            theme => theme,
        };
        if let Ok(mut held) = self.theme.lock() {
            *held = Some(theme);
        }
    }

    #[must_use]
    pub fn theme(&self) -> Option<crate::desktop_protocol::ThemeTag> {
        self.theme.lock().ok().and_then(|held| held.clone())
    }

    pub fn increment(&self, counter: Counter) {
        self.count(counter, 1);
    }

    /// Records a keyed duration, refusing an invalid name or a full group rather
    /// than letting either grow the snapshot.
    pub fn record_keyed(
        &self,
        group: KeyedGroup,
        name: &str,
        count: u64,
        total_ns: u64,
        max_ns: u64,
    ) {
        if !valid_sample_name(name) {
            self.increment(Counter::SamplesRefused);
            return;
        }
        let Ok(mut keyed) = self.keyed.lock() else {
            return;
        };
        if keyed.is_empty() {
            keyed.resize(KeyedGroup::ALL.len(), BTreeMap::new());
        }
        let limit = group.max_names();
        let group = &mut keyed[group.index()];
        let tally = if let Some(tally) = group.get_mut(name) {
            tally
        } else if group.len() < limit {
            group.entry(name.to_owned()).or_default()
        } else {
            self.increment(Counter::SamplesRefused);
            return;
        };
        tally.merge(Tally {
            count,
            total_ns,
            max_ns,
        });
    }

    /// Records flip-to-flip intervals in the display's own refresh periods (since only the display
    /// knows its refresh duration), keeping the distribution and a bound on named displays.
    pub fn record_flip_cadence(&self, output: &str, periods: u64) {
        if periods == 0 || !valid_sample_name(output) {
            self.increment(Counter::SamplesRefused);
            return;
        }
        let Ok(mut cadence) = self.flip_cadence.lock() else {
            return;
        };
        if let Some(distribution) = cadence.get_mut(output) {
            distribution.record(periods);
        } else if cadence.len() < MAX_ORDINARY_KEYED_NAMES {
            cadence
                .entry(output.to_owned())
                .or_default()
                .record(periods);
        } else {
            self.increment(Counter::SamplesRefused);
        }
    }

    pub fn record_keyed_duration(&self, group: KeyedGroup, name: &str, elapsed: Duration) {
        let nanoseconds = nanoseconds_of(elapsed);
        self.record_keyed(group, name, 1, nanoseconds, nanoseconds);
    }

    /// Fold one authenticated application's fixed phase into the session.
    /// The compositor supplies the application identity; a Wayland client can
    /// choose only the enum and numeric aggregate, never a snapshot key.
    pub fn record_application_sample(
        &self,
        application_id: &str,
        phase: ApplicationPhase,
        count: u64,
        total_ns: u64,
        max_ns: u64,
    ) {
        if count == 0 || max_ns > total_ns {
            self.increment(Counter::SamplesRefused);
            return;
        }
        let key = format!("{application_id}.{}", phase.name());
        self.record_keyed(KeyedGroup::ApplicationWork, &key, count, total_ns, max_ns);
    }

    /// Identity is supplied by the authenticated launch; payload keys cannot
    /// name a window, process, file, or conversation.
    pub fn record_application_interaction(&self, application_id: &str, batch: &InteractionBatch) {
        let key = format!("{application_id}.{}", batch.kind.name());
        if !valid_sample_name(&key) || !batch.valid_batch() {
            self.increment(Counter::SamplesRefused);
            return;
        }
        let Ok(mut groups) = self.interactions.lock() else {
            return;
        };
        if let Some(existing) = groups.get_mut(&key) {
            existing.merge(batch);
        } else if groups.len() < MAX_INTERACTION_GROUPS {
            groups.insert(key, batch.clone());
        } else {
            self.increment(Counter::SamplesRefused);
        }
    }

    /// Accept a closed operation under the launch identity. All operation and
    /// view cardinality is fixed, independent of client state and source builds.
    pub fn record_application_operation(&self, application_id: &str, batch: &OperationBatch) {
        if !valid_sample_name(application_id) || !batch.timing.valid_batch() {
            self.increment(Counter::SamplesRefused);
            return;
        }
        let Ok(mut groups) = self.operations.lock() else {
            return;
        };
        if let Some(existing) = groups.get_mut(application_id) {
            existing.merge_batch(batch);
        } else if groups.len() < MAX_INTERACTION_GROUPS {
            let mut operations = Operations::default();
            operations.merge_batch(batch);
            groups.insert(application_id.to_owned(), operations);
        } else {
            self.increment(Counter::SamplesRefused);
        }
    }

    /// Folds a broker-observed client frame under the compositor-supplied window registry identity
    /// or UNREGISTERED_APPLICATION; nothing a client sends can choose the key.
    pub fn record_application_frame(&self, application: &str, observation: &FrameObservation) {
        if !valid_sample_name(application) {
            self.increment(Counter::SamplesRefused);
            return;
        }
        let Ok(mut groups) = self.application_frames.lock() else {
            return;
        };
        if let Some(existing) = groups.get_mut(application) {
            existing.record(observation);
        } else if groups.len() < MAX_APPLICATION_FRAME_GROUPS {
            groups
                .entry(application.to_owned())
                .or_default()
                .record(observation);
        } else {
            self.increment(Counter::SamplesRefused);
        }
    }

    /// Folds bounded generation samples; malformed reports increment their own refusal counter and
    /// must never fail the carrying input event.
    pub fn record_generation_samples(&self, samples: &[GenerationSample]) {
        for sample in samples.iter().take(MAX_GENERATION_SAMPLES) {
            self.record_keyed(
                KeyedGroup::Generation,
                &sample.name,
                sample.count,
                sample.total_ns,
                sample.max_ns,
            );
        }
        if samples.len() > MAX_GENERATION_SAMPLES {
            self.count(
                Counter::SamplesRefused,
                (samples.len() - MAX_GENERATION_SAMPLES) as u64,
            );
        }
    }

    /// Marks whether the lock screen, machine lock, or administrator password
    /// prompt currently holds the keyboard.
    ///
    /// Raising the mark sets both `NOW` and `SEEN`; lowering it clears only
    /// `NOW`, so the interval in which the unlock or dismissal happened still
    /// counts as private until [`Self::take_private_interval`] drains it.
    pub fn set_private_input(&self, private: bool) {
        if private {
            self.private_input
                .fetch_or(PRIVATE_INPUT_NOW | PRIVATE_INPUT_SEEN, Ordering::AcqRel);
        } else {
            self.private_input
                .fetch_and(!PRIVATE_INPUT_NOW, Ordering::AcqRel);
        }
    }

    /// Whether private input is currently active.
    #[must_use]
    pub fn private_input(&self) -> bool {
        self.private_input.load(Ordering::Acquire) & PRIVATE_INPUT_NOW != 0
    }

    /// Returns whether private input was active at any point in the ending
    /// interval, resetting the latch for the next interval while keeping both
    /// bits raised if private input is still active now.
    #[must_use]
    pub fn take_private_interval(&self) -> bool {
        let previous = self
            .private_input
            .try_update(Ordering::AcqRel, Ordering::Acquire, |bits| {
                Some(if bits & PRIVATE_INPUT_NOW != 0 {
                    PRIVATE_INPUT_NOW | PRIVATE_INPUT_SEEN
                } else {
                    0
                })
            })
            .expect("private_input update always returns Some");
        previous != 0
    }

    /// Removes and returns everything measured since the last call.
    pub fn take(&self) -> Measurements {
        let mut measurements = Measurements::new();
        if let Ok(mut groups) = self.operations.lock() {
            measurements.operations = std::mem::take(&mut *groups);
        }
        if let Ok(mut groups) = self.interactions.lock() {
            measurements.interactions = std::mem::take(&mut *groups);
        }
        for phase in Phase::ALL {
            measurements.phases[phase.index()] = self.phases[phase.index()].take();
        }
        for stall in Stall::ALL {
            measurements.stalls[stall.index()] = self.stalls[stall.index()].take();
        }
        for pass in GpuPass::ALL {
            measurements.gpu_passes[pass.index()] = self.gpu_passes[pass.index()].take();
        }
        for counter in Counter::ALL {
            measurements.counters[counter.index()] =
                self.counters[counter.index()].swap(0, Ordering::Relaxed);
        }
        if let Ok(mut keyed) = self.keyed.lock() {
            for (slot, group) in measurements.keyed.iter_mut().zip(keyed.iter_mut()) {
                *slot = std::mem::take(group);
            }
        }
        if let Ok(mut cadence) = self.flip_cadence.lock() {
            measurements.flip_cadence = std::mem::take(&mut *cadence);
        }
        if let Ok(mut displays) = self.cursor_planes.lock() {
            measurements.cursor_planes = std::mem::take(&mut *displays);
        }
        if let Ok(mut frames) = self.application_frames.lock() {
            measurements.application_frames = std::mem::take(&mut *frames);
        }
        measurements
    }
}

impl Default for Recorder {
    fn default() -> Self {
        Self::new()
    }
}

#[must_use]
fn nanoseconds_of(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
}

static RECORDER: Recorder = Recorder::new();

#[must_use]
pub fn recorder() -> &'static Recorder {
    &RECORDER
}

/// Returns this thread's CPU time if readable. Uses a real syscall rather than vDSO, so pay it only
/// at phase boundaries and never inside hot per-frame paths.
#[must_use]
fn thread_cpu_nanoseconds() -> Option<u64> {
    let reading = crate::clock::measurement_cpu(crate::clock::CpuClock::Thread)?;
    u64::try_from(reading.as_nanos()).ok()
}

#[must_use]
pub fn span(phase: Phase) -> Span {
    Span {
        phase,
        started: crate::clock::measurement(),
        started_cpu: thread_cpu_nanoseconds(),
        _step: stall_watch::Entered::phase(phase),
    }
}

pub struct Span {
    phase: Phase,
    started: Instant,
    started_cpu: Option<u64>,
    /// Names the phase for a stall that falls into it.
    _step: stall_watch::Entered,
}

impl Drop for Span {
    fn drop(&mut self) {
        let cpu = self
            .started_cpu
            .zip(thread_cpu_nanoseconds())
            .map(|(started, ended)| Duration::from_nanos(ended.saturating_sub(started)));
        let elapsed = crate::clock::measured_since(self.started);
        recorder().record(self.phase, elapsed, cpu);
        // Log stalls immediately on drop rather than waiting for the 1-minute snapshot, so a
        // session that dies inside a stall still records which phase held the loop.
        if elapsed >= PHASE_STALL_THRESHOLD {
            tracing::warn!(
                event = "phase_stalled",
                phase = self.phase.name(),
                millis = elapsed.as_millis(),
                cpu_millis = cpu.map(|cpu| cpu.as_millis()),
                "one phase held its thread for longer than a turn of the loop should take"
            );
        }
    }
}

/// Stall threshold for logging a phase to the journal: loop turns take milliseconds, so 1s is
/// always a stall and short enough to catch before a failing session dies.
pub const PHASE_STALL_THRESHOLD: Duration = Duration::from_secs(1);

/// Process-wide timestamp origin so disjoint frame-measurement points (renderer span, element
/// change check, element draw) can compare times without passing an Instant around.
static MEASUREMENT_ORIGIN: OnceLock<Instant> = OnceLock::new();

#[must_use]
fn now_nanoseconds() -> u64 {
    nanoseconds_of(crate::clock::measured_since(
        *MEASUREMENT_ORIGIN.get_or_init(crate::clock::measurement),
    ))
}

/// Monotonic duration since MEASUREMENT_ORIGIN; all cross-component timestamps (loop turns, pointer
/// motion, page flips) must use this origin to remain comparable.
#[must_use]
pub fn monotonic_now() -> Duration {
    Duration::from_nanos(now_nanoseconds())
}

/// The top of the previous turn of the compositor event loop, against
/// [`MEASUREMENT_ORIGIN`]. Zero before the first turn, which follows nothing.
static LOOP_TURN_NS: AtomicU64 = AtomicU64::new(0);

/// The display the pointer stands on and the oldest motion the cursor has not
/// caught up with there, in nanoseconds against [`MEASUREMENT_ORIGIN`]. `None`
/// when the cursor owes nothing.
#[derive(Debug, Default)]
struct CursorWait(Option<(String, u64)>);

impl CursorWait {
    fn moved(&mut self, output: Option<&str>, now_ns: u64) {
        match (output, &self.0) {
            (Some(output), Some((waiting, _))) if output == waiting => {}
            (Some(output), _) => self.0 = Some((output.to_owned(), now_ns)),
            (None, _) => self.0 = None,
        }
    }

    fn framed(&mut self, output: &str, planed: bool, now_ns: u64) -> Option<Duration> {
        let (_, since_ns) = self.0.take_if(|(waiting, _)| waiting == output)?;
        planed.then(|| Duration::from_nanos(now_ns.saturating_sub(since_ns)))
    }
}

static CURSOR_WAIT: Mutex<CursorWait> = Mutex::new(CursorWait(None));

fn cursor_wait() -> std::sync::MutexGuard<'static, CursorWait> {
    CURSOR_WAIT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Records the previous loop turn's duration from its start to this turn's start; measured
/// turn-to-turn in one atomic word so inter-turn stalls are captured.
pub fn loop_turn_begins() {
    let now = now_nanoseconds();
    let previous = LOOP_TURN_NS.swap(now, Ordering::Relaxed);
    if previous == 0 {
        return;
    }
    recorder().record_stall(
        Stall::LoopTurn,
        Duration::from_nanos(now.saturating_sub(previous)),
    );
}

/// Records pointer motion on output (`normalized_key`, or `None` if off-display). Keeps only the
/// first pending motion per display and resets on display switch so one display's slowness isn't
/// charged to another.
pub fn cursor_moved(output: Option<&str>) {
    cursor_wait().moved(output, now_nanoseconds());
}

/// The displays were laid out anew, so a wait on a display that may be gone
/// ends unrecorded.
pub fn cursor_wait_abandoned() {
    cursor_wait().moved(None, 0);
}

/// Ends a cursor wait when the pointer's output composes a frame: records wait if `planed`, or
/// drops it unrecorded if `!planed` (no cursor drawn there). Frames on other outputs leave it
/// untouched.
pub fn frame_carried_cursor(output: &str, planed: bool) {
    let ended = cursor_wait().framed(output, planed, now_nanoseconds());
    if let Some(waited) = ended {
        recorder().record_cursor_plane(output, waited);
    }
}

/// When the frame currently being painted began, when the renderer first asked
/// one of its elements what had changed, and when its last element finished
/// drawing — all against [`MEASUREMENT_ORIGIN`]. Zero means "not reached".
static FRAME_BEGAN_NS: AtomicU64 = AtomicU64::new(0);
static FRAME_PLANNED_NS: AtomicU64 = AtomicU64::new(0);
static FRAME_LAST_DRAW_NS: AtomicU64 = AtomicU64::new(0);

/// Opens the accumulated measurements of one painted frame. Anything the
/// previous frame left behind belongs to no frame at all, so it is dropped
/// rather than charged to this one.
pub fn frame_paint_begins() {
    let _ = take_draw_nanoseconds();
    FRAME_PLANNED_NS.store(0, Ordering::Relaxed);
    FRAME_LAST_DRAW_NS.store(0, Ordering::Relaxed);
    FRAME_BEGAN_NS.store(now_nanoseconds(), Ordering::Relaxed);
}

/// Marks the moment the renderer first asked an element of this frame what
/// changed on it, which is the moment the frame stopped being planned and
/// started being drawn. Only the first call in a frame counts.
pub fn frame_planned() {
    let _ = FRAME_PLANNED_NS.compare_exchange(
        0,
        now_nanoseconds(),
        Ordering::Relaxed,
        Ordering::Relaxed,
    );
}

/// Closes a painted frame, recording planning/drawing/finishing both desktop-wide and per-output
/// (since displays diverge). Unreached milestones (skipped/failed frames) are omitted rather than
/// measured against zero.
pub fn frame_paint_ends(output: &str) {
    let ended = now_nanoseconds();
    let began = FRAME_BEGAN_NS.swap(0, Ordering::Relaxed);
    let planned = FRAME_PLANNED_NS.swap(0, Ordering::Relaxed);
    let last_draw = FRAME_LAST_DRAW_NS.swap(0, Ordering::Relaxed);
    let recorder = recorder();
    let part = |phase: Phase, suffix: &str, elapsed: Duration| {
        recorder.record(phase, elapsed, None);
        recorder.record_keyed_duration(KeyedGroup::Output, &format!("{output}.{suffix}"), elapsed);
    };
    part(
        Phase::FrameDraw,
        "draw",
        Duration::from_nanos(take_draw_nanoseconds()),
    );
    if began != 0 && planned >= began {
        part(
            Phase::FramePlan,
            "plan",
            Duration::from_nanos(planned - began),
        );
    }
    if last_draw != 0 && ended >= last_draw {
        part(
            Phase::FrameFinish,
            "finish",
            Duration::from_nanos(ended - last_draw),
        );
    }
}

/// Accumulates per-element draw time across a frame into one atomic recorded once at frame end,
/// keeping always-on timing cheap across thousands of draws per frame.
static DRAW_NANOSECONDS: AtomicU64 = AtomicU64::new(0);

/// Times one render element's drawing into the current frame's total, and
/// keeps the moment it ended so that whatever the frame spends after its last
/// draw can be told apart from the drawing itself.
#[must_use]
pub fn draw_span() -> DrawSpan {
    DrawSpan {
        started_ns: now_nanoseconds(),
    }
}

pub struct DrawSpan {
    started_ns: u64,
}

impl Drop for DrawSpan {
    fn drop(&mut self) {
        let ended = now_nanoseconds();
        DRAW_NANOSECONDS.fetch_add(ended.saturating_sub(self.started_ns), Ordering::Relaxed);
        FRAME_LAST_DRAW_NS.store(ended, Ordering::Relaxed);
    }
}

#[must_use]
pub fn take_draw_nanoseconds() -> u64 {
    DRAW_NANOSECONDS.swap(0, Ordering::Relaxed)
}

#[must_use]
pub fn keyed_span(group: KeyedGroup, name: String) -> KeyedSpan {
    KeyedSpan {
        group,
        name,
        started: crate::clock::measurement(),
    }
}

pub struct KeyedSpan {
    group: KeyedGroup,
    name: String,
    started: Instant,
}

impl Drop for KeyedSpan {
    fn drop(&mut self) {
        recorder().record_keyed_duration(
            self.group,
            &self.name,
            crate::clock::measured_since(self.started),
        );
    }
}

/// A phase's durations as written to disk. Every duration is milliseconds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhaseReport {
    pub count: u64,
    pub total_ms: f64,
    pub mean_ms: f64,
    /// Quantiles are the upper edge of the histogram bucket the sample fell in,
    /// so they are upper bounds — a reported 4 ms p99 is at most 4 ms.
    pub p50_ms: f64,
    pub p90_ms: f64,
    pub p99_ms: f64,
    pub min_ms: f64,
    pub max_ms: f64,
    /// Thread CPU time vs wall time (equal = CPU-bound; low = waiting on hardware, pipe, or
    /// timeout). Absent for accumulated rather than spanned phases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_ms: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TallyReport {
    pub count: u64,
    pub total_ms: f64,
    pub mean_ms: f64,
    pub max_ms: f64,
}

/// Display cadence in refresh periods (read against `graphics.displays`). Missing displays lack a
/// valid DRM vblank counter (checked against kernel timestamps so bogus counters don't clamp to
/// 1s); read `presentation_intervals` instead.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlipCadenceReport {
    pub intervals: u64,
    pub periods: u64,
    /// `periods` minus `intervals`: refreshes between two presented frames
    /// that showed no new frame, whatever the reason.
    pub skipped_periods: u64,
    /// Intervals of exactly one refresh period. Against `intervals` this is
    /// the share of presented frames that arrived on the display's own clock.
    pub on_clock: u64,
    pub mean_periods: f64,
    /// Quantiles are the upper edge of the histogram bucket the interval fell
    /// in, so they are upper bounds. One to seven periods is exact.
    pub p50_periods: u64,
    pub p90_periods: u64,
    pub p99_periods: u64,
    pub max_periods: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeasurementReport {
    /// Named broker phases. These nest; do not add them up.
    pub phases: BTreeMap<String, PhaseReport>,
    /// Time spent stopped between phases (invisible to `phases`), keyed by [`Stall`]; multi-second
    /// `max_ms` indicates a user-visible freeze. Defaulted so cross-upgrade history hits the schema
    /// check instead of a missing-field error.
    #[serde(default)]
    pub stalls: BTreeMap<String, PhaseReport>,
    pub counters: BTreeMap<String, u64>,
    pub outputs: BTreeMap<String, TallyReport>,
    /// Per-connector presentation cadence (unlike `outputs`/`phases` which measure duration).
    /// Defaulted so older files hit the schema check instead of a missing-field error.
    #[serde(default)]
    pub flip_cadence: BTreeMap<String, FlipCadenceReport>,
    /// Wall-clock ms between presented frames per connector (fallback when `flip_cadence` lacks a
    /// vblank counter; pair with `stalls.frame_wait`/`vblanks_missed` to separate idle from missed
    /// frames). Defaulted for schema check.
    #[serde(default)]
    pub presentation_intervals: BTreeMap<String, TallyReport>,
    /// Async GPU pass times per [`GpuPass`] (read only after completion so frames never stall;
    /// `count` is contiguous runs, not draws; empty when `gpu_timing` is false). Defaulted without
    /// bumping schema because it is purely additive.
    #[serde(default)]
    pub gpu_passes: BTreeMap<String, PhaseReport>,
    /// Wall time spent compiling GPU programs, keyed by the fixed
    /// [`GpuProgramKind`] vocabulary. A theme's own programs are keyed by
    /// the kind they are; their source and digest never appear.
    #[serde(default)]
    pub gpu_programs: BTreeMap<String, TallyReport>,
    pub generation: BTreeMap<String, TallyReport>,
    /// Launch-to-first-content keyed by registry ID or installed-program fingerprint + milestone
    /// (`.process`, `.window` = first content not readiness, `.ended`, `.lost`); pair with
    /// `phases.application_spawn`. Defaulted for schema check.
    #[serde(default)]
    pub application_launch: BTreeMap<String, TallyReport>,
    /// Authenticated application event-loop work. Keys combine the broker's
    /// immutable registry identity with one fixed phase; no client text can
    /// enter this map.
    #[serde(default)]
    pub application_work: BTreeMap<String, TallyReport>,
    /// Interaction-specific distributions and bounded context for each worst
    /// observation. The fixed metric vocabulary is shared with the client.
    #[serde(default)]
    pub application_interactions: BTreeMap<String, InteractionReport>,
    /// Continuous UI operations; null slots explicitly have no observations.
    #[serde(default)]
    pub application_operations: BTreeMap<String, BTreeMap<String, Option<OperationDistribution>>>,
    /// Broker-observed per-app frame metrics (unregistered apps share one key; absent = no frames,
    /// `frames` without `measured_frames` = unjudgeable). Defaulted without schema bump for
    /// cross-version comparison; always written when supported.
    #[serde(default)]
    pub application_frames: BTreeMap<String, ApplicationFramesReport>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessGroupReport {
    pub processes: usize,
    pub threads: u64,
    /// CPU time used during the interval, as a share of one core: 100.0 means
    /// one core fully busy, 800.0 means eight.
    pub cpu_percent: f64,
    pub cpu_seconds: f64,
    pub resident_kib: u64,
    pub major_faults: u64,
}

impl ProcessGroupReport {
    fn add_process(
        &mut self,
        stat: ProcessStat,
        elapsed_ticks: u64,
        clock_ticks_per_second: u64,
        page_size_bytes: u64,
    ) {
        self.processes += 1;
        self.threads = self.threads.saturating_add(stat.threads);
        self.cpu_seconds += elapsed_ticks as f64 / clock_ticks_per_second as f64;
        self.resident_kib = self
            .resident_kib
            .saturating_add(stat.resident_pages.saturating_mul(page_size_bytes) / 1024);
        self.major_faults = self.major_faults.saturating_add(stat.major_faults);
    }

    fn finish_interval(&mut self, seconds: f64) {
        self.cpu_percent = self.cpu_seconds / seconds * 100.0;
    }
}

/// Mutually exclusive role partition for a registered app; `provider_descendant` intentionally only
/// asserts process descent (not tool role), and `unknown` completes the partition when no validated
/// root matches.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationProcessRoleReport {
    pub frontend: ProcessGroupReport,
    pub guardian_chat_host: ProcessGroupReport,
    pub provider: ProcessGroupReport,
    pub provider_descendant: ProcessGroupReport,
    pub authoritative_gate: ProcessGroupReport,
    pub diagnostic_gate: ProcessGroupReport,
    pub unknown: ProcessGroupReport,
}

impl ApplicationProcessRoleReport {
    fn group_mut(&mut self, role: AttributedApplicationProcessRole) -> &mut ProcessGroupReport {
        match role {
            AttributedApplicationProcessRole::Frontend => &mut self.frontend,
            AttributedApplicationProcessRole::GuardianChatHost => &mut self.guardian_chat_host,
            AttributedApplicationProcessRole::Provider => &mut self.provider,
            AttributedApplicationProcessRole::ProviderDescendant => &mut self.provider_descendant,
            AttributedApplicationProcessRole::AuthoritativeGate => &mut self.authoritative_gate,
            AttributedApplicationProcessRole::DiagnosticGate => &mut self.diagnostic_gate,
            AttributedApplicationProcessRole::Unknown => &mut self.unknown,
        }
    }

    fn groups_mut(&mut self) -> [&mut ProcessGroupReport; 7] {
        [
            &mut self.frontend,
            &mut self.guardian_chat_host,
            &mut self.provider,
            &mut self.provider_descendant,
            &mut self.authoritative_gate,
            &mut self.diagnostic_gate,
            &mut self.unknown,
        ]
    }
}

/// Who spent it, split exactly as far as the broker can name without naming
/// anything the user chose.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessReport {
    pub broker: ProcessGroupReport,
    pub generation: ProcessGroupReport,
    /// One entry per running application, under the identity the generation's
    /// own registry declares for it.
    pub applications: BTreeMap<String, ProcessGroupReport>,
    /// Fixed role subtotals for applications whose authenticated top-level
    /// process published role roots. Each value partitions, and therefore sums
    /// to, that application's entry above; it is not additional resource use.
    #[serde(default)]
    pub application_roles: BTreeMap<String, ApplicationProcessRoleReport>,
    /// Session processes that belong to no registered application: the X
    /// servers the broker starts and the helpers an application left running.
    pub session_other: ProcessGroupReport,
    /// Everything else on the machine, deliberately anonymous. It is here
    /// because a desktop that feels slow while something outside it eats the
    /// CPU is a different problem from a slow desktop.
    pub outside_session: ProcessGroupReport,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemReport {
    pub cpu_cores: usize,
    /// Machine-wide CPU busy time over the interval, as a share of one core.
    pub cpu_busy_percent: f64,
    pub cpu_user_percent: f64,
    pub cpu_system_percent: f64,
    pub cpu_iowait_percent: f64,
    pub load_average_1m: f64,
    pub load_average_5m: f64,
    pub load_average_15m: f64,
    pub memory_total_kib: u64,
    pub memory_available_kib: u64,
}

/// What the desktop looked like when the snapshot was taken. Counts only: how
/// many windows, never which.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopReport {
    /// Outputs being driven, which is how many frames one redraw composes.
    pub outputs: usize,
    pub windows: usize,
    /// Windows that reach a composed frame. A window the desktop is
    /// withholding costs nothing to draw, so the gap between this and
    /// `windows` explains a frame cost that window counts alone would not.
    pub windows_drawn: usize,
    pub popups: usize,
    pub applications_running: usize,
    pub session_active: bool,
    /// Whether the generation has failed and is no longer being asked.
    pub generation_failed: bool,
}

/// Hardware and display budget context beside frame timings (separates renderer overload from CPU
/// busy-waiting on GPU completion). Contains only kernel/driver/allocator facts, never user data.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphicsReport {
    pub devices: Vec<RenderDeviceReport>,
    /// One entry per driven display, in the same normalized names the
    /// `outputs` measurements are keyed by, so the two sections join.
    pub displays: Vec<DisplayReport>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderDeviceReport {
    /// The kernel's own name for the driver behind the device — `amdgpu`,
    /// `i915`, `nvidia-drm`.
    pub driver: String,
    /// Whether GPU completion exports as a kernel-waitable fence; without it the calling thread
    /// blocks inside `frame_paint`, making GPU wait read as CPU work regardless of scene
    /// complexity.
    pub export_fence: bool,
    /// Whether the renderer can fence at all, which is what lets it avoid
    /// draining the pipeline between frames.
    pub fencing: bool,
    /// Whether the renderer draws instanced. Without it every quad is its own
    /// draw call, which is what makes a scene of many small runs expensive.
    pub instancing: bool,
    pub blit: bool,
    /// True if GLES (`GL_EXT_disjoint_timer_query`) or desktop GL supports timestamp timer queries;
    /// otherwise frames omit `gpu_passes` and increment `gpu_timings_unavailable`.
    #[serde(default)]
    pub gpu_timing: bool,
    /// Who draws for this device. Its absence says the broker predates it, and so counted no
    /// `daemon_page_flips` either: a reader must not take their absence for zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renderer: Option<ActiveRendererReport>,
}

/// How the frames of the renderer drawing for a device reach its displays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RendererTransport {
    /// No render daemon runs; the broker's own renderer draws everything.
    #[default]
    BrokerOnly,
    /// The daemon's GPU buffers are scanned out directly.
    DmaBufSyncFile,
    /// The daemon's frames are copied through shared memory.
    MemfdShm,
}

impl From<crate::renderer_protocol::TransportKind> for RendererTransport {
    fn from(transport: crate::renderer_protocol::TransportKind) -> Self {
        use crate::renderer_protocol::TransportKind;
        match transport {
            TransportKind::DmaBufSyncFile => Self::DmaBufSyncFile,
            TransportKind::MemfdShm => Self::MemfdShm,
        }
    }
}

/// The renderer that draws for a device when the snapshot is taken.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveRendererReport {
    pub transport: RendererTransport,
    /// The running daemon's own stamped build; absent while none runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_id: Option<String>,
    /// The device the daemon draws with: its PCI address, `gles3` or `cpu-software` for a
    /// renderer without a Vulkan device, or `other`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

impl ActiveRendererReport {
    /// The report for a running daemon, from what it said of itself when it was greeted. Text
    /// of any other shape than the documented ones never enters a snapshot.
    #[must_use]
    pub fn of_daemon(
        transport: crate::renderer_protocol::TransportKind,
        build_id: &str,
        device: &str,
    ) -> Self {
        let safe_build = !build_id.is_empty()
            && build_id.len() <= 128
            && build_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
        let pci_address = (7..=16).contains(&device.len())
            && device.contains(':')
            && device
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || matches!(byte, b':' | b'.'));
        Self {
            transport: transport.into(),
            build_id: Some(
                if safe_build {
                    build_id
                } else {
                    crate::build_identity::UNIDENTIFIED_BUILD_ID
                }
                .to_owned(),
            ),
            device: Some(
                if pci_address || matches!(device, "gles3" | "cpu-software") {
                    device
                } else {
                    "other"
                }
                .to_owned(),
            ),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayReport {
    /// The connector name, normalized exactly as the `outputs` key is.
    pub output: String,
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: u32,
    /// The whole time one frame has: 6.94 ms at 144 Hz, 16.67 ms at 60. A
    /// `frame_render` mean above this is the desktop missing this display's
    /// refresh rate, and `frames_over_budget` counts how often.
    pub refresh_period_ms: f64,
    pub scale_percent: u32,
    /// Device pixels per full frame; compare against `frame_damage_pixels` for repaint fraction and
    /// `frame_paint` for per-pixel surface vs content cost.
    pub scanout_pixels: u64,
    /// The pixel format frames are scanned out in, as its four-character DRM
    /// code (`XR24`). Empty until the display has drawn its first frame.
    pub format: String,
    /// Negotiated DRM buffer modifier, empty until first frame; `linear` forces tiled GPUs to
    /// detile the full surface on every frame.
    pub modifier: String,
    pub overlay_planes: usize,
    /// Hardware cursor planes available; 0 forces repaints under the cursor on every move, while >0
    /// pairs with `frames_cursor_planed` to show actual offload.
    pub cursor_planes: usize,
    /// The index in [`GraphicsReport::devices`] of the device this display hangs on. Its absence
    /// says the broker predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<usize>,
}

/// Formats a DRM fourcc in little-endian packed byte order; falls back to the numeric code if any
/// byte is non-printable ASCII.
#[must_use]
pub fn format_code(fourcc: u32) -> String {
    let bytes = fourcc.to_le_bytes();
    if bytes
        .iter()
        .all(|byte| byte.is_ascii_graphic() || *byte == b' ')
    {
        String::from_utf8_lossy(&bytes).trim_end().to_owned()
    } else {
        format!("{fourcc:#010x}")
    }
}

const DRM_MODIFIER_LINEAR: u64 = 0;
const DRM_MODIFIER_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
/// Modifier vendors, indexed by the byte the top of a modifier carries.
const DRM_MODIFIER_VENDORS: [&str; 11] = [
    "none",
    "intel",
    "amd",
    "nvidia",
    "samsung",
    "qcom",
    "vivante",
    "broadcom",
    "arm",
    "allwinner",
    "amlogic",
];

#[must_use]
pub fn modifier_name(modifier: u64) -> String {
    match modifier {
        DRM_MODIFIER_LINEAR => "linear".to_owned(),
        DRM_MODIFIER_INVALID => "invalid".to_owned(),
        _ => {
            let vendor = usize::try_from(modifier >> 56).unwrap_or(usize::MAX);
            match DRM_MODIFIER_VENDORS.get(vendor) {
                Some(vendor) => format!("{vendor}:{modifier:#018x}"),
                None => format!("{modifier:#018x}"),
            }
        }
    }
}

/// Active theme source and declared GPU effects (read alongside `gpu_passes`/`gpu_programs`).
/// Asset-repository themes omit repo, theme, and program names for privacy.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppearanceReport {
    /// `built_in`, `asset_repository` or `unknown`; `unknown` also covers a
    /// generation that has not said.
    pub theme_source: String,
    /// The shipped theme's own name, for a built-in theme only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    pub screen_effect: bool,
    pub window_effects: u32,
    pub living_background: bool,
}

impl AppearanceReport {
    /// The report for `theme`, as the generation last reported it, and the
    /// effects the active GPU scene declares. A built-in theme's name that is
    /// not a valid keyed name is reported as an unknown theme instead.
    #[must_use]
    pub fn of(
        theme: Option<&crate::desktop_protocol::ThemeTag>,
        screen_effect: bool,
        window_effects: usize,
        living_background: bool,
    ) -> Self {
        use crate::desktop_protocol::ThemeTag;
        let (theme_source, theme) = match theme {
            Some(ThemeTag::BuiltIn(name)) if valid_sample_name(name) => {
                ("built_in", Some(name.clone()))
            }
            Some(ThemeTag::AssetRepository) => ("asset_repository", None),
            Some(ThemeTag::BuiltIn(_) | ThemeTag::Unknown) | None => ("unknown", None),
        };
        Self {
            theme_source: theme_source.to_owned(),
            theme,
            screen_effect,
            window_effects: u32::try_from(window_effects).unwrap_or(u32::MAX),
            living_background,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub schema: u32,
    pub sequence: u64,
    pub run_id: String,
    pub broker_build_id: String,
    pub generation_build_id: String,
    pub generation_candidate_id: String,
    pub captured_unix_seconds: i64,
    pub session_uptime_seconds: f64,
    /// The wall time this snapshot's `interval` section covers.
    pub interval_seconds: f64,
    /// True when the lock screen, machine lock, or desktop administrator
    /// password prompt held the keyboard during this interval, so desktop
    /// measurements and session-process CPU figures were withheld.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
    /// Bounded per-request broker evidence; drained once per snapshot.
    #[serde(default)]
    pub window_control: crate::window_access::timing::Trace,
    pub desktop: DesktopReport,
    pub graphics: GraphicsReport,
    /// What the desktop draws with when the snapshot was taken. Its absence
    /// says the broker predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appearance: Option<AppearanceReport>,
    pub system: SystemReport,
    pub processes: ProcessReport,
    /// Everything measured since the previous snapshot: what the desktop is
    /// doing now.
    pub interval: MeasurementReport,
    /// Everything measured since the broker started: what this session has done
    /// in total.
    pub session: MeasurementReport,
    /// What background work — each Test Worker Pool job and each VM run —
    /// wrote to the drives during the interval, and the system drives'
    /// writes and flushes. Its absence says the broker predates it.
    #[serde(default)]
    pub background_io: BackgroundIoReport,
}

#[derive(Clone, Debug, Default)]
pub struct SnapshotContext {
    pub run_id: String,
    pub broker_build_id: String,
    pub generation_build_id: String,
    pub generation_candidate_id: String,
    pub membership: SessionMembership,
    pub desktop: DesktopReport,
    pub graphics: GraphicsReport,
    pub appearance: Option<AppearanceReport>,
}

#[derive(Clone, Debug, Default)]
pub struct SessionMembership {
    pub broker_pid: i32,
    pub generation_pid: i32,
    /// Each running application's declared identity and the process the broker
    /// started for it, which is also that application's process-group leader.
    pub applications: Vec<(String, i32)>,
    /// Bounded, transient role roots already authenticated to an exact
    /// application launch. Raw identities never leave memory or enter a
    /// [`ProcessReport`].
    pub application_process_roles: Vec<ApplicationProcessRoleMembership>,
}

#[derive(Clone, Debug, Default)]
pub struct ApplicationProcessRoleMembership {
    pub application_id: String,
    pub roots: Vec<ApplicationProcessRoleRoot>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessStat {
    pid: i32,
    parent_pid: i32,
    process_group: i32,
    cpu_ticks: u64,
    start_ticks: u64,
    threads: u64,
    resident_pages: u64,
    major_faults: u64,
}

pub struct ProcessSampler {
    clock_ticks_per_second: u64,
    page_size_bytes: u64,
    /// The previous reading, keyed by PID. `start_ticks` guards against a PID
    /// that was reused between readings being charged its predecessor's time.
    previous: BTreeMap<i32, ProcessStat>,
    previous_system: Option<SystemCpu>,
    proc_root: PathBuf,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SystemCpu {
    user_ticks: u64,
    system_ticks: u64,
    idle_ticks: u64,
    iowait_ticks: u64,
    total_ticks: u64,
}

impl ProcessSampler {
    #[must_use]
    pub fn new() -> Self {
        Self::with_proc_root(PathBuf::from("/proc"))
    }

    #[must_use]
    pub fn with_proc_root(proc_root: PathBuf) -> Self {
        let clock_ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        Self {
            clock_ticks_per_second: u64::try_from(clock_ticks).unwrap_or(100).max(1),
            page_size_bytes: u64::try_from(page_size).unwrap_or(4096).max(1),
            previous: BTreeMap::new(),
            previous_system: None,
            proc_root,
        }
    }

    pub fn sample(
        &mut self,
        membership: &SessionMembership,
        interval: Duration,
    ) -> (ProcessReport, SystemReport) {
        let stats = self.read_all_processes();
        let system = self.read_system(interval);
        let mut report = ProcessReport::default();
        // Every running application appears, even one that used no measurable
        // time: a zero is a fact about it, and its absence would read as the
        // application not running at all.
        for (application_id, _) in &membership.applications {
            report
                .applications
                .entry(application_id.clone())
                .or_default();
        }
        for roles in &membership.application_process_roles {
            if membership
                .applications
                .iter()
                .any(|(application_id, _)| application_id == &roles.application_id)
            {
                report
                    .application_roles
                    .entry(roles.application_id.clone())
                    .or_default();
            }
        }
        let by_pid = stats
            .iter()
            .map(|stat| (stat.pid, *stat))
            .collect::<BTreeMap<_, _>>();
        let role_roots = validated_application_role_roots(&by_pid, membership);
        for stat in &stats {
            let elapsed_ticks = self.elapsed_ticks(*stat);
            match attribute(*stat, &by_pid, membership) {
                Attribution::Broker => report.broker.add_process(
                    *stat,
                    elapsed_ticks,
                    self.clock_ticks_per_second,
                    self.page_size_bytes,
                ),
                Attribution::Generation => report.generation.add_process(
                    *stat,
                    elapsed_ticks,
                    self.clock_ticks_per_second,
                    self.page_size_bytes,
                ),
                Attribution::Application(id) => {
                    report
                        .applications
                        .entry(id.clone())
                        .or_default()
                        .add_process(
                            *stat,
                            elapsed_ticks,
                            self.clock_ticks_per_second,
                            self.page_size_bytes,
                        );
                    if let Some(roles) = report.application_roles.get_mut(&id) {
                        let role = application_process_role(*stat, &by_pid, role_roots.get(&id));
                        roles.group_mut(role).add_process(
                            *stat,
                            elapsed_ticks,
                            self.clock_ticks_per_second,
                            self.page_size_bytes,
                        );
                    }
                }
                Attribution::SessionOther => report.session_other.add_process(
                    *stat,
                    elapsed_ticks,
                    self.clock_ticks_per_second,
                    self.page_size_bytes,
                ),
                Attribution::Outside => report.outside_session.add_process(
                    *stat,
                    elapsed_ticks,
                    self.clock_ticks_per_second,
                    self.page_size_bytes,
                ),
            }
        }
        let seconds = interval.as_secs_f64().max(f64::MIN_POSITIVE);
        for group in [
            &mut report.broker,
            &mut report.generation,
            &mut report.session_other,
            &mut report.outside_session,
        ]
        .into_iter()
        .chain(report.applications.values_mut())
        {
            group.finish_interval(seconds);
        }
        for roles in report.application_roles.values_mut() {
            for group in roles.groups_mut() {
                group.finish_interval(seconds);
            }
        }
        self.previous = by_pid;
        (report, system)
    }

    fn elapsed_ticks(&self, stat: ProcessStat) -> u64 {
        // A process the previous reading never saw is charged nothing: its
        // lifetime CPU total would otherwise land entirely in the minute it
        // first appeared and read as a spike that never happened.
        self.previous
            .get(&stat.pid)
            .filter(|previous| previous.start_ticks == stat.start_ticks)
            .map_or(0, |previous| {
                stat.cpu_ticks.saturating_sub(previous.cpu_ticks)
            })
    }

    fn read_all_processes(&self) -> Vec<ProcessStat> {
        let Ok(entries) = fs::read_dir(&self.proc_root) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let pid = name.to_str()?.parse::<i32>().ok()?;
                // A process can exit between the directory listing and the read,
                // which is ordinary and not a failure of measurement.
                let contents = fs::read_to_string(entry.path().join("stat")).ok()?;
                parse_process_stat(pid, &contents)
            })
            .collect()
    }

    fn read_system(&mut self, interval: Duration) -> SystemReport {
        let mut report = SystemReport {
            cpu_cores: std::thread::available_parallelism().map_or(0, std::num::NonZero::get),
            ..SystemReport::default()
        };
        if let Ok(contents) = fs::read_to_string(self.proc_root.join("loadavg")) {
            let mut fields = contents.split_whitespace();
            report.load_average_1m = parse_float(fields.next());
            report.load_average_5m = parse_float(fields.next());
            report.load_average_15m = parse_float(fields.next());
        }
        if let Ok(contents) = fs::read_to_string(self.proc_root.join("meminfo")) {
            report.memory_total_kib = parse_meminfo(&contents, "MemTotal:");
            report.memory_available_kib = parse_meminfo(&contents, "MemAvailable:");
        }
        let current = fs::read_to_string(self.proc_root.join("stat"))
            .ok()
            .and_then(|contents| parse_system_cpu(&contents));
        if let (Some(current), Some(previous)) = (current, self.previous_system) {
            let seconds = interval.as_secs_f64().max(f64::MIN_POSITIVE);
            let share =
                |ticks: u64| ticks as f64 / self.clock_ticks_per_second as f64 / seconds * 100.0;
            let busy = current
                .total_ticks
                .saturating_sub(current.idle_ticks)
                .saturating_sub(current.iowait_ticks)
                .saturating_sub(
                    previous
                        .total_ticks
                        .saturating_sub(previous.idle_ticks)
                        .saturating_sub(previous.iowait_ticks),
                );
            report.cpu_busy_percent = share(busy);
            report.cpu_user_percent = share(current.user_ticks.saturating_sub(previous.user_ticks));
            report.cpu_system_percent =
                share(current.system_ticks.saturating_sub(previous.system_ticks));
            report.cpu_iowait_percent =
                share(current.iowait_ticks.saturating_sub(previous.iowait_ticks));
        }
        if let Some(current) = current {
            self.previous_system = Some(current);
        }
        report
    }
}

impl Default for ProcessSampler {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Attribution {
    Broker,
    Generation,
    Application(String),
    SessionOther,
    Outside,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttributedApplicationProcessRole {
    Frontend,
    GuardianChatHost,
    Provider,
    ProviderDescendant,
    AuthoritativeGate,
    DiagnosticGate,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ValidatedApplicationProcessRoleRoot {
    role: ApplicationProcessRole,
    process_group: i32,
}

/// Revalidate every transient root against the same process reading used for
/// totals. A role cannot survive PID reuse or cross into a different
/// application merely because an earlier Wayland request once named it.
fn validated_application_role_roots(
    by_pid: &BTreeMap<i32, ProcessStat>,
    membership: &SessionMembership,
) -> BTreeMap<String, BTreeMap<i32, ValidatedApplicationProcessRoleRoot>> {
    let mut validated =
        BTreeMap::<String, BTreeMap<i32, ValidatedApplicationProcessRoleRoot>>::new();
    for application in &membership.application_process_roles {
        for root in &application.roots {
            let Ok(pid) = i32::try_from(root.pid) else {
                continue;
            };
            let Some(stat) = by_pid
                .get(&pid)
                .filter(|stat| stat.start_ticks == root.start_ticks)
                .copied()
            else {
                continue;
            };
            if attribute(stat, by_pid, membership)
                != Attribution::Application(application.application_id.clone())
            {
                continue;
            }
            validated
                .entry(application.application_id.clone())
                .or_default()
                .entry(pid)
                .or_insert(ValidatedApplicationProcessRoleRoot {
                    role: root.role,
                    process_group: stat.process_group,
                });
        }
    }
    validated
}

/// Finds nearest live role root in ancestry. Frontend/guardian/chat-host stop at the root's process
/// group (Mutator spawns providers/gates in fresh groups, so undeclared ones become `unknown`), and
/// provider descendants stay `provider_descendant` rather than tool.
fn application_process_role(
    stat: ProcessStat,
    by_pid: &BTreeMap<i32, ProcessStat>,
    roots: Option<&BTreeMap<i32, ValidatedApplicationProcessRoleRoot>>,
) -> AttributedApplicationProcessRole {
    let Some(roots) = roots else {
        return AttributedApplicationProcessRole::Unknown;
    };
    let attributed = |root_pid: i32, exact: bool| {
        let root = roots.get(&root_pid)?;
        if exact {
            return Some(match root.role {
                ApplicationProcessRole::Frontend => AttributedApplicationProcessRole::Frontend,
                ApplicationProcessRole::GuardianChatHost => {
                    AttributedApplicationProcessRole::GuardianChatHost
                }
                ApplicationProcessRole::Provider => AttributedApplicationProcessRole::Provider,
                ApplicationProcessRole::AuthoritativeGate => {
                    AttributedApplicationProcessRole::AuthoritativeGate
                }
                ApplicationProcessRole::DiagnosticGate => {
                    AttributedApplicationProcessRole::DiagnosticGate
                }
            });
        }
        match root.role {
            ApplicationProcessRole::Frontend if stat.process_group == root.process_group => {
                Some(AttributedApplicationProcessRole::Frontend)
            }
            ApplicationProcessRole::GuardianChatHost
                if stat.process_group == root.process_group =>
            {
                Some(AttributedApplicationProcessRole::GuardianChatHost)
            }
            ApplicationProcessRole::Provider if stat.process_group == root.process_group => {
                Some(AttributedApplicationProcessRole::Provider)
            }
            ApplicationProcessRole::Provider => {
                Some(AttributedApplicationProcessRole::ProviderDescendant)
            }
            ApplicationProcessRole::AuthoritativeGate => {
                Some(AttributedApplicationProcessRole::AuthoritativeGate)
            }
            ApplicationProcessRole::DiagnosticGate => {
                Some(AttributedApplicationProcessRole::DiagnosticGate)
            }
            ApplicationProcessRole::Frontend | ApplicationProcessRole::GuardianChatHost => None,
        }
    };

    let mut current = stat;
    for depth in 0..64 {
        if let Some(role) = attributed(current.pid, depth == 0) {
            return role;
        }
        let Some(parent) = by_pid.get(&current.parent_pid).copied() else {
            break;
        };
        if parent.pid <= 1 {
            break;
        }
        current = parent;
    }
    attributed(stat.process_group, stat.process_group == stat.pid)
        .unwrap_or(AttributedApplicationProcessRole::Unknown)
}

/// Attributes a process to its session owner. Ancestry is authoritative (catches Mutator-spawned
/// agents), with process group as fallback when an orphaned helper is reparented away while keeping
/// its launcher's pgrp.
fn attribute(
    stat: ProcessStat,
    by_pid: &BTreeMap<i32, ProcessStat>,
    membership: &SessionMembership,
) -> Attribution {
    let named = |pid: i32| -> Option<Attribution> {
        if pid == membership.broker_pid {
            return Some(Attribution::Broker);
        }
        if pid == membership.generation_pid {
            return Some(Attribution::Generation);
        }
        membership
            .applications
            .iter()
            .find(|(_, leader)| *leader == pid)
            .map(|(id, _)| Attribution::Application(id.clone()))
    };
    if let Some(attribution) = named(stat.pid) {
        return attribution;
    }
    let mut current = stat;
    // Bounded to prevent spinning on cycles in torn /proc reads.
    for _ in 0..64 {
        let Some(parent) = by_pid.get(&current.parent_pid).copied() else {
            break;
        };
        if let Some(attribution) = named(parent.pid) {
            return match attribution {
                Attribution::Broker => Attribution::SessionOther,
                other => other,
            };
        }
        if parent.pid <= 1 {
            break;
        }
        current = parent;
    }
    named(stat.process_group).map_or(Attribution::Outside, |attribution| match attribution {
        Attribution::Broker => Attribution::SessionOther,
        other => other,
    })
}

/// comm (field 2) may contain spaces and ')', so parse subsequent fields after the last ") ".
fn parse_process_stat(pid: i32, contents: &str) -> Option<ProcessStat> {
    let tail = &contents[contents.rfind(") ")? + 2..];
    let fields = tail.split_whitespace().collect::<Vec<_>>();
    // Field numbers from proc(5), which counts `pid` as 1; the first field here
    // is `state`, number 3.
    let field = |number: usize| -> u64 {
        fields
            .get(number - 3)
            .and_then(|value| value.parse().ok())
            .unwrap_or(0)
    };
    let signed = |number: usize| -> i32 {
        fields
            .get(number - 3)
            .and_then(|value| value.parse().ok())
            .unwrap_or(0)
    };
    Some(ProcessStat {
        pid,
        parent_pid: signed(4),
        process_group: signed(5),
        cpu_ticks: field(14).saturating_add(field(15)),
        start_ticks: field(22),
        threads: field(20),
        resident_pages: field(24),
        major_faults: field(12),
    })
}

fn parse_system_cpu(contents: &str) -> Option<SystemCpu> {
    let line = contents.lines().next()?;
    let mut fields = line.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let values = fields
        .filter_map(|field| field.parse::<u64>().ok())
        .collect::<Vec<_>>();
    if values.len() < 5 {
        return None;
    }
    Some(SystemCpu {
        user_ticks: values[0].saturating_add(values[1]),
        system_ticks: values[2],
        idle_ticks: values[3],
        iowait_ticks: values[4],
        total_ticks: values
            .iter()
            // Linux already includes guest and guest_nice in user and nice.
            .take(8)
            .fold(0_u64, |total, value| total.saturating_add(*value)),
    })
}

fn parse_meminfo(contents: &str, key: &str) -> u64 {
    contents
        .lines()
        .find_map(|line| {
            let value = line.strip_prefix(key)?;
            value.split_whitespace().next()?.parse().ok()
        })
        .unwrap_or(0)
}

fn parse_float(field: Option<&str>) -> f64 {
    field.and_then(|value| value.parse().ok()).unwrap_or(0.0)
}

pub struct Writer {
    directory: PathBuf,
    sequence: u64,
    session: Measurements,
    sampler: ProcessSampler,
    background_io: BackgroundIoSampler,
    started: Instant,
    last_capture: Instant,
}

impl Writer {
    /// Prepares the directory this session writes into, failing rather than
    /// running a desktop whose performance cannot be recorded.
    pub fn create(directory: &Path) -> Result<Self> {
        if !directory.is_absolute() {
            bail!(
                "performance directory {} must be an absolute path",
                directory.display()
            );
        }
        match fs::symlink_metadata(directory) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    bail!(
                        "{} is not a real directory; refusing to write performance snapshots there",
                        directory.display()
                    );
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(directory).with_context(|| {
                    format!("create performance directory {}", directory.display())
                })?;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("inspect performance directory {}", directory.display())
                })
            }
        }
        fs::set_permissions(
            directory,
            fs::Permissions::from_mode(SNAPSHOT_DIRECTORY_MODE),
        )
        .with_context(|| {
            format!(
                "make performance directory {} readable by the desktop user",
                directory.display()
            )
        })?;
        let now = crate::clock::measurement();
        Ok(Self {
            directory: directory.to_path_buf(),
            sequence: 0,
            session: Measurements::new(),
            sampler: ProcessSampler::new(),
            background_io: BackgroundIoSampler::new(),
            started: now,
            last_capture: now,
        })
    }

    pub fn capture(&mut self, context: &SnapshotContext) -> Snapshot {
        let now = crate::clock::measurement();
        let interval = now.saturating_duration_since(self.last_capture);
        self.last_capture = now;
        self.sequence = self.sequence.saturating_add(1);
        // Read the private-input mark before draining the counters: a lock
        // rising between the two reads leaves at most a key typed at that
        // instant in an ordinary interval, whereas the reverse order could
        // leave keys typed just before an unlock in the next ordinary one.
        let (private, measured) = {
            let _span = span(Phase::PerformanceDrain);
            let private = recorder().take_private_interval();
            let measured = recorder().take();
            (private, measured)
        };
        let (processes, system, background_io) = {
            let _span = span(Phase::PerformanceSample);
            let (processes, system) = self.sampler.sample(&context.membership, interval);
            (processes, system, self.background_io.report())
        };
        let window_control = crate::window_access::timing::take();
        let _span = span(Phase::PerformanceReport);
        assemble_snapshot(
            &mut self.session,
            context,
            SnapshotTiming {
                sequence: self.sequence,
                captured_unix_seconds: unix_seconds(crate::clock::measurement_wall()),
                session_uptime_seconds: crate::clock::measured_since(self.started).as_secs_f64(),
                interval_seconds: interval.as_secs_f64(),
            },
            private,
            &measured,
            SampledReports {
                window_control,
                system,
                processes,
                background_io,
            },
        )
    }

    /// Read background work's job cgroups between snapshots, so a job
    /// shorter than a snapshot's interval is still charged what it wrote.
    pub fn sample_background_io(&mut self) {
        self.background_io.tick();
    }

    pub fn write(&self, snapshot: &Snapshot) -> Result<()> {
        let encoded = {
            let _span = span(Phase::PerformanceEncode);
            let mut encoded =
                serde_json::to_vec(snapshot).context("encode the performance snapshot")?;
            encoded.push(b'\n');
            encoded
        };
        self.write_current(&encoded)?;
        self.append_history(&encoded)
    }

    pub fn capture_and_write(&mut self, context: &SnapshotContext) -> Result<Snapshot> {
        let _span = span(Phase::PerformanceSnapshot);
        let _identity = tracing::info_span!(
            "performance_snapshot",
            sequence = self.sequence.saturating_add(1)
        )
        .entered();
        let snapshot = self.capture(context);
        self.write(&snapshot)?;
        Ok(snapshot)
    }

    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn write_current(&self, encoded: &[u8]) -> Result<()> {
        let _span = span(Phase::PerformancePublish);
        // A reader must never see half a document, so the complete file is
        // written beside the published name and renamed over it.
        let staged = self.directory.join("current.json.staged");
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(SNAPSHOT_FILE_MODE)
            .open(&staged)
            .with_context(|| format!("create {}", staged.display()))?;
        file.write_all(encoded)
            .with_context(|| format!("write {}", staged.display()))?;
        // Deliberately skips fsync to avoid blocking on busy storage; sets mode explicitly to
        // override process umask.
        fs::set_permissions(&staged, fs::Permissions::from_mode(SNAPSHOT_FILE_MODE))
            .with_context(|| format!("make {} readable", staged.display()))?;
        let published = self.directory.join(CURRENT_FILE);
        fs::rename(&staged, &published).with_context(|| format!("publish {}", published.display()))
    }

    fn append_history(&self, encoded: &[u8]) -> Result<()> {
        let _span = span(Phase::PerformanceHistory);
        let history = self.directory.join(HISTORY_FILE);
        if fs::metadata(&history).is_ok_and(|metadata| metadata.len() >= MAX_HISTORY_BYTES) {
            fs::rename(&history, self.directory.join(PREVIOUS_HISTORY_FILE))
                .context("rotate the performance history")?;
        }
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(SNAPSHOT_FILE_MODE)
            .open(&history)
            .with_context(|| format!("open {}", history.display()))?;
        file.write_all(encoded)
            .with_context(|| format!("append {}", history.display()))?;
        fs::set_permissions(&history, fs::Permissions::from_mode(SNAPSHOT_FILE_MODE))
            .with_context(|| format!("make {} readable", history.display()))?;
        Ok(())
    }
}

struct SnapshotTiming {
    sequence: u64,
    captured_unix_seconds: i64,
    session_uptime_seconds: f64,
    interval_seconds: f64,
}

struct SampledReports {
    window_control: crate::window_access::timing::Trace,
    system: SystemReport,
    processes: ProcessReport,
    background_io: BackgroundIoReport,
}

#[must_use]
fn round_to_ten(value: f64) -> f64 {
    (value / 10.0).round() * 10.0 + 0.0
}

fn assemble_snapshot(
    session: &mut Measurements,
    context: &SnapshotContext,
    timing: SnapshotTiming,
    private: bool,
    measured: &Measurements,
    mut sampled: SampledReports,
) -> Snapshot {
    let (window_control, interval) = if private {
        session.counters[Counter::PrivateIntervals.index()] =
            session.counters[Counter::PrivateIntervals.index()].saturating_add(1);
        for group in [
            &mut sampled.processes.broker,
            &mut sampled.processes.generation,
            &mut sampled.processes.session_other,
        ] {
            group.cpu_percent = 0.0;
            group.cpu_seconds = 0.0;
        }
        // The exact machine CPU total minus the process groups kept above
        // would give back the processor time blanked here, so round the three
        // machine CPU figures to the nearest tenth of one processor.
        sampled.system.cpu_busy_percent = round_to_ten(sampled.system.cpu_busy_percent);
        sampled.system.cpu_user_percent = round_to_ten(sampled.system.cpu_user_percent);
        sampled.system.cpu_system_percent = round_to_ten(sampled.system.cpu_system_percent);
        (
            crate::window_access::timing::Trace::default(),
            MeasurementReport::default(),
        )
    } else {
        session.merge(measured);
        (sampled.window_control, measured.report())
    };
    Snapshot {
        schema: SNAPSHOT_SCHEMA,
        sequence: timing.sequence,
        run_id: context.run_id.clone(),
        broker_build_id: context.broker_build_id.clone(),
        generation_build_id: context.generation_build_id.clone(),
        generation_candidate_id: context.generation_candidate_id.clone(),
        captured_unix_seconds: timing.captured_unix_seconds,
        session_uptime_seconds: timing.session_uptime_seconds,
        interval_seconds: timing.interval_seconds,
        private,
        window_control,
        desktop: context.desktop.clone(),
        graphics: context.graphics.clone(),
        appearance: context.appearance.clone(),
        system: sampled.system,
        processes: sampled.processes,
        interval,
        session: session.report(),
        background_io: sampled.background_io,
    }
}

#[must_use]
fn unix_seconds(time: SystemTime) -> i64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

pub fn read_history(path: &Path) -> Result<Vec<Snapshot>> {
    let contents = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    contents
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let snapshot: Snapshot =
                serde_json::from_str(line).context("decode a recorded performance snapshot")?;
            if snapshot.schema != SNAPSHOT_SCHEMA {
                bail!(
                    "recorded performance snapshot declares schema {}; expected {SNAPSHOT_SCHEMA}",
                    snapshot.schema
                );
            }
            Ok(snapshot)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::ffi::OsStr;

    fn measurement_of(nanoseconds: &[u64]) -> Measurement {
        let mut measurement = Measurement::new();
        let atomic = LockedMeasurement::new();
        for value in nanoseconds {
            atomic.record(*value, None);
        }
        measurement.merge(&atomic.take());
        measurement
    }

    fn stat(pid: i32, parent_pid: i32, process_group: i32) -> ProcessStat {
        ProcessStat {
            pid,
            parent_pid,
            process_group,
            cpu_ticks: 0,
            start_ticks: u64::try_from(pid).unwrap_or_default().max(1),
            threads: 1,
            resident_pages: 0,
            major_faults: 0,
        }
    }

    fn write_process_stat(root: &Path, stat: ProcessStat) {
        let directory = root.join(stat.pid.to_string());
        fs::create_dir_all(&directory).unwrap();
        let line = format!(
            "{} (fixture) S {} {} 0 0 -1 0 0 0 {} 0 {} 0 0 0 20 0 {} 0 {} 0 {}\n",
            stat.pid,
            stat.parent_pid,
            stat.process_group,
            stat.major_faults,
            stat.cpu_ticks,
            stat.threads,
            stat.start_ticks,
            stat.resident_pages,
        );
        seeddesk_atomic_file::write(directory.join("stat"), line).unwrap();
    }

    fn context() -> SnapshotContext {
        SnapshotContext {
            run_id: "run".to_owned(),
            broker_build_id: "broker".to_owned(),
            generation_build_id: "generation".to_owned(),
            generation_candidate_id: "candidate".to_owned(),
            membership: SessionMembership {
                broker_pid: std::process::id() as i32,
                generation_pid: 0,
                applications: Vec::new(),
                application_process_roles: Vec::new(),
            },
            desktop: DesktopReport {
                outputs: 2,
                windows: 3,
                windows_drawn: 2,
                popups: 1,
                applications_running: 2,
                session_active: true,
                generation_failed: false,
            },
            graphics: GraphicsReport {
                devices: vec![RenderDeviceReport {
                    driver: "amdgpu".to_owned(),
                    export_fence: true,
                    fencing: true,
                    instancing: true,
                    blit: true,
                    gpu_timing: true,
                    renderer: Some(ActiveRendererReport::of_daemon(
                        crate::renderer_protocol::TransportKind::DmaBufSyncFile,
                        "renderer-build",
                        "0000:01:00.0",
                    )),
                }],
                displays: vec![DisplayReport {
                    output: "card0_dp_1".to_owned(),
                    width: 3840,
                    height: 2160,
                    refresh_mhz: 144_000,
                    refresh_period_ms: 6.944,
                    scale_percent: 150,
                    scanout_pixels: 8_294_400,
                    format: "XR24".to_owned(),
                    modifier: "linear".to_owned(),
                    overlay_planes: 1,
                    cursor_planes: 1,
                    device: Some(0),
                }],
            },
            appearance: Some(AppearanceReport::of(
                Some(&crate::desktop_protocol::ThemeTag::BuiltIn(
                    "paper".to_owned(),
                )),
                true,
                2,
                true,
            )),
        }
    }

    #[test]
    fn cadence_capture_window_names_and_formatting_contracts() {
        let max_str = MAX_SNAPSHOT_INTERVAL_SECONDS.to_string();
        let cadence_cases: &[(Option<&str>, Duration)] = &[
            (None, SNAPSHOT_INTERVAL),
            (
                Some("1"),
                Duration::from_secs(MIN_SNAPSHOT_INTERVAL_SECONDS),
            ),
            (Some(" 5 "), Duration::from_secs(5)),
            (
                Some(&max_str),
                Duration::from_secs(MAX_SNAPSHOT_INTERVAL_SECONDS),
            ),
            (Some("0"), SNAPSHOT_INTERVAL),
            (Some("3601"), SNAPSHOT_INTERVAL),
            (Some("-1"), SNAPSHOT_INTERVAL),
            (Some(""), SNAPSHOT_INTERVAL),
            (Some("often"), SNAPSHOT_INTERVAL),
            (Some("1.5"), SNAPSHOT_INTERVAL),
        ];
        for &(raw, expected) in cadence_cases {
            assert_eq!(
                snapshot_interval_from(raw.map(OsStr::new)),
                expected,
                "{raw:?}"
            );
        }

        const BAD_WINDOWS: &[(u64, u64)] = &[
            (0, 10),
            (MAX_CAPTURE_INTERVAL_SECONDS + 1, 10),
            (1, 0),
            (5, 4),
            (1, MAX_CAPTURE_WINDOW_SECONDS + 1),
        ];
        for &(interval, window) in BAD_WINDOWS {
            assert!(
                CaptureWindow::declared(interval, window).is_err(),
                "{interval}s/{window}s"
            );
        }
        let window = CaptureWindow::declared(1, 30).unwrap();
        assert_eq!(
            (window.interval, window.duration),
            (Duration::from_secs(1), Duration::from_secs(30))
        );

        let max_name = "a".repeat(MAX_SAMPLE_NAME_BYTES);
        let too_long = "a".repeat(MAX_SAMPLE_NAME_BYTES + 1);
        for (name, ok) in [
            ("scene.compose", true),
            ("a", true),
            ("state_migrate", true),
            ("x9.y_z", true),
            ("notes-2026", true),
            (max_name.as_str(), true),
            ("", false),
            ("Scene", false),
            ("window title", false),
            ("/home/seeddesk/secret.txt", false),
            ("café", false),
            (too_long.as_str(), false),
        ] {
            assert_eq!(valid_sample_name(name), ok, "{name}");
        }

        let long_hw = "X".repeat(200);
        for name in ["eDP-1", "card0-DP-1", "HDMI-A-2", "", long_hw.as_str()] {
            let key = normalized_key(name);
            assert!(valid_sample_name(&key), "{name:?} -> {key:?}");
        }
        assert_eq!(normalized_key("card0-DP-1"), "card0_dp_1");
        assert_eq!(normalized_key(""), "unnamed");

        for (code, expected) in [
            (0x3432_5258, "XR24"),
            (0x3432_5241, "AR24"),
            (0, "0x00000000"),
        ] {
            assert_eq!(format_code(code), expected);
        }
        for (modifier, expected) in [
            (0, "linear"),
            (0x00ff_ffff_ffff_ffff, "invalid"),
            (0x0300_0000_0000_0016, "nvidia:0x0300000000000016"),
            (0x0200_0000_0000_0001, "amd:0x0200000000000001"),
            (0xfe00_0000_0000_0001, "0xfe00000000000001"),
        ] {
            assert_eq!(modifier_name(modifier), expected);
        }
    }

    #[test]
    fn locked_measurement_serialization_poison_saturation_and_histogram_contracts() {
        use std::sync::{mpsc, Arc};
        let slot = Arc::new(LockedMeasurement::new());
        let mut recording = slot.0.lock().unwrap();
        let (tx, rx) = mpsc::channel();
        let drainer = {
            let slot = Arc::clone(&slot);
            std::thread::spawn(move || {
                tx.send(()).unwrap();
                slot.take()
            })
        };
        rx.recv().unwrap();
        assert!(slot.0.try_lock().is_err());
        recording.record_with_cpu(17, Some(9));
        drop(recording);
        fn assert_meas(m: &Measurement, exp: [u64; 6]) {
            assert_eq!(
                [
                    m.count,
                    m.total_ns,
                    m.min_ns,
                    m.max_ns,
                    m.cpu_samples,
                    m.cpu_ns
                ],
                exp
            );
            assert_eq!(m.buckets.iter().sum::<u64>(), exp[0]);
        }
        let first = drainer.join().unwrap();
        assert_meas(&first, [1, 17, 17, 17, 1, 9]);

        let mut draining = slot.0.lock().unwrap();
        let (tx, rx) = mpsc::channel();
        let recorder = {
            let slot = Arc::clone(&slot);
            std::thread::spawn(move || {
                tx.send(()).unwrap();
                slot.record(23, Some(11));
            })
        };
        rx.recv().unwrap();
        assert!(slot.0.try_lock().is_err());
        assert!(std::mem::take(&mut *draining).is_empty());
        drop(draining);
        recorder.join().unwrap();
        assert_meas(&slot.take(), [1, 23, 23, 23, 1, 11]);

        let slot = LockedMeasurement::new();
        slot.record(7, Some(3));
        assert_meas(&slot.take(), [1, 7, 7, 7, 1, 3]);
        assert!(slot.take().is_empty());
        let _ = std::panic::catch_unwind(|| {
            let mut guard = slot.0.lock().unwrap();
            guard.record_with_cpu(11, Some(5));
            panic!("poison slot");
        });
        slot.record(13, None);
        assert_meas(&slot.take(), [2, 24, 11, 13, 1, 5]);

        let sat = LockedMeasurement::new();
        sat.record(u64::MAX, Some(u64::MAX));
        sat.record(1, Some(1));
        let sample = sat.take();
        assert_eq!(
            [
                sample.count,
                sample.total_ns,
                sample.cpu_ns,
                sample.cpu_samples,
                sample.min_ns
            ],
            [2, u64::MAX, u64::MAX, 2, 1]
        );

        for value in [
            0_u64,
            1,
            3,
            4,
            7,
            8,
            9,
            15,
            1_000,
            1_000_000,
            16_000_000_000,
        ] {
            let index = bucket_index(value);
            assert!(
                index < BUCKETS && bucket_upper_value(index) >= value,
                "{value}"
            );
            if value > 0 {
                assert!(bucket_index(value) >= bucket_index(value - 1));
            }
        }
        for index in SUB_BUCKETS as usize..BUCKETS {
            let (upper, previous) = (bucket_upper_value(index), bucket_upper_value(index - 1));
            assert!(upper > previous && (upper - previous) as f64 <= previous as f64 * 0.30 + 1.0);
        }

        let report = measurement_of(&(1..=1000).map(|v| v * 1000).collect::<Vec<_>>()).report();
        assert_eq!(report.count, 1000);
        assert!(report.p50_ms >= 0.5 && report.p50_ms <= 0.65);
        assert!(report.p99_ms >= 0.99 && report.p99_ms <= 1.0);
        assert!((report.max_ms - 1.0).abs() < 1e-9 && (report.min_ms - 0.001).abs() < 1e-9);
        assert!(report.mean_ms > 0.4 && report.mean_ms < 0.6);

        let cpu_slot = LockedMeasurement::new();
        cpu_slot.record(10_000_000, Some(1_000_000));
        cpu_slot.record(10_000_000, Some(3_000_000));
        let mut with_cpu = Measurement::new();
        with_cpu.merge(&cpu_slot.take());
        let r = with_cpu.report();
        assert!((r.total_ms - 20.0).abs() < 1e-9 && r.cpu_ms == Some(4.0));

        let no_cpu_slot = LockedMeasurement::new();
        no_cpu_slot.record(5_000_000, None);
        let mut no_cpu = Measurement::new();
        no_cpu.merge(&no_cpu_slot.take());
        assert_eq!(no_cpu.report().cpu_ms, None);
        assert!(!serde_json::to_string(&no_cpu.report())
            .unwrap()
            .contains("cpu_ms"));

        assert_eq!(Measurement::new().report(), PhaseReport::default());

        let mut merged = measurement_of(&[10, 20, 30]);
        merged.merge(&measurement_of(&[5, 4_000]));
        let mr = merged.report();
        assert_eq!(mr.count, 5);
        assert!((mr.total_ms - milliseconds(4_065)).abs() < 1e-12);
        assert!((mr.max_ms - milliseconds(4_000)).abs() < 1e-12);
        assert!((mr.min_ms - milliseconds(5)).abs() < 1e-12);
    }

    #[test]
    fn thread_cpu_clock_and_draw_span_advance() {
        let before = thread_cpu_nanoseconds().expect("Linux thread CPU clock");
        let mut total = 0_u64;
        for value in 0..2_000_000_u64 {
            total = total.wrapping_add(value * 3);
        }
        assert_ne!(total, u64::MAX);
        assert!(thread_cpu_nanoseconds().unwrap() > before);

        let _ = take_draw_nanoseconds();
        {
            let _span = draw_span();
        }
        assert!(take_draw_nanoseconds() > 0);
    }

    #[test]
    fn registry_slots_single_drain_and_keyed_group_bounds() {
        for (i, phase) in Phase::ALL.into_iter().enumerate() {
            assert_eq!(phase.index(), i, "{}", phase.name());
        }
        for (i, counter) in Counter::ALL.into_iter().enumerate() {
            assert_eq!(counter.index(), i, "{}", counter.name());
        }
        for (i, stall) in Stall::ALL.into_iter().enumerate() {
            assert_eq!(stall.index(), i, "{}", stall.name());
        }
        for (i, pass) in GpuPass::ALL.into_iter().enumerate() {
            assert_eq!(pass.index(), i, "{}", pass.key());
        }
        for (i, group) in KeyedGroup::ALL.into_iter().enumerate() {
            assert_eq!(group.index(), i, "{group:?}");
        }
        let phase_names = Phase::ALL.map(Phase::name);
        let counter_names = Counter::ALL.map(Counter::name);
        let stall_names = Stall::ALL.map(Stall::name);
        let pass_keys = GpuPass::ALL.map(GpuPass::key);
        let kind_keys = GpuProgramKind::ALL.map(GpuProgramKind::key);
        let reason_keys: Vec<_> = BrokerFrameReason::ALL.iter().map(|r| r.key()).collect();
        for names in [
            &phase_names[..],
            &counter_names[..],
            &stall_names[..],
            &pass_keys[..],
            &kind_keys[..],
            &reason_keys[..],
        ] {
            assert_eq!(names.iter().collect::<BTreeSet<_>>().len(), names.len());
            for name in names {
                assert!(valid_sample_name(name), "{name}");
            }
        }
        for name in stall_names {
            assert!(!phase_names.contains(&name), "{name}");
        }

        let recorder = Recorder::new();
        recorder.record(
            Phase::FrameRender,
            Duration::from_micros(500),
            Some(Duration::from_micros(400)),
        );
        recorder.increment(Counter::FramesQueued);
        recorder.record_keyed_duration(KeyedGroup::Output, "edp_1", Duration::from_millis(2));
        let first = recorder.take();
        assert_eq!(first.phases[Phase::FrameRender.index()].count, 1);
        assert_eq!(first.counters[Counter::FramesQueued.index()], 1);
        assert_eq!(first.keyed[KeyedGroup::Output.index()]["edp_1"].count, 1);
        let second = recorder.take();
        assert!(second.phases[Phase::FrameRender.index()].is_empty());
        assert_eq!(second.counters[Counter::FramesQueued.index()], 0);
        assert!(second.keyed[KeyedGroup::Output.index()].is_empty());

        recorder.record_generation_samples(&[GenerationSample {
            name: "Untitled Document - Editor".to_owned(),
            count: 1,
            total_ns: 1,
            max_ns: 1,
        }]);
        let refused = recorder.take();
        assert!(refused.keyed[KeyedGroup::Generation.index()].is_empty());
        assert_eq!(refused.counters[Counter::SamplesRefused.index()], 1);
        let samples = (0..MAX_GENERATION_SAMPLES + 8)
            .map(|i| GenerationSample {
                name: format!("sample.{i}"),
                count: 1,
                total_ns: 10,
                max_ns: 10,
            })
            .collect::<Vec<_>>();
        recorder.record_generation_samples(&samples);
        let bounded = recorder.take();
        assert_eq!(
            bounded.keyed[KeyedGroup::Generation.index()].len(),
            MAX_GENERATION_SAMPLES
        );
        assert_eq!(bounded.counters[Counter::SamplesRefused.index()], 8);

        recorder.record(
            Phase::ApplicationSpawn,
            Duration::from_micros(3400),
            Some(Duration::from_micros(2300)),
        );
        recorder.record_keyed_duration(
            KeyedGroup::ApplicationLaunch,
            "terminal.process",
            Duration::from_millis(40),
        );
        recorder.record_keyed_duration(
            KeyedGroup::ApplicationLaunch,
            "terminal.window",
            Duration::from_millis(480),
        );
        let launch_report = recorder.take().report();
        assert_eq!(
            launch_report.application_launch["terminal.process"].count,
            1
        );
        let window = &launch_report.application_launch["terminal.window"];
        assert!(
            (window.max_ms - 480.0).abs() < 1.0
                && window.max_ms > launch_report.phases["application_spawn"].max_ms * 100.0
        );

        recorder.record_keyed_duration(
            KeyedGroup::PresentationInterval,
            "card1_dp_2",
            Duration::from_micros(6_944),
        );
        recorder.record_keyed_duration(
            KeyedGroup::PresentationInterval,
            "card1_dp_2",
            Duration::from_millis(4_700),
        );
        recorder.record_keyed_duration(
            KeyedGroup::PresentationInterval,
            "Display Port /1",
            Duration::from_millis(7),
        );
        let pi_report = recorder.take().report();
        assert_eq!(pi_report.presentation_intervals["card1_dp_2"].count, 2);
        assert!((pi_report.presentation_intervals["card1_dp_2"].max_ms - 4_700.0).abs() < 0.001);
        assert!(!pi_report
            .presentation_intervals
            .contains_key("Display Port /1"));
        assert_eq!(
            KeyedGroup::PresentationInterval.max_names(),
            MAX_ORDINARY_KEYED_NAMES
        );

        for key in &reason_keys {
            recorder.record_keyed(
                KeyedGroup::Output,
                &format!("card10_dp_mst_12.broker_frames.{key}"),
                1,
                0,
                0,
            );
        }
        let m = recorder.take();
        assert_eq!(m.counters[Counter::SamplesRefused.index()], 0);
        assert_eq!(m.keyed[KeyedGroup::Output.index()].len(), reason_keys.len());

        for i in 0..KeyedGroup::Output.max_names() + 5 {
            recorder.record_keyed_duration(
                KeyedGroup::Output,
                &format!("output.{i}"),
                Duration::from_micros(1),
            );
        }
        let m = recorder.take();
        assert_eq!(
            m.keyed[KeyedGroup::Output.index()].len(),
            KeyedGroup::Output.max_names()
        );
        assert_eq!(m.counters[Counter::SamplesRefused.index()], 5);

        let first_interval = Recorder::new();
        for i in 0..KeyedGroup::Output.max_names() {
            first_interval.record_keyed_duration(
                KeyedGroup::Output,
                &format!("first.{i}"),
                Duration::from_micros(1),
            );
        }
        let later_interval = Recorder::new();
        later_interval.record_keyed_duration(
            KeyedGroup::Output,
            "later.output",
            Duration::from_micros(1),
        );
        let mut session = first_interval.take();
        session.merge(&later_interval.take());
        assert_eq!(
            session.keyed[KeyedGroup::Output.index()].len(),
            KeyedGroup::Output.max_names()
        );
        assert_eq!(session.counters[Counter::SamplesRefused.index()], 1);
    }

    #[test]
    fn gpu_passes_programs_appearance_and_daemon_frames_contracts() {
        use crate::desktop_protocol::ThemeTag;
        use crate::renderer_protocol::{CompletedGpuFrames, RendererPassTimings};

        let recorder = Recorder::new();
        recorder.record_gpu_pass(GpuPass::BackdropBlur, Duration::from_micros(800));
        recorder.record_gpu_pass(GpuPass::BackdropBlur, Duration::from_micros(400));
        recorder.record_gpu_pass(GpuPass::Shell, Duration::from_micros(100));
        recorder.record_output_gpu("card0_dp_1", Duration::from_micros(1_300));
        let first = recorder.take();
        let report = first.report();
        assert_eq!(report.gpu_passes["backdrop_blur"].count, 2);
        assert_eq!(report.gpu_passes["backdrop_blur"].max_ms, 0.8);
        assert_eq!(report.gpu_passes["shell"].count, 1);
        assert_eq!(report.gpu_passes["shell"].cpu_ms, None);
        assert!(!report.gpu_passes.contains_key("windows"));
        assert_eq!(report.outputs["card0_dp_1.gpu"].count, 1);
        assert!(recorder.take().report().gpu_passes.is_empty());
        recorder.record_gpu_pass(GpuPass::BackdropBlur, Duration::from_micros(200));
        let mut session = first;
        session.merge(&recorder.take());
        assert_eq!(session.report().gpu_passes["backdrop_blur"].count, 3);

        let prog_rec = Recorder::new();
        for kind in GpuProgramKind::ALL {
            prog_rec.record_gpu_program_compiled(kind, Duration::from_millis(3));
        }
        prog_rec
            .record_gpu_program_compiled(GpuProgramKind::ScreenEffect, Duration::from_millis(9));
        prog_rec.increment(Counter::GpuProgramCacheHits);
        prog_rec.increment(Counter::GpuProgramCompileFailures);
        prog_rec.record_keyed_duration(
            KeyedGroup::GpuProgram,
            "vec4 seeddesk_effect(vec2 at, vec4 colour)",
            Duration::from_millis(1),
        );
        let measured = prog_rec.take();
        let report = measured.report();
        let expected_keys: Vec<_> = GpuProgramKind::ALL
            .map(GpuProgramKind::key)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let actual_keys: Vec<_> = report.gpu_programs.keys().map(String::as_str).collect();
        assert_eq!(actual_keys, expected_keys);
        assert_eq!(report.gpu_programs["screen_effect"].count, 2);
        assert_eq!(report.gpu_programs["screen_effect"].max_ms, 9.0);
        assert_eq!(
            report.counters["gpu_programs_compiled"],
            GpuProgramKind::ALL.len() as u64 + 1
        );
        assert_eq!(report.counters["gpu_program_cache_hits"], 1);
        assert_eq!(report.counters["gpu_program_compile_failures"], 1);
        assert_eq!(report.counters["samples_refused"], 1);
        prog_rec.record_keyed_duration(
            KeyedGroup::GpuProgram,
            "another.kind",
            Duration::from_millis(1),
        );
        let mut prog_session = measured;
        prog_session.merge(&prog_rec.take());
        assert_eq!(
            prog_session.keyed[KeyedGroup::GpuProgram.index()].len(),
            GpuProgramKind::ALL.len()
        );

        let built_in =
            AppearanceReport::of(Some(&ThemeTag::BuiltIn("paper".to_owned())), true, 3, false);
        assert_eq!(built_in.theme_source, "built_in");
        assert_eq!(built_in.theme.as_deref(), Some("paper"));
        assert_eq!(built_in.window_effects, 3);
        let repo = AppearanceReport::of(Some(&ThemeTag::AssetRepository), false, 0, true);
        assert_eq!(
            (repo.theme_source.as_str(), repo.theme),
            ("asset_repository", None)
        );
        for theme in [
            None,
            Some(ThemeTag::Unknown),
            Some(ThemeTag::BuiltIn("repository:my-repo:ocean".to_owned())),
            Some(ThemeTag::BuiltIn("Paper".to_owned())),
        ] {
            let r = AppearanceReport::of(theme.as_ref(), false, 0, false);
            assert_eq!(
                (r.theme_source.as_str(), r.theme),
                ("unknown", None),
                "{theme:?}"
            );
        }
        let gauge = Recorder::new();
        assert_eq!(gauge.theme(), None);
        gauge.report_theme(ThemeTag::BuiltIn("sci-fi".to_owned()));
        assert_eq!(gauge.theme(), Some(ThemeTag::BuiltIn("sci-fi".to_owned())));
        gauge.report_theme(ThemeTag::BuiltIn("repository:my-repo:ocean".to_owned()));
        assert_eq!(gauge.theme(), Some(ThemeTag::Unknown));
        assert_eq!(gauge.take().counters[Counter::SamplesRefused.index()], 1);
        assert_eq!(gauge.theme(), Some(ThemeTag::Unknown));

        let daemon = Recorder::new();
        let mut gpu = CompletedGpuFrames::default();
        gpu.add(1_500);
        gpu.add(3_500);
        let timings = RendererPassTimings {
            total_us: 4_000,
            completed_gpu: Some(gpu),
            ..RendererPassTimings::default()
        };
        daemon.record_daemon_frame("card1_dp_2", true, &timings);
        daemon.record_daemon_frame("card1_dp_2", false, &RendererPassTimings::default());
        let dr = daemon.take().report();
        assert_eq!(dr.outputs["card1_dp_2.daemon_frame"].count, 1);
        assert_eq!(dr.outputs["card1_dp_2.daemon_frame"].max_ms, 4.0);
        let dgpu = &dr.outputs["card1_dp_2.daemon_gpu"];
        assert_eq!((dgpu.count, dgpu.total_ms, dgpu.max_ms), (2, 5.0, 3.5));
        assert!(!dr.outputs.contains_key("card1_dp_2.gpu") && dr.gpu_passes.is_empty());
        assert_eq!(
            serde_json::from_str::<MeasurementReport>(&serde_json::to_string(&dr).unwrap())
                .unwrap(),
            dr
        );
    }

    #[test]
    fn completed_daemon_flips_count_per_display_apart_from_drawn_frames() {
        let recorder = Recorder::new();
        let drawn = crate::renderer_protocol::RendererPassTimings::default();
        recorder.record_daemon_frame("card1_dp_1", true, &drawn);
        recorder.record_daemon_frame("card1_dp_2", true, &drawn);
        recorder.record_daemon_page_flip("card1_dp_2");
        recorder.record_daemon_page_flip("card1_dp_2");
        let first = recorder.take();
        let interval = first.report().outputs;
        assert_eq!(interval["card1_dp_1.daemon_frame"].count, 1);
        assert!(!interval.contains_key("card1_dp_1.daemon_page_flips"));
        assert_eq!(interval["card1_dp_2.daemon_page_flips"].count, 2);

        // The next interval starts over while the session keeps the total.
        recorder.record_daemon_page_flip("card1_dp_2");
        let second = recorder.take();
        assert_eq!(
            second.report().outputs["card1_dp_2.daemon_page_flips"].count,
            1
        );
        let mut session = first;
        session.merge(&second);
        assert_eq!(
            session.report().outputs["card1_dp_2.daemon_page_flips"].count,
            3
        );
    }

    #[test]
    fn a_renderer_is_recorded_by_build_transport_and_device_and_no_other_text() {
        use crate::renderer_protocol::TransportKind;
        let report = ActiveRendererReport::of_daemon(
            TransportKind::DmaBufSyncFile,
            "0123abcd-dirty",
            "0000:01:00.0",
        );
        assert_eq!(
            serde_json::to_value(&report).unwrap(),
            serde_json::json!({
                "transport": "dma_buf_sync_file",
                "build_id": "0123abcd-dirty",
                "device": "0000:01:00.0",
            })
        );
        let strange = ActiveRendererReport::of_daemon(
            TransportKind::MemfdShm,
            "/home/somebody/build",
            "4c6c766d70697065",
        );
        assert_eq!(strange.transport, RendererTransport::MemfdShm);
        assert_eq!(
            strange.build_id.as_deref(),
            Some(crate::build_identity::UNIDENTIFIED_BUILD_ID)
        );
        assert_eq!(strange.device.as_deref(), Some("other"));
        assert_eq!(
            serde_json::to_value(ActiveRendererReport::default()).unwrap(),
            serde_json::json!({"transport": "broker_only"})
        );
    }

    #[test]
    fn fallback_reasons_tell_a_broken_daemon_from_what_the_broker_draws_by_design() {
        for reason in BrokerFrameReason::ALL {
            assert_eq!(BrokerFrameReason::from_key(reason.key()), Some(*reason));
        }
        assert_eq!(BrokerFrameReason::from_key("not_a_reason"), None);
        for reason in [
            BrokerFrameReason::BufferLayout,
            BrokerFrameReason::DaemonFailed,
            BrokerFrameReason::DaemonUnavailable,
            BrokerFrameReason::DeviceLost,
            BrokerFrameReason::SwapchainRefused,
        ] {
            assert!(!reason.is_expected(), "{reason:?}");
        }
        for reason in [
            BrokerFrameReason::HeldDesktop,
            BrokerFrameReason::ShellArtPresented,
            BrokerFrameReason::Magnified,
            BrokerFrameReason::Rotated,
            BrokerFrameReason::DirectScanout,
        ] {
            assert!(reason.is_expected(), "{reason:?}");
        }
    }

    #[test]
    fn application_work_frames_interactions_and_operations_contracts() {
        use crate::application_frames::{FrameObservation, UNREGISTERED_APPLICATION};
        use crate::application_performance_protocol::interactions::{
            InteractionContext, InteractionTiming, InteractionView,
        };
        use crate::application_performance_protocol::operations::{
            Operation, OperationContext, OperationSample,
        };

        let recorder = Recorder::new();
        let mut batch = InteractionBatch::default();
        let ictx = InteractionContext {
            build_id: "a".repeat(40),
            observed_unix_ms: 1000,
            view: InteractionView::Conversation,
            logical_width: 1920,
            logical_height: 1046,
            scale_percent: 200,
            refresh_millihertz: 144_000,
            items: 512,
            updating: true,
        };
        batch.record(InteractionTiming::FirstInputToPresent, 500_000, &ictx);
        recorder.record_application_interaction("mutator", &batch);
        let first = recorder.take();
        assert!(recorder.take().report().application_interactions.is_empty());
        let mut session = Measurements::new();
        session.merge(&first);
        for i in 0..MAX_INTERACTION_GROUPS + 1 {
            recorder.record_application_interaction(&format!("app{i}"), &batch);
        }
        let second = recorder.take();
        assert_eq!(second.report().counters["samples_refused"], 1);
        session.merge(&second);
        let report = session.report();
        assert_eq!(
            report.application_interactions.len(),
            MAX_INTERACTION_GROUPS
        );
        assert_eq!(report.counters["samples_refused"], 2);
        let slow = &report.application_interactions["mutator.text_selection"].timings
            ["first_input_to_present"];
        assert_eq!((slow.max_us, &slow.worst), (500_000, &ictx));
        let encoded = serde_json::to_string(&report).unwrap();
        assert_eq!(
            serde_json::from_str::<MeasurementReport>(&encoded).unwrap(),
            report
        );
        assert!(!encoded.contains("conversation_id") && !encoded.contains("pointer_x"));

        let op_rec = Recorder::new();
        let sample = OperationSample {
            build_id: "b".repeat(40),
            started_unix_us: 1_788_000_000_000_123,
            started_monotonic_us: 20_123,
            elapsed_us: 500_000,
            cpu_us: Some(400_000),
            context: OperationContext {
                items: 512,
                ..Default::default()
            },
            work_units: Some(32),
        };
        let op_batch = OperationBatch {
            operation: Operation::WorkspaceManagerPoll,
            timing: OperationDistribution::new(sample.clone()),
        };
        op_rec.record_application_operation("mutator", &op_batch);
        let first_op = op_rec.take();
        assert!(op_rec.take().report().application_operations.is_empty());
        let mut op_session = Measurements::new();
        op_session.merge(&first_op);
        for i in 0..MAX_INTERACTION_GROUPS + 1 {
            op_rec.record_application_operation(&format!("app{i}"), &op_batch);
        }
        let second_op = op_rec.take();
        assert_eq!(second_op.report().counters["samples_refused"], 1);
        op_session.merge(&second_op);
        let op_report = op_session.report();
        assert_eq!(
            op_report.application_operations.len(),
            MAX_INTERACTION_GROUPS
        );
        assert_eq!(op_report.counters["samples_refused"], 2);
        let decoded: MeasurementReport =
            serde_json::from_slice(&serde_json::to_vec(&op_report).unwrap()).unwrap();
        assert_eq!(decoded, op_report);
        let ops = &decoded.application_operations["mutator"];
        let worst = ops["workspace_manager_poll"].as_ref().unwrap();
        assert_eq!(
            (&worst.worst, worst.max_us, ops["draw"].is_none()),
            (&sample, 500_000, true)
        );
        let dir = tempfile::tempdir().unwrap();
        let mut writer = Writer::create(dir.path()).unwrap();
        let mut snap = writer.capture(&context());
        snap.interval = first_op.report();
        snap.session = op_report;
        writer.write(&snap).unwrap();
        let current: Snapshot =
            serde_json::from_slice(&fs::read(dir.path().join(CURRENT_FILE)).unwrap()).unwrap();
        let history = read_history(&dir.path().join(HISTORY_FILE)).unwrap();
        assert_eq!(
            current.interval.application_operations,
            snap.interval.application_operations
        );
        assert_eq!(
            history[0].session.application_operations,
            snap.session.application_operations
        );

        let work_rec = Recorder::new();
        work_rec.record_application_sample(
            "mutator",
            ApplicationPhase::Layout,
            4,
            800_000,
            300_000,
        );
        work_rec.record_application_sample(
            "ignored-invalid-shape",
            ApplicationPhase::Paint,
            0,
            10,
            10,
        );
        work_rec.record_application_sample("a-b", ApplicationPhase::Event, 1, 10, 10);
        work_rec.record_application_sample("a_b", ApplicationPhase::Event, 1, 10, 10);
        let wr = work_rec.take().report();
        assert_eq!(wr.application_work["mutator.layout"].count, 4);
        assert_eq!(wr.application_work["a-b.event"].count, 1);
        assert_eq!(wr.application_work["a_b.event"].count, 1);
        assert_eq!(wr.counters["samples_refused"], 1);
        assert!((wr.application_work["mutator.layout"].total_ms - 0.8).abs() < 1e-12);
        let bounded = Recorder::new();
        for app in 0..crate::desktop_protocol::MAX_APPLICATIONS {
            for phase in ApplicationPhase::ALL {
                bounded.record_application_sample(&format!("app{app}"), phase, 1, 10, 10);
            }
        }
        bounded.record_application_sample(
            "one_app_past_the_registry",
            ApplicationPhase::Event,
            1,
            10,
            10,
        );
        let br = bounded.take().report();
        assert_eq!(
            (br.application_work.len(), br.counters["samples_refused"]),
            (
                crate::desktop_protocol::MAX_APPLICATIONS * ApplicationPhase::ALL.len(),
                1
            )
        );

        let period = Duration::from_nanos(6_944_444);
        let late = FrameObservation {
            unmeasured: None,
            pacing_periods: Some(2),
            work: Some((Duration::from_millis(14), period)),
            response: None,
        };
        let frame_rec = Recorder::new();
        frame_rec.record_application_frame("appearance-control", &late);
        frame_rec.record_application_frame("appearance-control", &late);
        frame_rec.record_application_frame(UNREGISTERED_APPLICATION, &FrameObservation::default());
        frame_rec.record_application_frame("Firefox — my bank", &late);
        let fi = frame_rec.take();
        let fr = fi.report();
        assert_eq!(
            fr.application_frames.keys().collect::<Vec<_>>(),
            ["appearance-control", UNREGISTERED_APPLICATION]
        );
        let app_f = &fr.application_frames["appearance-control"];
        assert_eq!(
            [
                app_f.frames,
                app_f.measured_frames,
                app_f.late_frames,
                app_f.pacing.p50_periods
            ],
            [2, 2, 2, 2]
        );
        assert_eq!(fr.application_frames[UNREGISTERED_APPLICATION].frames, 1);
        assert_eq!(fr.counters["samples_refused"], 1);
        assert!(frame_rec.take().report().application_frames.is_empty());
        let mut f_sess = Measurements::new();
        f_sess.merge(&fi);
        f_sess.merge(&fi);
        assert_eq!(
            f_sess.report().application_frames["appearance-control"].late_frames,
            4
        );
        let f_bound = Recorder::new();
        for app in 0..=crate::desktop_protocol::MAX_APPLICATIONS {
            f_bound.record_application_frame(&format!("app{app}"), &late);
        }
        f_bound.record_application_frame("one_past_the_registry_and_its_shared_key", &late);
        let fbr = f_bound.take().report();
        assert_eq!(
            fbr.application_frames.len(),
            crate::desktop_protocol::MAX_APPLICATIONS + 1
        );
        assert_eq!(fbr.counters["samples_refused"], 1);
    }

    #[test]
    fn cadence_cursor_wait_and_stall_contracts() {
        let mut cadence = CadenceDistribution::new();
        for _ in 0..96 {
            cadence.record(1);
        }
        for p in [2, 5, 7, 200] {
            cadence.record(p);
        }
        let cr = cadence.report();
        let got = [
            cr.intervals,
            cr.periods,
            cr.skipped_periods,
            cr.on_clock,
            cr.max_periods,
            cr.p50_periods,
            cr.p90_periods,
            cr.p99_periods,
        ];
        assert_eq!(got, [100, 310, 210, 96, 200, 1, 1, 7]);
        assert!(cr.mean_periods > 3.0 && cr.mean_periods < 3.2);
        let mut steady = CadenceDistribution::new();
        for _ in 0..1000 {
            steady.record(1);
        }
        let sr = steady.report();
        assert_eq!(
            [sr.skipped_periods, sr.on_clock, sr.p99_periods],
            [0, sr.intervals, 1]
        );
        assert!((sr.mean_periods - 1.0).abs() < 1e-9);

        let rec = Recorder::new();
        rec.record_flip_cadence("edp_1", 1);
        rec.record_flip_cadence("edp_1", 3);
        rec.record_flip_cadence("card1_dp_2", 1);
        rec.record_flip_cadence("edp_1", 0);
        rec.record_flip_cadence("Display Port /1", 1);
        for i in 0..MAX_ORDINARY_KEYED_NAMES * 2 {
            rec.record_flip_cadence(&format!("connector_{i}"), 1);
        }
        let measured = rec.take();
        let fr = measured.report();
        assert_eq!(fr.flip_cadence.len(), MAX_ORDINARY_KEYED_NAMES);
        let one = &fr.flip_cadence["edp_1"];
        assert_eq!(
            (one.intervals, one.periods, one.max_periods, one.on_clock),
            (2, 4, 3, 1)
        );
        assert!(
            !fr.flip_cadence.contains_key("Display Port /1") && fr.counters["samples_refused"] >= 2
        );
        let mut sess = Measurements::new();
        sess.merge(&measured);
        sess.merge(&rec.take());
        assert_eq!(sess.report().flip_cadence["edp_1"].intervals, one.intervals);

        let mut wait = CursorWait::default();
        let ms = |m: u64| m * 1_000_000;
        wait.moved(Some("card1_dp_2"), ms(10));
        assert_eq!(wait.framed("card1_hdmi_a_1", false, ms(12)), None);
        assert_eq!(wait.framed("card1_hdmi_a_1", true, ms(13)), None);
        wait.moved(Some("card1_dp_2"), ms(14));
        assert_eq!(
            wait.framed("card1_dp_2", true, ms(16)),
            Some(Duration::from_millis(6))
        );
        assert_eq!(wait.framed("card1_dp_2", true, ms(17)), None);
        wait.moved(Some("card1_dp_2"), ms(20));
        assert_eq!(wait.framed("card1_dp_2", false, ms(21)), None);
        assert_eq!(wait.framed("card1_dp_2", true, ms(90)), None);

        let mut switch = CursorWait::default();
        switch.moved(Some("card1_dp_2"), ms(1));
        switch.moved(Some("card1_hdmi_a_1"), ms(9));
        assert_eq!(switch.framed("card1_dp_2", false, ms(10)), None);
        assert_eq!(switch.framed("card1_dp_2", true, ms(11)), None);
        assert_eq!(
            switch.framed("card1_hdmi_a_1", true, ms(12)),
            Some(Duration::from_millis(3))
        );
        switch.moved(Some("card1_dp_2"), ms(20));
        switch.moved(None, ms(21));
        assert_eq!(switch.framed("card1_dp_2", true, ms(30)), None);

        let crec = Recorder::new();
        for _ in 0..4 {
            crec.record_cursor_plane("card1_dp_2", Duration::from_nanos(6_291_455));
        }
        crec.record_cursor_plane("card1_hdmi_a_1", Duration::from_nanos(14_680_063));
        crec.record_cursor_plane("Not a key", Duration::from_nanos(1));
        let cp = crec.take().report();
        let (fast, slow) = (
            &cp.stalls["card1_dp_2.cursor_plane"],
            &cp.stalls["card1_hdmi_a_1.cursor_plane"],
        );
        assert_eq!(
            [
                fast.count,
                slow.count,
                cp.stalls["cursor_plane"].count,
                cp.counters["samples_refused"]
            ],
            [4, 1, 6, 1]
        );
        assert!(
            (fast.max_ms - 6.291_455).abs() < 1e-9
                && fast.p99_ms <= 6.291_456
                && (slow.max_ms - 14.680_063).abs() < 1e-9
        );
        let mut cp_sess = Measurements::new();
        for _ in 0..2 {
            crec.record_cursor_plane("card1_dp_2", Duration::from_nanos(6_291_455));
            cp_sess.merge(&crec.take());
        }
        assert_eq!(cp_sess.report().stalls["card1_dp_2.cursor_plane"].count, 2);
        assert!(crec.take().report().stalls.is_empty());
        for i in 0..MAX_ORDINARY_KEYED_NAMES + 5 {
            crec.record_cursor_plane(&format!("connector_{i}"), Duration::from_nanos(1));
        }
        assert_eq!(
            crec.take().report().stalls.len(),
            MAX_ORDINARY_KEYED_NAMES + 1
        );

        let srec = Recorder::new();
        srec.record_stall(Stall::LoopTurn, Duration::from_micros(900));
        srec.record_stall(Stall::LoopTurn, Duration::from_millis(4_733));
        srec.record_stall(Stall::LoopTurn, Duration::from_micros(700));
        srec.record_stall(Stall::CursorPlane, Duration::from_millis(12));
        srec.record_stall(Stall::DesktopWorkWait, Duration::from_millis(2_500));
        let sm = srec.take();
        let sr = sm.report();
        let turns = &sr.stalls["loop_turn"];
        assert_eq!(
            (turns.count, sr.stalls["cursor_plane"].count, turns.cpu_ms),
            (3, 1, None)
        );
        assert!(
            (turns.max_ms - 4_733.0).abs() < 0.001
                && turns.mean_ms < turns.max_ms / 2.0
                && turns.min_ms < 1.0
        );
        assert!(
            (sr.stalls["desktop_work_wait"].max_ms - 2_500.0).abs() < 0.001
                && !sr.stalls.contains_key("frame_wait")
        );
        let mut st_sess = Measurements::new();
        st_sess.merge(&sm);
        st_sess.merge(&srec.take());
        let st_r = st_sess.report();
        assert_eq!(st_r.stalls["loop_turn"].count, 3);
        assert!((st_r.stalls["loop_turn"].max_ms - turns.max_ms).abs() < 0.001);
        assert!(srec.take().report().stalls.is_empty());
    }

    #[test]
    fn proc_parsing_attribution_and_role_sampling_contracts() {
        let line = "4242 (weird ) name) S 4200 4100 1 0 -1 4194560 900 0 7 0 \
             1100 220 0 0 20 0 9 0 777000 123456 4096 18446744073709551615";
        let ps = parse_process_stat(4242, line).unwrap();
        assert_eq!(
            [ps.pid, ps.parent_pid, ps.process_group],
            [4242, 4200, 4100]
        );
        assert_eq!(
            [
                ps.cpu_ticks,
                ps.threads,
                ps.start_ticks,
                ps.resident_pages,
                ps.major_faults
            ],
            [1320, 9, 777_000, 4096, 7]
        );

        let assert_cpu = |c: SystemCpu, exp: [u64; 5]| {
            assert_eq!(
                [
                    c.user_ticks,
                    c.system_ticks,
                    c.idle_ticks,
                    c.iowait_ticks,
                    c.total_ticks
                ],
                exp
            );
        };
        assert_cpu(
            parse_system_cpu("cpu  100 20 30 400 5 0 1 0 0 0\ncpu0 1 2 3 4\n").unwrap(),
            [120, 30, 400, 5, 556],
        );
        assert!(parse_system_cpu("intr 1 2 3").is_none());
        let guest = parse_system_cpu("cpu 100 20 30 400 5 6 7 8 40 10\n").unwrap();
        assert_cpu(guest, [120, 30, 400, 5, 576]);
        assert_eq!(
            parse_system_cpu("cpu 100 20 30 400 5 6 7 8\n")
                .unwrap()
                .total_ticks,
            guest.total_ticks
        );

        let meminfo = "MemTotal:       32000000 kB\nMemFree: 100 kB\nMemAvailable:   16000000 kB\n";
        assert_eq!(parse_meminfo(meminfo, "MemTotal:"), 32_000_000);
        assert_eq!(parse_meminfo(meminfo, "MemAvailable:"), 16_000_000);
        assert_eq!(parse_meminfo(meminfo, "Absent:"), 0);

        let membership = SessionMembership {
            broker_pid: 100,
            generation_pid: 200,
            applications: vec![("mutator".to_owned(), 300), ("terminal".to_owned(), 400)],
            application_process_roles: Vec::new(),
        };
        let by_pid: BTreeMap<_, _> = [
            stat(100, 1, 100),
            stat(200, 100, 200),
            stat(300, 100, 300),
            stat(301, 300, 301),
            stat(302, 301, 301),
            stat(400, 100, 400),
            stat(500, 100, 500),
            stat(600, 1, 400),
            stat(900, 1, 900),
        ]
        .into_iter()
        .map(|s| (s.pid, s))
        .collect();
        for (pid, expected) in [
            (100, Attribution::Broker),
            (200, Attribution::Generation),
            (300, Attribution::Application("mutator".to_owned())),
            (302, Attribution::Application("mutator".to_owned())),
            (400, Attribution::Application("terminal".to_owned())),
            (500, Attribution::SessionOther),
            (600, Attribution::Application("terminal".to_owned())),
            (900, Attribution::Outside),
        ] {
            assert_eq!(
                attribute(by_pid[&pid], &by_pid, &membership),
                expected,
                "pid {pid}"
            );
        }

        let root = tempfile::tempdir().unwrap();
        let mut sampler = ProcessSampler::with_proc_root(root.path().to_path_buf());
        sampler.clock_ticks_per_second = 100;
        sampler.page_size_bytes = 4096;
        let mut before = stat(100, 1, 100);
        before.cpu_ticks = 5_000;
        assert_eq!(sampler.elapsed_ticks(before), 0);
        sampler.previous.insert(100, before);
        let mut after = before;
        after.cpu_ticks = 5_600;
        assert_eq!(sampler.elapsed_ticks(after), 600);
        let mut reused = after;
        reused.start_ticks = 99;
        assert_eq!(sampler.elapsed_ticks(reused), 0);
        sampler.previous.clear();

        let mut processes = vec![
            stat(100, 1, 100),
            stat(300, 100, 300),
            stat(301, 300, 300),
            stat(302, 301, 300),
            stat(310, 300, 310),
            stat(311, 310, 310),
            stat(320, 310, 320),
            stat(321, 320, 320),
            stat(330, 320, 330),
            stat(331, 330, 330),
            stat(340, 310, 340),
            stat(341, 340, 341),
            stat(350, 310, 350),
            stat(351, 350, 351),
            stat(360, 310, 360),
            stat(361, 360, 360),
        ];
        for (i, p) in processes.iter_mut().enumerate() {
            let n = u64::try_from(i + 1).unwrap();
            p.cpu_ticks = n * 100;
            p.threads = n % 3 + 1;
            p.resident_pages = n;
            p.major_faults = n % 4;
            write_process_stat(root.path(), *p);
        }
        let role_root = |role, pid: i32| ApplicationProcessRoleRoot {
            role,
            pid: u32::try_from(pid).unwrap(),
            start_ticks: processes.iter().find(|p| p.pid == pid).unwrap().start_ticks,
        };
        let role_membership = SessionMembership {
            broker_pid: 100,
            generation_pid: 0,
            applications: vec![("mutator".to_owned(), 300)],
            application_process_roles: vec![ApplicationProcessRoleMembership {
                application_id: "mutator".to_owned(),
                roots: vec![
                    role_root(ApplicationProcessRole::GuardianChatHost, 300),
                    role_root(ApplicationProcessRole::Frontend, 301),
                    role_root(ApplicationProcessRole::GuardianChatHost, 310),
                    role_root(ApplicationProcessRole::Provider, 320),
                    role_root(ApplicationProcessRole::AuthoritativeGate, 340),
                    role_root(ApplicationProcessRole::DiagnosticGate, 350),
                    ApplicationProcessRoleRoot {
                        start_ticks: role_root(ApplicationProcessRole::Provider, 360).start_ticks
                            + 1,
                        ..role_root(ApplicationProcessRole::Provider, 360)
                    },
                ],
            }],
        };
        sampler.sample(&role_membership, Duration::from_secs(10));
        for (i, p) in processes.iter_mut().enumerate() {
            p.cpu_ticks += u64::try_from(i + 1).unwrap() * 10;
            write_process_stat(root.path(), *p);
        }
        let (report, _) = sampler.sample(&role_membership, Duration::from_secs(10));
        let app = &report.applications["mutator"];
        let roles = &report.application_roles["mutator"];
        let groups = [
            &roles.frontend,
            &roles.guardian_chat_host,
            &roles.provider,
            &roles.provider_descendant,
            &roles.authoritative_gate,
            &roles.diagnostic_gate,
            &roles.unknown,
        ];
        assert_eq!(
            groups.iter().map(|g| g.processes).collect::<Vec<_>>(),
            [2, 3, 2, 2, 2, 2, 2]
        );
        assert_eq!(app.processes, 15);
        assert_eq!(
            groups.iter().map(|g| g.processes).sum::<usize>(),
            app.processes
        );
        assert_eq!(groups.iter().map(|g| g.threads).sum::<u64>(), app.threads);
        assert_eq!(
            groups.iter().map(|g| g.resident_kib).sum::<u64>(),
            app.resident_kib
        );
        assert_eq!(
            groups.iter().map(|g| g.major_faults).sum::<u64>(),
            app.major_faults
        );
        assert!(
            (groups.iter().map(|g| g.cpu_seconds).sum::<f64>() - app.cpu_seconds).abs() < 1e-12
        );
        assert!(
            (groups.iter().map(|g| g.cpu_percent).sum::<f64>() - app.cpu_percent).abs() < 1e-12
        );
    }

    #[test]
    fn snapshot_writer_history_compatibility_and_privacy_contracts() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Writer::create(Path::new("performance")).is_err());
        let file = dir.path().join("file");
        seeddesk_atomic_file::write(&file, b"").unwrap();
        assert!(Writer::create(&file).is_err());
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path(), &link).unwrap();
        assert!(Writer::create(&link).is_err());

        let path = dir.path().join("performance");
        let mut writer = Writer::create(&path).unwrap();
        recorder().record(Phase::FrameRender, Duration::from_millis(3), None);
        recorder().record_gpu_pass(GpuPass::Windows, Duration::from_micros(50));
        let first = writer.capture_and_write(&context()).unwrap();
        assert_eq!(
            (first.sequence, first.schema, first.desktop.windows),
            (1, SNAPSHOT_SCHEMA, 3)
        );
        assert_eq!(first.graphics.displays[0].refresh_period_ms, 6.944);
        assert!(first.graphics.devices[0].export_fence);
        let second = writer.capture_and_write(&context()).unwrap();
        assert_eq!(second.sequence, 2);
        let current: Snapshot =
            serde_json::from_str(&fs::read_to_string(path.join(CURRENT_FILE)).unwrap()).unwrap();
        assert_eq!(current, second);
        assert_eq!(
            read_history(&path.join(HISTORY_FILE)).unwrap(),
            vec![first.clone(), second]
        );
        assert!(fs::symlink_metadata(path.join("current.json.staged")).is_err());
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path.join(CURRENT_FILE)), SNAPSHOT_FILE_MODE);
        assert_eq!(mode(&path.join(HISTORY_FILE)), SNAPSHOT_FILE_MODE);
        assert_eq!(mode(&path), SNAPSHOT_DIRECTORY_MODE);

        let mut older = serde_json::to_value(&first).unwrap();
        let doc = older.as_object_mut().unwrap();
        assert!(doc.remove("appearance").is_some());
        for section in ["interval", "session"] {
            let s = doc[section].as_object_mut().unwrap();
            assert!(s.remove("gpu_passes").is_some() && s.remove("gpu_programs").is_some());
        }
        for dev in doc["graphics"]["devices"].as_array_mut().unwrap() {
            let dev = dev.as_object_mut().unwrap();
            assert!(dev.remove("gpu_timing").is_some() && dev.remove("renderer").is_some());
        }
        for display in doc["graphics"]["displays"].as_array_mut().unwrap() {
            assert!(display.as_object_mut().unwrap().remove("device").is_some());
        }
        let read: Snapshot = serde_json::from_value(older).unwrap();
        assert_eq!((read.schema, read.appearance), (SNAPSHOT_SCHEMA, None));
        assert!(
            read.interval.gpu_passes.is_empty()
                && read.session.gpu_programs.is_empty()
                && !read.graphics.devices[0].gpu_timing
        );
        // An older record says nothing of who drew, rather than that nobody did.
        assert_eq!(read.graphics.devices[0].renderer, None);
        assert_eq!(read.graphics.displays[0].device, None);
        assert_eq!(
            serde_json::from_str::<Snapshot>(&serde_json::to_string(&first).unwrap()).unwrap(),
            first
        );

        let hist_path = dir.path().join("bad-history.jsonl");
        let mut wrong_schema = serde_json::to_value(&first).unwrap();
        wrong_schema["schema"] = serde_json::json!(SNAPSHOT_SCHEMA - 1);
        seeddesk_atomic_file::write(&hist_path, format!("{wrong_schema}\n")).unwrap();
        assert!(read_history(&hist_path)
            .unwrap_err()
            .to_string()
            .contains("schema"));
        let mut unknown_field = serde_json::to_value(&first).unwrap();
        unknown_field["removed_field"] = serde_json::json!(true);
        seeddesk_atomic_file::write(&hist_path, format!("{unknown_field}\n")).unwrap();
        assert!(read_history(&hist_path)
            .unwrap_err()
            .to_string()
            .contains("decode"));

        let rot_path = dir.path().join("rot");
        let rot_writer = Writer::create(&rot_path).unwrap();
        seeddesk_atomic_file::write(
            rot_path.join(HISTORY_FILE),
            vec![b'x'; MAX_HISTORY_BYTES as usize],
        )
        .unwrap();
        rot_writer.append_history(b"{}\n").unwrap();
        assert_eq!(
            fs::metadata(rot_path.join(PREVIOUS_HISTORY_FILE))
                .unwrap()
                .len(),
            MAX_HISTORY_BYTES
        );
        assert_eq!(fs::metadata(rot_path.join(HISTORY_FILE)).unwrap().len(), 3);

        let mut repo_ctx = context();
        repo_ctx.appearance = Some(AppearanceReport::of(
            Some(&crate::desktop_protocol::ThemeTag::AssetRepository),
            true,
            1,
            true,
        ));
        let repo_encoded = serde_json::to_string(&writer.capture(&repo_ctx)).unwrap();
        assert!(
            repo_encoded.contains("\"theme_source\":\"asset_repository\"")
                && !repo_encoded.contains("\"theme\":")
        );
        for private in ["repository:", "my-repo", "ocean"] {
            assert!(!repo_encoded.contains(private), "{private}");
        }

        recorder().record_gpu_pass(GpuPass::ScreenEffect, Duration::from_micros(70));
        recorder().record_gpu_program_compiled(
            GpuProgramKind::LivingBackground,
            Duration::from_millis(2),
        );
        let proc_snap = writer.capture(&context());
        assert_eq!(proc_snap.processes.broker.processes, 1);
        let proc_encoded = serde_json::to_string(&proc_snap).unwrap();
        for forbidden in ["comm", "cmdline", "pid", "title", "name"] {
            assert!(
                !proc_encoded.contains(&format!("\"{forbidden}\"")),
                "{forbidden}"
            );
        }

        let pid = i32::try_from(std::process::id()).unwrap();
        let start_ticks = parse_process_stat(
            pid,
            &fs::read_to_string(format!("/proc/{pid}/stat")).unwrap(),
        )
        .unwrap()
        .start_ticks;
        let mut role_ctx = context();
        role_ctx.membership.broker_pid = 0;
        role_ctx.membership.applications = vec![("mutator".to_owned(), pid)];
        role_ctx.membership.application_process_roles = vec![ApplicationProcessRoleMembership {
            application_id: "mutator".to_owned(),
            roots: vec![ApplicationProcessRoleRoot {
                role: ApplicationProcessRole::Frontend,
                pid: u32::try_from(pid).unwrap(),
                start_ticks,
            }],
        }];
        writer.capture(&role_ctx);
        let role_snap = writer.capture(&role_ctx);
        assert!(
            role_snap.processes.application_roles["mutator"]
                .frontend
                .processes
                >= 1
        );
        let role_encoded = serde_json::to_string(&role_snap).unwrap();
        for forbidden in ["pid", "start_ticks", "comm", "cmdline", "path", "title"] {
            assert!(
                !role_encoded.contains(&format!("\"{forbidden}\"")),
                "{forbidden}"
            );
        }

        let schema_val = serde_json::to_value(ApplicationProcessRoleReport::default()).unwrap();
        let keys: Vec<_> = schema_val.as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            keys,
            [
                "authoritative_gate",
                "diagnostic_gate",
                "frontend",
                "guardian_chat_host",
                "provider",
                "provider_descendant",
                "unknown"
            ]
        );
        let schema_str = schema_val.to_string();
        for forbidden in [
            "pid",
            "start_ticks",
            "comm",
            "cmdline",
            "path",
            "title",
            "payload",
            "name",
        ] {
            assert!(
                !schema_str.contains(&format!("\"{forbidden}\"")),
                "{forbidden}"
            );
        }
    }

    #[test]
    fn private_input_mark_latches_through_unlock_interval() {
        let local = Recorder::new();
        assert!(!local.private_input());
        assert!(!local.take_private_interval());

        local.set_private_input(true);
        assert!(local.private_input());
        assert!(local.take_private_interval());
        assert!(local.private_input());
        assert!(local.take_private_interval());

        local.set_private_input(false);
        assert!(!local.private_input());
        assert!(local.take_private_interval());
        assert!(!local.take_private_interval());

        // Raised and lowered within one interval still marks that interval.
        local.set_private_input(true);
        local.set_private_input(false);
        assert!(!local.private_input());
        assert!(local.take_private_interval());
        assert!(!local.take_private_interval());
    }

    #[test]
    fn private_interval_snapshot_withholds_desktop_measurements_and_rounds_machine_cpu() {
        let mut session = Measurements::new();
        let ctx = SnapshotContext {
            run_id: "run-private-test".to_owned(),
            broker_build_id: "broker-build".to_owned(),
            generation_build_id: "generation-build".to_owned(),
            generation_candidate_id: "candidate".to_owned(),
            membership: SessionMembership::default(),
            desktop: DesktopReport {
                outputs: 2,
                windows: 3,
                windows_drawn: 2,
                popups: 0,
                applications_running: 1,
                session_active: true,
                generation_failed: false,
            },
            graphics: GraphicsReport::default(),
            appearance: Some(AppearanceReport::of(
                Some(&crate::desktop_protocol::ThemeTag::BuiltIn(
                    "original".to_owned(),
                )),
                false,
                0,
                false,
            )),
        };

        // First: one ordinary interval establishes baseline session totals.
        let local = Recorder::new();
        local.count(Counter::FramesQueued, 50);
        let baseline_measured = local.take();
        let ordinary = assemble_snapshot(
            &mut session,
            &ctx,
            SnapshotTiming {
                sequence: 1,
                captured_unix_seconds: 1_800_000_060,
                session_uptime_seconds: 60.0,
                interval_seconds: 60.0,
            },
            false,
            &baseline_measured,
            SampledReports {
                window_control: crate::window_access::timing::Trace::default(),
                system: SystemReport {
                    cpu_cores: 8,
                    cpu_busy_percent: 24.4,
                    cpu_user_percent: 16.2,
                    cpu_system_percent: 8.2,
                    cpu_iowait_percent: 1.5,
                    load_average_1m: 0.75,
                    load_average_5m: 0.5,
                    load_average_15m: 0.4,
                    memory_total_kib: 16_000_000,
                    memory_available_kib: 12_000_000,
                },
                processes: ProcessReport::default(),
                background_io: BackgroundIoReport::default(),
            },
        );
        assert!(!ordinary.private);
        let ordinary_value = serde_json::to_value(&ordinary).unwrap();
        assert!(ordinary_value.get("private").is_none());
        let ordinary_json = serde_json::to_string(&ordinary).unwrap();
        assert!(!ordinary_json.contains("\"private\""));
        let decoded_ordinary: Snapshot = serde_json::from_str(&ordinary_json).unwrap();
        assert!(!decoded_ordinary.private);
        assert_eq!(decoded_ordinary, ordinary);

        // Second: a private interval with local keyboard events, window control,
        // process CPU, and exact system CPU figures.
        local.count(Counter::KeyboardEvents, 18);
        local.count(Counter::InputEvents, 20);
        local.record(
            Phase::GenerationKey,
            Duration::from_millis(3),
            Some(Duration::from_millis(2)),
        );
        let private_measured = local.take();
        let group = |processes, threads, cpu_percent, cpu_seconds, resident_kib, major_faults| {
            ProcessGroupReport {
                processes,
                threads,
                cpu_percent,
                cpu_seconds,
                resident_kib,
                major_faults,
            }
        };
        let app_group = group(2, 6, 14.5, 8.7, 90_000, 3);
        let outside_group = group(40, 80, 12.3, 7.4, 500_000, 11);
        let mutator_roles = ApplicationProcessRoleReport {
            authoritative_gate: group(4, 8, 62.5, 37.5, 250_000, 2),
            ..Default::default()
        };
        let processes = ProcessReport {
            broker: group(1, 5, 4.2, 2.52, 80_000, 1),
            generation: group(1, 3, 2.8, 1.68, 40_000, 2),
            applications: BTreeMap::from([("notepad".to_owned(), app_group.clone())]),
            application_roles: BTreeMap::from([("mutator".to_owned(), mutator_roles.clone())]),
            session_other: group(3, 9, 1.9, 1.14, 30_000, 4),
            outside_session: outside_group.clone(),
        };
        let window_control = crate::window_access::timing::Trace {
            records: vec![crate::window_access::timing::Timing {
                operation: Some(crate::window_access::timing::Operation::Input),
                succeeded: true,
                ..Default::default()
            }],
            dropped: 2,
        };
        let private_snap = assemble_snapshot(
            &mut session,
            &ctx,
            SnapshotTiming {
                sequence: 2,
                captured_unix_seconds: 1_800_000_120,
                session_uptime_seconds: 120.0,
                interval_seconds: 60.0,
            },
            true,
            &private_measured,
            SampledReports {
                window_control,
                system: SystemReport {
                    cpu_cores: 8,
                    cpu_busy_percent: 34.7,
                    cpu_user_percent: 16.2,
                    cpu_system_percent: 18.5,
                    cpu_iowait_percent: 4.3,
                    load_average_1m: 1.25,
                    load_average_5m: 0.9,
                    load_average_15m: 0.7,
                    memory_total_kib: 16_000_000,
                    memory_available_kib: 11_500_000,
                },
                processes,
                background_io: BackgroundIoReport::default(),
            },
        );

        assert!(private_snap.private);
        assert_eq!(private_snap.sequence, 2);
        assert_eq!(private_snap.run_id, ctx.run_id);
        assert_eq!(private_snap.desktop, ctx.desktop);
        assert_eq!(private_snap.appearance, ctx.appearance);
        assert_eq!(private_snap.interval, MeasurementReport::default());
        assert_eq!(
            private_snap.window_control,
            crate::window_access::timing::Trace::default()
        );
        // Three session process groups have zeroed CPU and retained counts/memory.
        assert_eq!(
            private_snap.processes.broker,
            group(1, 5, 0.0, 0.0, 80_000, 1)
        );
        assert_eq!(
            private_snap.processes.generation,
            group(1, 3, 0.0, 0.0, 40_000, 2)
        );
        assert_eq!(
            private_snap.processes.session_other,
            group(3, 9, 0.0, 0.0, 30_000, 4)
        );
        // Applications, roles, and outside_session remain untouched.
        assert_eq!(private_snap.processes.applications["notepad"], app_group);
        assert_eq!(
            private_snap.processes.application_roles["mutator"],
            mutator_roles
        );
        assert_eq!(private_snap.processes.outside_session, outside_group);
        // System CPU busy/user/system are rounded to nearest multiple of 10; the rest stays.
        assert_eq!(private_snap.system.cpu_busy_percent, 30.0);
        assert_eq!(private_snap.system.cpu_user_percent, 20.0);
        assert_eq!(private_snap.system.cpu_system_percent, 20.0);
        assert_eq!(private_snap.system.cpu_iowait_percent, 4.3);
        assert_eq!(private_snap.system.load_average_1m, 1.25);
        assert_eq!(private_snap.system.memory_available_kib, 11_500_000);
        // Session totals stay as before except private_intervals + 1.
        let mut expected_session = ordinary.session.clone();
        expected_session
            .counters
            .insert("private_intervals".to_owned(), 1);
        assert_eq!(private_snap.session, expected_session);
        assert!(!private_snap
            .session
            .counters
            .contains_key("keyboard_events"));
        assert!(!private_snap.session.phases.contains_key("generation_key"));

        // History reading handles both ordinary lines (without `private`) and private lines.
        let dir = tempfile::tempdir().unwrap();
        let history_path = dir.path().join(HISTORY_FILE);
        let private_json = serde_json::to_string(&private_snap).unwrap();
        assert!(private_json.contains("\"private\":true"));
        seeddesk_atomic_file::write(&history_path, format!("{ordinary_json}\n{private_json}\n"))
            .unwrap();
        let read_back = read_history(&history_path).unwrap();
        assert_eq!(read_back, vec![ordinary, private_snap]);
    }
}
