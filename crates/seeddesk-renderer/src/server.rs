//! Broker <-> Render Daemon loop (RENDER_ENGINE.md §3): serves 6 groups over SeqpacketEndpoint and
//! mapped 4 MiB SceneRing.
//! Shares one SceneTree per (plane, SceneId) across outputs with strict Exclusive lock-screen
//! isolation, 3 render tiers, and DrainAndExit hot-reload.

use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};

use anyhow::{bail, ensure, Context, Result};
use ash::vk::{self, Handle as _};
use seeddesk_core::build_identity::build_id;
use seeddesk_core::clock;
use seeddesk_core::renderer_protocol::{
    decode_frame_particles, decode_transfer_luts_blob, ClientBufferBacking, ClientBufferDamage,
    CompositedSurfaceLayer, CompositedSurfacePlacement, DamageRectF, DrmFormatModifier,
    FrameParticle, FrameParticleLayer, FrameStatus, RecvEvent, RendererBackendKind,
    RendererMessage, RendererPassTimings, RingSlice, ScenePlaneKind, SealedMemfd,
    SeqpacketEndpoint, SwapchainSlotDesc, ThemeBundlePermissions, ThemeBundleTrustMode,
    ThemeRepositoryAuthority, TransportKind, ASSET_THEME_BUNDLE_MANIFEST_FILE, MAX_FRAME_SURFACES,
    MAX_OUTPUT_SCALE_PERCENT, MAX_RASTER_IMAGES, MIN_OUTPUT_SCALE_PERCENT,
    RENDERER_FRAME_WAKE_MINOR, RENDERER_SHM_READING_MINOR, SCENE_RING_BYTES,
};
use seeddesk_render::sandbox::{
    sanitize_decorations, DecorationLayer, EmittedDecoration, HostProtectedZones,
    ModuleTickRequest, ProtectedZoneKind, SandboxFrameInput, SandboxPlanePolicy, SandboxTickResult,
    SanitizeStats, ThemeModuleRunner,
};
use seeddesk_render::theme_bundle::preparation::VulkanShaderFacts;
use seeddesk_render::theme_bundle::{
    shipped_bundle_source, shipped_bundles::shipped_manifest, AtomicThemeSwitcher,
    BundleAssetSource, BundleMaterialRole, DirectoryAssetSource, ModuleDigest, PreparedThemeBundle,
    Theme, ThemeBundleLoader, ThemeSwitchReceipt, WasmTrustContext,
};
use seeddesk_render::wgsl::{DiskShaderCache, ShaderCompileWorker};
use seeddesk_render::{
    AccessibilityOverrides, ColorSpaceMode, DrawingId, FramePassTimings, OutputColorTransform,
    PipelinePreparation, PipelineWaker, QualityLevel, RenderTier, SceneRenderer,
    SceneRendererConfig, SurfaceAlpha, TransferLut,
};
use seeddesk_scene::{
    decode_batch, ClipShape, ColorRgba, CornerSpec, FrameEvalContext, MaterialInput, NodeId,
    NodeKind, RectF, ResourceId, SceneBudget, SceneDelta, SceneDeltaBatch, SceneError, SceneId,
    SceneNode, SceneTree, ShaderId, SurfaceId, TileCacheHint, Transform3D,
};

use crate::dmabuf_vulkan::{
    probe_vulkan_dmabuf, DmaBufImportDesc, ImportedDmaBufTexture, VulkanDmaBufContext,
};
pub use crate::frame_timing::frame_budget_us_from_refresh_mhz;
use crate::frame_timing::{self, OutputFrameClock, PendingGpuFrame, ScriptedFrameTimes};
use crate::host_memory::HostMemoryImporter;
use crate::shader_compile_worker_config;
use crate::shm_upload::{ShmBuffer, ShmLayout, ShmUploads};
use crate::theme_child::{Abandoned, ChildPreparer, ChildWait, CHILD_CPU_SECONDS};
#[cfg(test)]
use crate::theme_child::{ChildEvent, TestChild};

const MAX_SOURCE_COLOR_DESCRIPTIONS: usize = 4096;

/// Configuration for starting a [`RendererServer`].
#[derive(Clone, Debug, Default)]
pub struct RendererServerConfig {
    /// Optional forced [`RenderTier`] (used in deterministic tests; `None` walks `RenderTier::LADDER`).
    pub forced_tier: Option<RenderTier>,
    /// Override reported build ID (defaults to `seeddesk_core::build_identity::build_id()`).
    pub build_id: Option<String>,
    pub shader_cache: Option<Arc<DiskShaderCache>>,
    /// Request `RealtimeRole::RendererSubmitThread` promotion via `rtkit` on entering
    /// [`RendererServer::run`]. Enabled in daemon CLI mode ([`Self::for_daemon`]) and
    /// disabled by default in unit tests.
    pub promote_submit_thread: bool,
    /// Adapts per-output quality ladder from frame duration vs refresh (enabled in for_daemon).
    /// Disabled by default in tests so host load cannot trigger unexpected redraws; ladder tests
    /// use scripted_frame_times.
    pub adapt_quality_to_frame_time: bool,
    /// Controls when GPU tiers build pipelines: off-thread by default, never inside a frame.
    /// In daemon mode, the build thread runs at SCHED_OTHER nice = +10 alongside shader compile
    /// workers.
    pub pipeline_preparation: PipelinePreparation,
    /// Per-frame durations fed to the quality ladder for deterministic tests.
    /// None measures encoding time plus GPU completion from the frame's render-done fence on
    /// zero-copy Vulkan.
    pub scripted_frame_times: Option<ScriptedFrameTimes>,
}

impl RendererServerConfig {
    /// Production daemon configuration enabling `rtkit` realtime thread promotion
    /// for the frame-submit loop (`docs/agents/reference/RENDER_ENGINE.md` §4).
    #[must_use]
    pub fn for_daemon() -> Self {
        Self {
            promote_submit_thread: true,
            adapt_quality_to_frame_time: true,
            pipeline_preparation: PipelinePreparation::BackgroundWithHook(Arc::new(
                crate::apply_shader_worker_priority,
            )),
            ..Self::default()
        }
    }
}

enum SwapchainSlot {
    MemfdShm {
        memfd: SealedMemfd,
        stride: u32,
    },
    DmaBuf {
        texture: ImportedDmaBufTexture,
    },
    /// A texture on the renderer's own device in place of a DMA-BUF, which
    /// software Vulkan cannot import.
    #[cfg(test)]
    Texture(multi_output_tests::shown_slot::TextureSlot),
}

impl SwapchainSlot {
    /// Draws a frame into this GPU slot: what `record_scene` answered, the
    /// render-done fence and when the work was submitted.
    fn present<T>(
        &self,
        dmabuf_ctx: Option<&mut VulkanDmaBufContext>,
        client_dmabuf_images: &[vk::Image],
        record_scene: impl FnOnce(
            &mut wgpu::CommandEncoder,
            &wgpu::TextureView,
            wgpu::TextureFormat,
        ) -> Result<T>,
    ) -> Result<(T, Option<OwnedFd>, u64)> {
        match self {
            Self::MemfdShm { .. } => bail!("a shared memory slot is written, not presented to"),
            Self::DmaBuf { texture } => dmabuf_ctx
                .context("DMA-BUF swapchain slot active without VulkanDmaBufContext")?
                .present_to_dmabuf_slot(texture, client_dmabuf_images, record_scene),
            #[cfg(test)]
            Self::Texture(slot) => slot.present(record_scene),
        }
    }
}

struct OutputState {
    width: u32,
    height: u32,
    scale_percent: u16,
    transport: TransportKind,
    slots: Vec<SwapchainSlot>,
    slot_planes: Vec<Option<ScenePlaneKind>>,
    /// The drawing each GPU slot holds: what lets a frame showing that very
    /// drawing again be answered without presenting it. `None` where nothing
    /// was presented, or a present failed or is no longer valid.
    slot_drawings: Vec<Option<DrawingId>>,
    color_mode: ColorSpaceMode,
    output_transform: OutputColorTransform,
    last_written_slot: Option<u32>,
    /// The plane this output drew last, so leaving the lock screen frees its target.
    last_plane: Option<ScenePlaneKind>,
    viewport: OutputViewport,
    /// This output's own quality ladder, judging its frames against its own
    /// refresh, and the frame of it the GPU may still be drawing.
    frame_clock: OutputFrameClock,
}

/// Which part of the logical desktop an output shows (`SetOutputViewport`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct OutputViewport {
    origin_x: f32,
    origin_y: f32,
    scale_percent: u16,
    /// Whether the broker named this viewport. Until it does, the output
    /// draws the scene as it did before viewports existed (no camera), so a
    /// HiDPI output's own `scale_percent` is never applied twice.
    explicit: bool,
}

impl OutputViewport {
    fn unset(scale_percent: u16) -> Self {
        Self {
            origin_x: 0.0,
            origin_y: 0.0,
            scale_percent,
            explicit: false,
        }
    }

    /// The camera mapping logical desktop point `(x, y)` to the output pixel
    /// `((x - origin_x) * scale, (y - origin_y) * scale)`, or `None` when it
    /// is the identity.
    fn camera(self) -> Option<Transform3D> {
        if !self.explicit
            || (self.origin_x == 0.0 && self.origin_y == 0.0 && self.scale_percent == 100)
        {
            return None;
        }
        let scale = f32::from(self.scale_percent) / 100.0;
        Some(
            Transform3D::scale(scale, scale, 1.0).then(Transform3D::translation(
                -self.origin_x,
                -self.origin_y,
                0.0,
            )),
        )
    }

    fn rect_in_output(self, rect: RectF) -> RectF {
        if self.camera().is_none() {
            return rect;
        }
        let scale = f32::from(self.scale_percent) / 100.0;
        RectF {
            x: (rect.x - self.origin_x) * scale,
            y: (rect.y - self.origin_y) * scale,
            width: rect.width * scale,
            height: rect.height * scale,
        }
    }

    /// Maps logical pointer (pos, vel) to output pixels: position shifts by origin and scales;
    /// velocity only scales (identity if no camera).
    fn pointer_in_output(self, pos: [f32; 2], vel: [f32; 2]) -> ([f32; 2], [f32; 2]) {
        if self.camera().is_none() {
            return (pos, vel);
        }
        let scale = f32::from(self.scale_percent) / 100.0;
        (
            [
                (pos[0] - self.origin_x) * scale,
                (pos[1] - self.origin_y) * scale,
            ],
            [vel[0] * scale, vel[1] * scale],
        )
    }
}

/// The live Wayland surfaces one output plane composites (`SetFrameSurfaces`).
#[derive(Clone, Debug, PartialEq)]
struct FrameSurfaces {
    shell_above_clients: bool,
    surfaces: Vec<CompositedSurfacePlacement>,
    /// Moves on every `SetFrameSurfaces` for this output plane.
    revision: u64,
}

/// The one-frame composed tree an output plane drew last, reused while
/// nothing it was composed from changed.
struct ComposedFrame {
    tree_key: (ScenePlaneKind, SceneId),
    tree_revision: u64,
    surfaces_revision: Option<u64>,
    camera: Option<Transform3D>,
    /// Whether the generation's decorative runs were withheld.
    private_input: bool,
    /// Whether the theme module's decorations were composed in.
    decorated: bool,
    /// Whether broker-simulated particles were spliced into this frame.
    has_particles: bool,
    /// Whether placeholder particle emitter passes were stripped from desktop groups.
    stripped_particles: bool,
    tree: SceneTree,
}

enum ClientBufferResource {
    MemfdShm {
        surface_id: SurfaceId,
        memfd: SealedMemfd,
        width: u32,
        height: u32,
        stride: u32,
        layout: ShmLayout,
        /// Whether the registered pixels were flipped top to bottom.
        y_inverted: bool,
    },
    /// Shared memory [`ShmUploads`] holds and the GPU samples a copy of.
    UploadedShm {
        surface_id: SurfaceId,
        /// The fourth byte is padding (`XRGB8888`/`XBGR8888`): every pixel is
        /// opaque, whatever the byte holds.
        opaque: bool,
        y_inverted: bool,
    },
    DmaBuf {
        surface_id: SurfaceId,
        texture: ImportedDmaBufTexture,
        y_inverted: bool,
    },
}

impl ClientBufferResource {
    fn surface_id(&self) -> SurfaceId {
        match self {
            Self::MemfdShm { surface_id, .. }
            | Self::UploadedShm { surface_id, .. }
            | Self::DmaBuf { surface_id, .. } => *surface_id,
        }
    }

    fn is_opaque(&self) -> bool {
        match self {
            Self::MemfdShm { layout, .. } => layout.opaque,
            Self::UploadedShm { opaque, .. } => *opaque,
            Self::DmaBuf { texture, .. } => texture.opaque,
        }
    }
}

#[derive(Clone, Debug)]
struct SourceColorDescState {
    _matrix_3x3: [[f32; 3]; 3],
    _decode_luts: Option<[TransferLut; 3]>,
    /// Whether a buffer drawn under this description holds premultiplied
    /// colour ([`apply_source_alpha`]).
    premultiplied: bool,
}

/// The render target key of `output_id`'s `plane`: every output plane keeps
/// its own idle frame, so drawing one never invalidates another's, and
/// `Normal` never presents into `Exclusive`.
#[must_use]
pub fn output_target_key(output_id: u32, plane: ScenePlaneKind) -> u64 {
    (u64::from(output_id) << 1) | u64::from(plane == ScenePlaneKind::Exclusive)
}

/// The render target key canonical captures draw under, apart from every
/// output plane.
const CAPTURE_TARGET_KEY: u64 = 1 << 62;

/// The scene an output plane shows before any delta named one.
fn placeholder_scene_id(output_id: u32, plane: ScenePlaneKind) -> SceneId {
    let plane_bit = match plane {
        ScenePlaneKind::Normal => 0u64,
        ScenePlaneKind::Exclusive => 1u64 << 32,
    };
    SceneId(u64::from(output_id) | plane_bit)
}

struct RetainedPlaneScene {
    tree: SceneTree,
    last_applied_sequence: Option<u64>,
    /// Logical desktop marks, shared by all displays and refreshes of this
    /// scene. Live window and card placements are always added afresh.
    private_input: std::sync::OnceLock<HostProtectedZones>,
    /// Whether this retained tree still contains decorative shell art.
    has_decorations: std::sync::OnceLock<bool>,
    safe_wallpaper: std::sync::OnceLock<bool>,
}

/// Node budget for composed frames: producer's default limit plus 2 nodes per MAX_FRAME_SURFACES
/// (node + clip group) and 16 composite roots,
/// so a desktop at its own node limit can still composite all live surfaces.
fn composed_scene_budget() -> SceneBudget {
    let producer = SceneBudget::default();
    SceneBudget {
        max_nodes: producer.max_nodes + 2 * MAX_FRAME_SURFACES + 16,
        ..producer
    }
}

/// Applies the producer's `batch` to `tree` atomically, holding the
/// producer to its own [`SceneBudget::default`] node limit even though
/// `tree` (see [`composed_scene_budget`]) has room beyond it.
fn apply_producer_batch(tree: &mut SceneTree, batch: SceneDeltaBatch) -> Result<(), SceneError> {
    tree.apply_batch_with_node_limit(batch, SceneBudget::default().max_nodes)
}

impl RetainedPlaneScene {
    fn new(scene_id: SceneId) -> Self {
        Self {
            tree: SceneTree::with_budget(scene_id, composed_scene_budget()),
            last_applied_sequence: None,
            private_input: std::sync::OnceLock::new(),
            has_decorations: std::sync::OnceLock::new(),
            safe_wallpaper: std::sync::OnceLock::new(),
        }
    }

    /// Applies batch unless already applied by another output (all outputs forward the same
    /// producer stream, so seq <= last is a duplicate).
    /// Batches starting with SceneDelta::Reset always apply (handles restarted producers
    /// renumbering from 0); returns whether applied.
    fn apply(&mut self, batch: SceneDeltaBatch) -> std::result::Result<bool, SceneError> {
        let starts_with_reset = matches!(batch.deltas.first(), Some(SceneDelta::Reset { .. }));
        if !starts_with_reset
            && self
                .last_applied_sequence
                .is_some_and(|last| batch.sequence <= last)
        {
            return Ok(false);
        }
        let sequence = batch.sequence;
        apply_producer_batch(&mut self.tree, batch)?;
        self.private_input.take();
        self.has_decorations.take();
        self.safe_wallpaper.take();
        self.last_applied_sequence = Some(sequence);
        Ok(true)
    }

    /// Causal delta apply for pipelined ApplySceneDelta: requires non-reset increments to match
    /// expected_prev_sequence (prevents drift on drops/restarts),
    /// while still allowing idempotent duplicates (seq <= last) and valid jumps whose
    /// expected_prev_sequence equals last_applied_sequence.
    fn apply_checked(
        &mut self,
        batch: SceneDeltaBatch,
        expected_prev_sequence: Option<u64>,
    ) -> std::result::Result<bool, String> {
        let starts_with_reset = matches!(batch.deltas.first(), Some(SceneDelta::Reset { .. }));
        if !starts_with_reset {
            if self
                .last_applied_sequence
                .is_some_and(|last| batch.sequence <= last)
            {
                return Ok(false);
            }
            match expected_prev_sequence {
                Some(expected) => {
                    if self.last_applied_sequence != Some(expected) {
                        return Err(format!(
                            "retained scene sequence gap for scene {}: expected prev {}, daemon holds {:?}",
                            batch.scene_id.0, expected, self.last_applied_sequence
                        ));
                    }
                }
                None => {
                    if self.last_applied_sequence.is_none() {
                        return Err(format!(
                            "incremental retained scene delta {} for scene {} arrived before initial Reset",
                            batch.sequence, batch.scene_id.0
                        ));
                    }
                }
            }
        }
        let sequence = batch.sequence;
        apply_producer_batch(&mut self.tree, batch).map_err(|err| format!("{err}"))?;
        self.private_input.take();
        self.has_decorations.take();
        self.safe_wallpaper.take();
        self.last_applied_sequence = Some(sequence);
        Ok(true)
    }
}

/// The theme that brings no bundle: staging it clears the active one.
const ORIGINAL_THEME_NAME: &str = "original";

const MAX_THEME_MANIFEST_BYTES: u64 = 512 * 1024;

struct ThemePrepareJob {
    seq: u64,
    theme_name: String,
    bundle_dir: Option<String>,
    trust_mode: ThemeBundleTrustMode,
    /// The Vulkan device's facts, which a repository theme's preparation
    /// child runs wgpu's passes with; `None` on another tier, where nothing
    /// hands a material's WGSL to wgpu.
    vulkan: Option<VulkanShaderFacts>,
    #[cfg(test)]
    child: TestChild,
}

struct ThemePrepareOutcome {
    seq: u64,
    theme_name: String,
    /// The mode the request was made under, which says whether its refusal
    /// can quote a repository's files.
    trust_mode: ThemeBundleTrustMode,
    result: Result<PreparedThemeBundle>,
}

/// Prepares theme bundles off the vblank thread (asset-repo materials/emblems run in isolated
/// theme_child processes; text measured on a CPU renderer).
/// Superseded queued jobs are skipped, superseded running children are killed and emit no outcome,
/// and other stale outcomes are ignored.
struct ThemePrepareWorker {
    jobs: Option<mpsc::Sender<ThemePrepareJob>>,
    outcomes: mpsc::Receiver<ThemePrepareOutcome>,
    latest: Arc<AtomicU64>,
    /// Woken by [`Self::supersede`] after `latest` moved, so a preparation
    /// child's wait looks again whether its request is still the newest.
    superseded: Arc<seeddesk_wait::Wake>,
    /// Raised for good when the worker is dropped: a running child is
    /// killed and the thread ends.
    stop: Arc<seeddesk_wait::Flag>,
    #[cfg(test)]
    child_ends: Arc<std::sync::Mutex<Option<mpsc::Sender<ChildEvent>>>>,
    /// Called on the thread after each outcome is handed back, so the frame
    /// that takes it is asked for then rather than on every refresh meanwhile.
    waker: Arc<std::sync::Mutex<Option<PipelineWaker>>>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// Held by a test to keep the worker from starting a job, so a frame can
    /// be drawn deterministically while a preparation is still pending.
    #[cfg(test)]
    hold: Arc<std::sync::Mutex<()>>,
}

impl ThemePrepareWorker {
    fn spawn(compile_worker: ShaderCompileWorker) -> Result<Self> {
        let (jobs, job_rx) = mpsc::channel::<ThemePrepareJob>();
        let (outcome_tx, outcomes) = mpsc::channel();
        let latest = Arc::new(AtomicU64::new(0));
        let superseded =
            Arc::new(seeddesk_wait::Wake::new().context("make the theme preparation's wake")?);
        let stop =
            Arc::new(seeddesk_wait::Flag::new().context("make the theme preparation's stop")?);
        let waker: Arc<std::sync::Mutex<Option<PipelineWaker>>> =
            Arc::new(std::sync::Mutex::new(None));
        #[cfg(test)]
        let hold = Arc::new(std::sync::Mutex::new(()));
        #[cfg(test)]
        let child_ends: Arc<std::sync::Mutex<Option<mpsc::Sender<ChildEvent>>>> = Arc::default();
        let thread = std::thread::Builder::new()
            .name("theme-prepare".to_owned())
            .spawn({
                let latest = Arc::clone(&latest);
                let superseded = Arc::clone(&superseded);
                let stop = Arc::clone(&stop);
                let waker = Arc::clone(&waker);
                #[cfg(test)]
                let hold = Arc::clone(&hold);
                #[cfg(test)]
                let child_ends = Arc::clone(&child_ends);
                move || {
                    // Preparing a theme never competes with the drawing
                    // thread, nor does the child a fork of this thread starts.
                    crate::apply_shader_worker_priority();
                    let mut eval_renderer: Option<SceneRenderer> = None;
                    while let Ok(mut job) = job_rx.recv() {
                        #[cfg(test)]
                        let _held = hold
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        while let Ok(newer) = job_rx.try_recv() {
                            job = newer;
                        }
                        // Every wake so far was for this request or an
                        // older one; a newer request wakes it again.
                        let _ = superseded.clear();
                        if stop.is_raised() {
                            break;
                        }
                        if job.seq != latest.load(Ordering::Acquire) {
                            continue;
                        }
                        let wait = ChildWait {
                            superseded: &superseded,
                            stop: &stop,
                            latest: &latest,
                            seq: job.seq,
                            #[cfg(test)]
                            ends: child_ends
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .clone(),
                        };
                        let result =
                            prepare_theme_job(&job, &compile_worker, &mut eval_renderer, wait);
                        if stop.is_raised() {
                            break;
                        }
                        // A request superseded while its child ran had the
                        // child killed: it answers nothing.
                        if result
                            .as_ref()
                            .is_err_and(|error| error.downcast_ref::<Abandoned>().is_some())
                        {
                            continue;
                        }
                        let outcome = ThemePrepareOutcome {
                            seq: job.seq,
                            theme_name: job.theme_name,
                            trust_mode: job.trust_mode,
                            result,
                        };
                        if outcome_tx.send(outcome).is_err() {
                            break;
                        }
                        let wake = waker
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone();
                        if let Some(wake) = wake {
                            wake();
                        }
                    }
                }
            })
            .context("start the theme preparation thread")?;
        Ok(Self {
            jobs: Some(jobs),
            outcomes,
            latest,
            superseded,
            stop,
            #[cfg(test)]
            child_ends,
            waker,
            thread: Some(thread),
            #[cfg(test)]
            hold,
        })
    }

    /// A worker with no thread of its own: the test holds the far ends of
    /// its queue and its outcomes, and stops it by dropping the outcomes'.
    #[cfg(test)]
    fn detached() -> (
        Self,
        mpsc::Receiver<ThemePrepareJob>,
        mpsc::Sender<ThemePrepareOutcome>,
    ) {
        let (jobs, job_rx) = mpsc::channel();
        let (outcome_tx, outcomes) = mpsc::channel();
        let worker = Self {
            jobs: Some(jobs),
            outcomes,
            latest: Arc::new(AtomicU64::new(0)),
            superseded: Arc::new(seeddesk_wait::Wake::new().expect("make a wake")),
            stop: Arc::new(seeddesk_wait::Flag::new().expect("make a flag")),
            child_ends: Arc::default(),
            waker: Arc::new(std::sync::Mutex::new(None)),
            thread: None,
            hold: Arc::new(std::sync::Mutex::new(())),
        };
        (worker, job_rx, outcome_tx)
    }

    fn set_waker(&self, waker: Option<PipelineWaker>) {
        *self
            .waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = waker;
    }

    /// Marks seq as newest so older queued/running jobs yield and their children are killed.
    /// Stores latest (Release) before waking superseded so a waking child wait always observes the
    /// new seq.
    fn supersede(&self, seq: u64) {
        self.latest.store(seq, Ordering::Release);
        let _ = self.superseded.wake();
    }

    #[cfg(test)]
    fn report_child_ends(&self) -> mpsc::Receiver<ChildEvent> {
        let (sender, ends) = mpsc::channel();
        *self
            .child_ends
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sender);
        ends
    }

    /// Queues `job`, already made the newest with [`Self::supersede`].
    fn submit(&self, job: ThemePrepareJob) -> Result<()> {
        self.jobs
            .as_ref()
            .context("the theme preparation thread has stopped")?
            .send(job)
            .map_err(|_| anyhow::anyhow!("the theme preparation thread has stopped"))
    }
}

impl Drop for ThemePrepareWorker {
    fn drop(&mut self) {
        // The stop kills a running child at once; closing the queue ends the
        // thread once the preparation it is in the middle of finishes, which
        // then takes no longer than its in-process steps.
        self.stop.raise();
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                tracing::warn!("the theme preparation thread panicked");
            }
        }
    }
}

/// Strict repository budgets and no approved module. Input and overlay
/// permissions are checked separately, even at this level of trust.
const LEAST_TRUST: WasmTrustContext = WasmTrustContext::for_repository_theme(false, None, false);

/// Check the same bytes the loader will parse. A path, repository commit
/// or preview name alone cannot identify the file a decision covered.
fn check_theme_digest(bytes: &[u8], expected: [u8; 32]) -> Result<()> {
    let digest = seeddesk_render::theme_bundle::bundle_file_sha256(bytes);
    ensure!(
        ModuleDigest::parse(&digest) == Some(ModuleDigest::new(expected)),
        "theme changed since its permissions were granted"
    );
    Ok(())
}

/// Formats preparation error chain; asset-repo errors can quote untrusted WGSL/JSON/module text, so
/// only SeedDesk's own modes pass unlabelled.
/// Any future trust mode defaults to outside_text labelling until explicitly listed here.
fn theme_refusal_text(mode: ThemeBundleTrustMode, error: &anyhow::Error) -> String {
    let text = format!("{error:#}");
    if matches!(
        mode,
        ThemeBundleTrustMode::Clear
            | ThemeBundleTrustMode::BuiltIn
            | ThemeBundleTrustMode::BuiltInGranted { .. }
    ) {
        text
    } else {
        seeddesk_core::outside_text::repository_value(&text, text.len())
    }
}

/// Prepares job: built-in themes from embedded files in-process; asset-repo themes from disk under
/// broker trust,
/// with materials/emblems run in a preparation child cancelled early via wait.
fn prepare_theme_job(
    job: &ThemePrepareJob,
    compile_worker: &ShaderCompileWorker,
    eval_renderer: &mut Option<SceneRenderer>,
    wait: ChildWait<'_>,
) -> Result<PreparedThemeBundle> {
    let renderer = match eval_renderer {
        Some(renderer) => renderer,
        None => eval_renderer.insert(
            SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default())
                .context("start the renderer that measures a theme's text")?,
        ),
    };
    let permissions = job.trust_mode.permissions();
    let trust = match job.trust_mode {
        ThemeBundleTrustMode::Clear => bail!("clearing a theme prepares nothing"),
        ThemeBundleTrustMode::BuiltIn | ThemeBundleTrustMode::BuiltInGranted { .. } => {
            let file = shipped_manifest(&job.theme_name).context("unknown built-in theme")?;
            if let ThemeBundleTrustMode::BuiltInGranted {
                manifest_sha256, ..
            } = job.trust_mode
            {
                check_theme_digest(file.as_bytes(), manifest_sha256)?;
            }
            let mut theme = Theme::parse(file).map_err(anyhow::Error::msg)?;
            let source =
                shipped_bundle_source(&job.theme_name).context("missing built-in bundle")?;
            restrict_bundle(&mut theme, permissions);
            return ThemeBundleLoader::prepare(
                theme,
                WasmTrustContext::BuiltInTheme,
                &source,
                compile_worker,
                renderer,
            );
        }
        ThemeBundleTrustMode::AssetRepoGranted { authority, .. } => match authority {
            ThemeRepositoryAuthority::CoDev => {
                WasmTrustContext::for_repository_theme(true, None, false)
            }
            ThemeRepositoryAuthority::External { module_sha256 } => {
                ensure!(
                    !permissions.run_module || module_sha256.is_some(),
                    "missing external module approval"
                );
                WasmTrustContext::for_repository_theme(
                    false,
                    module_sha256.map(ModuleDigest::new),
                    false,
                )
            }
        },
        // Older brokers report repository trust, never individual grants.
        ThemeBundleTrustMode::AssetRepoExternal
        | ThemeBundleTrustMode::AssetRepoExternalApproved { .. }
        | ThemeBundleTrustMode::AssetRepoExternalSighted { .. }
        | ThemeBundleTrustMode::AssetRepoCoDevApproved => LEAST_TRUST,
    };
    let dir = job
        .bundle_dir
        .as_deref()
        .context("an asset repository theme names no bundle folder")?;
    let source = DirectoryAssetSource::new(dir)?;
    let manifest = source
        .read_asset(ASSET_THEME_BUNDLE_MANIFEST_FILE, MAX_THEME_MANIFEST_BYTES)
        .context("the theme's file cannot be read")?;
    if let ThemeBundleTrustMode::AssetRepoGranted {
        manifest_sha256, ..
    } = job.trust_mode
    {
        check_theme_digest(&manifest, manifest_sha256)?;
    }
    let text = String::from_utf8(manifest).context("the theme's file is not UTF-8 text")?;
    let mut theme = Theme::parse(&text).map_err(anyhow::Error::msg)?;
    // Its materials and pictures are registered under ids derived from the
    // name the desktop's scene knows the theme by (`repository:<repo>:<id>`),
    // not the plain name its own file gives.
    theme.name.clone_from(&job.theme_name);
    restrict_bundle(&mut theme, permissions);
    let preparer = ChildPreparer {
        wait,
        vulkan: job.vulkan,
        cpu_seconds: CHILD_CPU_SECONDS,
        #[cfg(test)]
        mode: job.child,
    };
    ThemeBundleLoader::prepare(theme, trust, &source, &preparer, renderer)
}

/// The loader instantiates a module to check that it starts. Restrict the
/// declaration before handing it to the loader, including that first start.
fn restrict_bundle(theme: &mut Theme, permissions: ThemeBundlePermissions) {
    use seeddesk_render::theme_bundle::WasmDecorationLayer;
    let Some(bundle) = theme.bundle.as_mut() else {
        return;
    };
    if !permissions.draw_overlay {
        bundle
            .materials
            .retain(|material| material.role != BundleMaterialRole::ScreenPost);
    }
    if let Some(module) = &mut bundle.wasm {
        if !permissions.draw_overlay {
            module
                .allowed_layers
                .retain(|layer| *layer == WasmDecorationLayer::Background);
        }
        if !permissions.run_module || module.allowed_layers.is_empty() {
            bundle.wasm = None;
        }
    }
}

pub struct RendererServer {
    config: RendererServerConfig,
    ring: Option<SealedMemfd>,
    renderer: Option<SceneRenderer>,
    dmabuf_ctx: Option<VulkanDmaBufContext>,
    active_transport: TransportKind,
    fp16_linear_verified: bool,
    device_identity: String,
    outputs: BTreeMap<u32, OutputState>,
    pending_output_colors: BTreeMap<u32, (ColorSpaceMode, OutputColorTransform)>,
    trees: BTreeMap<(ScenePlaneKind, SceneId), RetainedPlaneScene>,
    /// Most recent scene applied to each plane (used when a newly-added output
    /// submits `RingSlice::EMPTY` after `ApplySceneDelta` already updated the plane).
    latest_plane_scene: BTreeMap<ScenePlaneKind, SceneId>,
    /// Planes whose pipelined `ApplySceneDelta` failed (gap, missing reset, or
    /// decode error); the next `SubmitFrame` without a `Reset` rejects so the
    /// broker immediately requests a fresh full reset.
    poisoned_planes: BTreeSet<ScenePlaneKind>,
    /// The scene each output plane showed last, for frames carrying no delta.
    output_scenes: BTreeMap<(u32, ScenePlaneKind), SceneId>,
    capture_trees: BTreeMap<u32, SceneTree>,
    /// Shared canonical capture scenes fed by pipelined `ApplySceneDelta(for_capture=true)`.
    capture_streams: BTreeMap<SceneId, RetainedPlaneScene>,
    latest_capture_scene: Option<SceneId>,
    poisoned_capture: bool,
    client_buffers: BTreeMap<u64, ClientBufferResource>,
    surface_active_buffer: BTreeMap<SurfaceId, u64>,
    /// Shared-memory client buffers on Tier 2; the other tiers pack them.
    shm_uploads: Option<ShmUploads>,
    source_colors: BTreeMap<u64, SourceColorDescState>,
    theme_worker: ThemePrepareWorker,
    vulkan_shader_facts: Option<VulkanShaderFacts>,
    #[cfg(test)]
    theme_test_children: BTreeMap<String, TestChild>,
    /// Numbers every theme request (`StageThemeBundle` or a bundle staged
    /// directly); only the newest one's outcome is taken.
    theme_request_seq: u64,
    /// Commit these together with the prepared bundle. Never hand the
    /// previous theme a new theme's permissions while its worker runs.
    requested_permissions: ThemeBundlePermissions,
    active_permissions: ThemeBundlePermissions,
    /// Whether the theme currently preparing came from an Asset Repository.
    /// Combined with the active bundle's trust so a repository theme's desktop
    /// effects cannot bypass private-input protection while its bundle builds.
    requested_repository_theme: bool,
    /// Keep the last position private even across a theme switch, until
    /// the pointer moves off the control where the person left it.
    pointer_withheld_at: Option<[f32; 2]>,
    /// Whether [`Self::pointer_withheld_at`] was recorded on an exclusive
    /// plane or credential prompt, which withholds the pointer from every
    /// theme (built-in and repository alike).
    pointer_withheld_for_all: bool,
    /// The request whose bundle the worker is preparing, if any.
    pending_theme_prepare: Option<u64>,
    /// Whether the broker was handed the frame wake: a frame waiting for a
    /// pipeline or a theme preparation is then woken for, not animated.
    frame_wake_handed_over: bool,
    pending_theme_name: Option<String>,
    /// Drop the old bundle on the next vblank, even when its replacement
    /// is still preparing or has failed under the same name.
    pending_theme_clear: bool,
    ready_theme: Option<PreparedThemeBundle>,
    theme_switcher: AtomicThemeSwitcher,
    last_theme_decorations: Option<SandboxTickResult>,
    /// Runs the active theme's WebAssembly module off this thread, one
    /// instance per output.
    theme_module: ThemeModuleRunner,
    theme_decorations_refused: bool,
    /// Tests only: whether a frame waits for the tick it asks the module for
    /// before it decides whether to ask for another frame, as when a tick
    /// finishes, or traps, while its frame is still rendering.
    #[cfg(test)]
    theme_module_ticks_within_frame: bool,
    #[cfg(test)]
    unavailable_tiers: BTreeSet<RenderTier>,
    /// Opens the Vulkan tier on a device importing host memory, as the
    /// DMA-BUF device of a real card does, on any Vulkan implementation.
    #[cfg(test)]
    imports_host_memory: bool,
    /// Viewports named before their output was configured.
    pending_output_viewports: BTreeMap<u32, OutputViewport>,
    raster_images: BTreeSet<u64>,
    /// Live Wayland surfaces by output plane; never present for `Exclusive`.
    frame_surfaces: BTreeMap<(u32, ScenePlaneKind), FrameSurfaces>,
    next_frame_surfaces_revision: u64,
    composed_frames: BTreeMap<(u32, ScenePlaneKind), ComposedFrame>,
    frame_surfaces_refused: bool,
}

impl RendererServer {
    pub fn new(config: RendererServerConfig, ring: Option<SealedMemfd>) -> Result<Self> {
        let worker_cfg = shader_compile_worker_config(config.shader_cache.clone());
        let shader_worker =
            ShaderCompileWorker::new(worker_cfg).context("start shader compile worker pool")?;
        let theme_worker = ThemePrepareWorker::spawn(shader_worker)?;
        let theme_module = ThemeModuleRunner::spawn()?;

        Ok(Self {
            config,
            ring,
            renderer: None,
            dmabuf_ctx: None,
            active_transport: TransportKind::MemfdShm,
            fp16_linear_verified: false,
            device_identity: "uninitialized".to_owned(),
            outputs: BTreeMap::new(),
            pending_output_colors: BTreeMap::new(),
            trees: BTreeMap::new(),
            latest_plane_scene: BTreeMap::new(),
            poisoned_planes: BTreeSet::new(),
            output_scenes: BTreeMap::new(),
            capture_trees: BTreeMap::new(),
            capture_streams: BTreeMap::new(),
            latest_capture_scene: None,
            poisoned_capture: false,
            client_buffers: BTreeMap::new(),
            surface_active_buffer: BTreeMap::new(),
            shm_uploads: None,
            source_colors: BTreeMap::new(),
            theme_worker,
            vulkan_shader_facts: None,
            #[cfg(test)]
            theme_test_children: BTreeMap::new(),
            theme_request_seq: 0,
            requested_permissions: ThemeBundlePermissions::default(),
            active_permissions: ThemeBundlePermissions::default(),
            requested_repository_theme: false,
            pointer_withheld_at: None,
            pointer_withheld_for_all: false,
            pending_theme_prepare: None,
            frame_wake_handed_over: false,
            pending_theme_name: None,
            pending_theme_clear: false,
            ready_theme: None,
            theme_switcher: AtomicThemeSwitcher::new(),
            last_theme_decorations: None,
            theme_module,
            theme_decorations_refused: false,
            #[cfg(test)]
            theme_module_ticks_within_frame: false,
            #[cfg(test)]
            unavailable_tiers: BTreeSet::new(),
            #[cfg(test)]
            imports_host_memory: false,
            pending_output_viewports: BTreeMap::new(),
            raster_images: BTreeSet::new(),
            frame_surfaces: BTreeMap::new(),
            next_frame_surfaces_revision: 0,
            composed_frames: BTreeMap::new(),
            frame_surfaces_refused: false,
        })
    }

    /// Stages a prepared theme bundle (ThemeBundleLoader::prepare) to go live atomically on the
    /// next frame,
    /// replacing any previously staged bundle while leaving the currently drawing theme untouched
    /// until then.
    #[cfg(test)]
    fn stage_prepared_theme_bundle(&mut self, prepared: PreparedThemeBundle) {
        let seq = self.next_theme_request();
        self.theme_worker.supersede(seq);
        self.pending_theme_clear = false;
        self.pending_theme_prepare = None;
        self.pending_theme_name = None;
        // Synthetic fixtures start with the access their tests exercise.
        // Production always stages the broker's explicit choices.
        let inputs = !matches!(
            prepared.trust,
            WasmTrustContext::ExternalRepository { sighted: false, .. }
        );
        self.requested_permissions = ThemeBundlePermissions {
            run_module: prepared.module.is_some(),
            draw_overlay: true,
            read_screen: inputs,
            read_pointer: inputs,
        };
        self.requested_repository_theme = !matches!(prepared.trust, WasmTrustContext::BuiltInTheme);
        self.ready_theme = Some(prepared);
    }

    #[must_use]
    pub fn theme_preparation_pending(&self) -> bool {
        self.pending_theme_prepare.is_some()
    }

    fn vulkan_shader_facts(&self) -> Option<VulkanShaderFacts> {
        self.vulkan_shader_facts
    }

    fn next_theme_request(&mut self) -> u64 {
        self.theme_request_seq = self.theme_request_seq.wrapping_add(1);
        self.theme_request_seq
    }

    /// StageThemeBundle: clears the active bundle on the next vblank for Original, or prepares the
    /// named bundle off-thread
    /// for the first vblank after it finishes; supersedes any prior request.
    fn handle_stage_theme_bundle(
        &mut self,
        theme_name: String,
        bundle_dir: Option<String>,
        trust_mode: ThemeBundleTrustMode,
    ) {
        let seq = self.next_theme_request();
        self.theme_worker.supersede(seq);
        // A bundle prepared for an earlier request never goes live after it.
        self.ready_theme = None;
        // Even a bundle held to the strictest module budgets may have a
        // screen pass or pointer input. A new request ends all old grants.
        self.pending_theme_clear = self.active_permissions != ThemeBundlePermissions::default();
        self.requested_permissions = trust_mode.permissions();
        self.requested_repository_theme = trust_mode.is_repository_theme();
        if trust_mode == ThemeBundleTrustMode::Clear || theme_name == ORIGINAL_THEME_NAME {
            self.pending_theme_clear = true;
            self.pending_theme_prepare = None;
            self.pending_theme_name = None;
            self.requested_repository_theme = false;
            return;
        }
        let job = ThemePrepareJob {
            seq,
            #[cfg(test)]
            child: self
                .theme_test_children
                .get(&theme_name)
                .copied()
                .unwrap_or_default(),
            theme_name: theme_name.clone(),
            bundle_dir,
            trust_mode,
            vulkan: self.vulkan_shader_facts(),
        };
        match self.theme_worker.submit(job) {
            Ok(()) => {
                self.pending_theme_prepare = Some(seq);
                self.pending_theme_name = Some(theme_name);
            }
            Err(err) => {
                self.pending_theme_prepare = None;
                self.pending_theme_name = None;
                tracing::warn!(
                    theme = %theme_name,
                    error = %format!("{err:#}"),
                    "the theme cannot be prepared"
                );
                self.theme_request_failed(&theme_name);
            }
        }
    }

    /// A failed preparation can only leave an unprivileged bundle of the
    /// same theme in place. A pending withdrawal still takes effect.
    fn theme_request_failed(&mut self, theme_name: &str) {
        self.ready_theme = None;
        self.pending_theme_clear |= self
            .theme_switcher
            .active_theme_name()
            .is_some_and(|active| active != theme_name);
    }

    /// Drains completed theme preparation outcomes without blocking.
    /// Release builds (panic="abort") abort on worker panic; Disconnected handles clean shutdown or
    /// unwind test builds without spinning on every vblank.
    fn poll_theme_preparation(&mut self) {
        loop {
            match self.theme_worker.outcomes.try_recv() {
                Ok(outcome) => self.accept_theme_outcome(outcome),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if self.pending_theme_prepare.take().is_some() {
                        let theme_name = self.pending_theme_name.take().unwrap_or_default();
                        tracing::warn!(
                            theme = %theme_name,
                            "the theme preparation thread stopped before the theme was ready"
                        );
                        self.theme_request_failed(&theme_name);
                    }
                    return;
                }
            }
        }
    }

    /// Keeps `outcome` when it answers the newest request: a prepared bundle
    /// waits for the next vblank; a refusal clears another theme's bundle
    /// ([`Self::theme_request_failed`]).
    fn accept_theme_outcome(&mut self, outcome: ThemePrepareOutcome) {
        if outcome.seq != self.theme_request_seq {
            return;
        }
        self.pending_theme_prepare = None;
        self.pending_theme_name = None;
        match outcome.result {
            Ok(prepared) => self.ready_theme = Some(prepared),
            Err(err) => {
                tracing::warn!(
                    theme = %outcome.theme_name,
                    error = %theme_refusal_text(outcome.trust_mode, &err),
                    "the theme bundle could not be prepared"
                );
                self.theme_request_failed(&outcome.theme_name);
            }
        }
    }

    #[cfg(test)]
    fn wait_for_theme_preparation(&mut self) {
        while self.pending_theme_prepare.is_some() {
            let outcome = self
                .theme_worker
                .outcomes
                .recv()
                .expect("the theme preparation thread stopped");
            self.accept_theme_outcome(outcome);
        }
    }

    #[must_use]
    pub fn active_theme_generation(&self) -> u64 {
        self.theme_switcher.active_generation()
    }

    #[must_use]
    pub fn active_theme_name(&self) -> Option<&str> {
        self.theme_switcher.active_theme_name()
    }

    #[must_use]
    pub fn last_theme_switch(&self) -> Option<&ThemeSwitchReceipt> {
        self.theme_switcher.last_receipt()
    }

    /// What the active theme's WebAssembly module drew for the latest frame,
    /// after the sandbox's exclusive-plane, accessibility and anti-spoofing
    /// rules; `None` while no active theme runs a module.
    #[must_use]
    pub fn last_theme_decorations(&self) -> Option<&SandboxTickResult> {
        self.last_theme_decorations.as_ref()
    }

    /// Blocks until the active theme's module has run every frame asked of
    /// it so far, so the next frame draws what it made. For tests: the
    /// drawing thread itself never waits for the module.
    #[cfg(test)]
    pub(crate) fn wait_for_theme_module(&self) {
        self.theme_module.wait_idle();
    }

    #[must_use]
    pub fn active_transport(&self) -> TransportKind {
        self.active_transport
    }

    #[must_use]
    pub fn fp16_linear_verified(&self) -> bool {
        self.fp16_linear_verified
    }

    #[must_use]
    pub fn device_identity(&self) -> &str {
        &self.device_identity
    }

    #[must_use]
    pub fn output_transport(&self, output_id: u32) -> Option<TransportKind> {
        self.outputs.get(&output_id).map(|o| o.transport)
    }

    #[must_use]
    pub fn output_scale_percent(&self, output_id: u32) -> Option<u16> {
        self.outputs.get(&output_id).map(|o| o.scale_percent)
    }

    #[must_use]
    pub fn output_viewport(&self, output_id: u32) -> Option<(f32, f32, u16)> {
        self.outputs.get(&output_id).map(|o| {
            (
                o.viewport.origin_x,
                o.viewport.origin_y,
                o.viewport.scale_percent,
            )
        })
    }

    #[must_use]
    pub fn raster_image_count(&self) -> usize {
        self.raster_images.len()
    }

    #[must_use]
    pub fn frame_surfaces(
        &self,
        output_id: u32,
        plane: ScenePlaneKind,
    ) -> Option<(bool, &[CompositedSurfacePlacement])> {
        self.frame_surfaces
            .get(&(output_id, plane))
            .map(|f| (f.shell_above_clients, f.surfaces.as_slice()))
    }

    #[must_use]
    pub fn scene_tree(&self, output_id: u32, plane: ScenePlaneKind) -> Option<&SceneTree> {
        let scene_id = self.output_scenes.get(&(output_id, plane))?;
        self.trees.get(&(plane, *scene_id)).map(|scene| &scene.tree)
    }

    #[must_use]
    pub fn retained_scene_count(&self) -> usize {
        self.trees.len()
    }

    /// Records that `(output_id, plane)` shows `scene_id`, dropping the scene
    /// it showed before when no other output plane still shows it.
    fn bind_output_scene(&mut self, key: (u32, ScenePlaneKind), scene_id: SceneId) {
        let Some(previous) = self.output_scenes.insert(key, scene_id) else {
            return;
        };
        let plane = key.1;
        if previous != scene_id
            && !self
                .output_scenes
                .iter()
                .any(|(&(_, p), &id)| p == plane && id == previous)
        {
            self.trees.remove(&(plane, previous));
            // A tree made again under this key numbers its revisions afresh.
            self.composed_frames
                .retain(|_, composed| composed.tree_key != (plane, previous));
        }
    }

    /// Persistent canonical-capture [`SceneTree`] for `output_id`, if a dedicated
    /// `capture_retained_scene` stream has been submitted.
    #[must_use]
    pub fn capture_tree(&self, output_id: u32) -> Option<&SceneTree> {
        self.capture_trees.get(&output_id)
    }

    #[must_use]
    pub fn output_color_mode(&self, output_id: u32) -> Option<ColorSpaceMode> {
        self.outputs.get(&output_id).map(|o| o.color_mode)
    }

    /// Serves messages from `endpoint` until `DrainAndExit` is received or the peer closes.
    pub fn run(&mut self, endpoint: &SeqpacketEndpoint) -> Result<()> {
        if self.config.promote_submit_thread {
            let _ = crate::promote_renderer_submit_thread();
        }
        loop {
            match endpoint.recv_event(&seeddesk_wait::Forever)? {
                RecvEvent::Message { seq, msg, fds, .. } => {
                    let keep_running = self.handle_message(endpoint, seq, msg, fds)?;
                    if seeddesk_core::realtime::take_runaway_demotion() {
                        tracing::warn!(
                            event = "thread_realtime_demoted",
                            role = seeddesk_core::realtime::RealtimeRole::RendererSubmitThread.name(),
                            reason = "rlimit_rttime_soft_limit",
                            "renderer submit thread exceeded its realtime budget and runs at normal priority until restart"
                        );
                    }
                    if !keep_running {
                        return Ok(());
                    }
                }
                RecvEvent::PeerClosed => {
                    tracing::info!("broker closed renderer IPC endpoint; exiting cleanly");
                    return Ok(());
                }
                RecvEvent::TimedOut => continue,
            }
        }
    }

    pub fn handle_message(
        &mut self,
        endpoint: &SeqpacketEndpoint,
        seq: u64,
        msg: RendererMessage,
        fds: Vec<OwnedFd>,
    ) -> Result<bool> {
        match msg {
            RendererMessage::RendererHello {
                protocol_major,
                protocol_minor,
                preferred_transport,
                allow_software_vulkan,
                color_managed,
            } => {
                self.handle_hello(
                    endpoint,
                    seq,
                    protocol_major,
                    protocol_minor,
                    preferred_transport,
                    allow_software_vulkan,
                    color_managed,
                    fds,
                )?;
            }
            RendererMessage::ConfigureOutputSwapchain {
                output_id,
                width,
                height,
                refresh_mhz,
                scale_percent,
                slots,
            } => {
                self.handle_configure_swapchain(
                    endpoint,
                    seq,
                    output_id,
                    width,
                    height,
                    refresh_mhz,
                    scale_percent,
                    slots,
                    fds,
                )?;
            }
            RendererMessage::SetOutputColor {
                output_id,
                linear_mode,
                matrix_3x3,
                lut_ring_slice,
                opacity,
            } => {
                // Fire-and-forget: a table that does not decode is refused on
                // its own, and the output keeps the transform it had.
                if let Err(err) = self.handle_set_output_color(
                    output_id,
                    linear_mode,
                    matrix_3x3,
                    lut_ring_slice,
                    opacity,
                ) {
                    tracing::warn!(
                        event = "renderer_output_color_refused",
                        output_id,
                        error = %format_args!("{err:#}"),
                        "refused an output colour change; the display keeps its previous colours"
                    );
                }
            }
            RendererMessage::SetSourceColorDescription {
                description_id,
                matrix_3x3,
                lut_ring_slice,
                premultiplied,
            } => {
                if let Err(err) = self.handle_set_source_color(
                    description_id,
                    matrix_3x3,
                    lut_ring_slice,
                    premultiplied,
                ) {
                    tracing::warn!(
                        event = "renderer_source_color_refused",
                        description_id,
                        error = %format_args!("{err:#}"),
                        "refused a source colour description; surfaces using it keep their previous colours"
                    );
                }
            }
            RendererMessage::DropSourceColorDescription { description_id } => {
                self.source_colors.remove(&description_id);
            }
            RendererMessage::RegisterClientBuffer {
                buffer_id,
                surface_id,
                backing,
                damage,
            } => {
                self.handle_register_client_buffer(
                    endpoint, seq, buffer_id, surface_id, backing, damage, fds,
                )?;
            }
            RendererMessage::ReleaseClientBuffer { buffer_id } => {
                self.handle_release_client_buffer(buffer_id);
            }
            RendererMessage::SubmitFrame {
                output_id,
                target_present_ns,
                swapchain_slot,
                plane,
                ring_slice,
                background_rgba,
                pointer_pos,
                pointer_vel,
                reduce_motion,
                high_contrast,
                screen_effects_off,
                host_card_shown,
                shown_slot,
                particles_ring_slice,
            } => {
                self.handle_submit_frame(
                    endpoint,
                    seq,
                    SubmitFrameArgs {
                        output_id,
                        target_present_ns,
                        swapchain_slot,
                        plane,
                        ring_slice,
                        background_rgba,
                        pointer_pos,
                        pointer_vel,
                        reduce_motion,
                        high_contrast,
                        screen_effects_off,
                        host_card_shown,
                        shown_slot,
                        particles_ring_slice,
                    },
                    fds,
                )?;
            }
            RendererMessage::SubmitCapture {
                output_id,
                width,
                height,
                ring_slice,
                background_rgba,
                output_stride,
                output_size_bytes,
                target_present_ns,
                pointer_pos,
                reduce_motion,
                high_contrast,
                screen_effects_off,
                host_card_shown,
                composite_desktop,
            } => {
                self.handle_submit_capture(
                    endpoint,
                    seq,
                    CaptureArgs {
                        output_id,
                        width,
                        height,
                        ring_slice,
                        background_rgba,
                        output_stride,
                        output_size_bytes,
                        target_present_ns,
                        pointer_pos,
                        reduce_motion,
                        high_contrast,
                        screen_effects_off,
                        host_card_shown,
                        composite_desktop,
                    },
                    fds,
                )?;
            }
            RendererMessage::Ping { nonce } => {
                endpoint.send_message(seq, &RendererMessage::Pong { nonce }, &[])?;
            }
            RendererMessage::DrainAndExit => {
                tracing::info!("received DrainAndExit; draining render daemon");
                return Ok(false);
            }
            RendererMessage::SetOutputViewport {
                output_id,
                origin_x,
                origin_y,
                scale_percent,
            } => {
                self.handle_set_output_viewport(output_id, origin_x, origin_y, scale_percent);
            }
            RendererMessage::RegisterRasterImage {
                resource_id,
                width,
                height,
                size_bytes,
                premultiplied,
            } => {
                let result = self.register_raster_image_inner(
                    resource_id,
                    width,
                    height,
                    size_bytes,
                    premultiplied,
                    fds,
                );
                let reply = match result {
                    Ok(()) => RendererMessage::RasterImageStatus {
                        resource_id,
                        ok: true,
                        error: None,
                    },
                    Err(err) => {
                        tracing::warn!(resource_id, error = %format!("{err:#}"), "refused raster image");
                        RendererMessage::RasterImageStatus {
                            resource_id,
                            ok: false,
                            error: Some(format!("{err:#}")),
                        }
                    }
                };
                endpoint.send_message(seq, &reply, &[])?;
            }
            RendererMessage::ReleaseRasterImage { resource_id } => {
                self.handle_release_raster_image(resource_id);
            }
            RendererMessage::SetFrameSurfaces {
                output_id,
                plane,
                shell_above_clients,
                surfaces,
            } => {
                self.handle_set_frame_surfaces(output_id, plane, shell_above_clients, surfaces);
            }
            RendererMessage::ApplySceneDelta {
                plane,
                for_capture,
                ring_slice,
                expected_prev_sequence,
            } => {
                self.handle_apply_scene_delta(
                    plane,
                    for_capture,
                    ring_slice,
                    expected_prev_sequence,
                );
            }
            RendererMessage::StageThemeBundle {
                theme_name,
                bundle_dir,
                trust_mode,
            } => {
                self.handle_stage_theme_bundle(theme_name, bundle_dir, trust_mode);
            }
            unexpected => {
                bail!("unexpected daemon-bound renderer message: {unexpected:?}");
            }
        }
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_hello(
        &mut self,
        endpoint: &SeqpacketEndpoint,
        seq: u64,
        protocol_major: u16,
        protocol_minor: u16,
        preferred_transport: TransportKind,
        allow_software_vulkan: bool,
        color_managed: bool,
        mut fds: Vec<OwnedFd>,
    ) -> Result<()> {
        ensure!(
            protocol_major == seeddesk_core::renderer_protocol::RENDERER_PROTOCOL_MAJOR,
            "incompatible RendererHello protocol_major {protocol_major}"
        );

        // Attach the 4 MiB SceneRing memfd if delivered on RendererHello rather than CLI.
        if let Some(ring_fd) = fds.pop() {
            ensure!(fds.is_empty(), "RendererHello carried unexpected extra FDs");
            self.ring = Some(
                SealedMemfd::map_fd(ring_fd, SCENE_RING_BYTES)
                    .context("map 4 MiB SceneRing from RendererHello")?,
            );
        }

        let init =
            self.initialize_renderer(preferred_transport, allow_software_vulkan, color_managed)?;
        let active_tier = init.renderer.active_tier();
        let transport = init.transport;
        let device_identity = init.device_identity;
        let fp16_linear_verified = init.fp16_linear_verified;
        let importable_formats = init.importable_formats;
        self.vulkan_shader_facts = (active_tier == RenderTier::Vulkan)
            .then(|| {
                init.shared_device_shader_facts
                    .or_else(|| init.renderer.vulkan_shader_facts())
            })
            .flatten();

        let mut renderer = init.renderer;
        // A broker that watches the frame wake draws a frame that left out
        // a pipeline again once it is built; an older one keeps such frames
        // animating instead.
        let frame_wake = if protocol_minor >= RENDERER_FRAME_WAKE_MINOR {
            match seeddesk_wait::Wake::new() {
                Ok(wake) => {
                    let wake = Arc::new(wake);
                    let ring = Arc::clone(&wake);
                    let waker: PipelineWaker = Arc::new(move || {
                        // A wake that cannot be written is a full counter,
                        // readable already.
                        let _ = ring.wake();
                    });
                    renderer.set_pipeline_waker(Some(Arc::clone(&waker)));
                    // A theme finished preparing wakes the broker the same
                    // way, and so does a theme module the sandbox stopped:
                    // every display then draws without its decorations.
                    self.theme_worker.set_waker(Some(Arc::clone(&waker)));
                    self.theme_module.set_waker(Some(waker));
                    Some(wake)
                }
                Err(error) => {
                    tracing::warn!(%error, "no frame wake; frames missing a pipeline keep animating");
                    None
                }
            }
        } else {
            None
        };
        self.frame_wake_handed_over = frame_wake.is_some();
        // The broker must heed what the GPU still reads, or it would write
        // under an import; without that, pixels are staged before the answer.
        let host_memory = init
            .host_memory
            .filter(|_| protocol_minor >= RENDERER_SHM_READING_MINOR);
        self.shm_uploads = match (
            renderer.shared_vulkan_device(),
            renderer.shared_vulkan_queue(),
        ) {
            (Some(device), Some(queue)) => Some(ShmUploads::new(
                Arc::clone(device),
                Arc::clone(queue),
                host_memory,
            )),
            _ => None,
        };
        self.renderer = Some(renderer);
        self.dmabuf_ctx = init.dmabuf_ctx;
        self.active_transport = transport;
        self.fp16_linear_verified = fp16_linear_verified;
        self.device_identity = device_identity.clone();

        let backend = match active_tier {
            RenderTier::Vulkan => RendererBackendKind::Vulkan,
            RenderTier::Gles3 => RendererBackendKind::Gles3,
            RenderTier::Cpu => RendererBackendKind::Cpu,
        };
        let reported_build_id = self
            .config
            .build_id
            .clone()
            .unwrap_or_else(|| build_id().to_owned());

        endpoint.send_message(
            seq,
            &RendererMessage::RendererReady {
                backend,
                transport,
                device_identity,
                fp16_linear_verified,
                importable_formats,
                build_id: reported_build_id,
            },
            &frame_wake
                .as_ref()
                .map(|wake| wake.as_fd())
                .into_iter()
                .collect::<Vec<_>>(),
        )
    }

    /// Initializes SceneRenderer and optional VulkanDmaBufContext on at most one Vulkan logical
    /// device and queue:
    /// when probe_vulkan_dmabuf succeeds, SceneRenderer::with_shared_vulkan shares its device/queue
    /// for DMA-BUF import, sync, and Tier 2 rendering.
    fn initialize_renderer(
        &self,
        preferred_transport: TransportKind,
        allow_software_vulkan: bool,
        color_managed: bool,
    ) -> Result<InitializedRenderer> {
        let renderer_cfg = SceneRendererConfig {
            allow_software_vulkan,
            color_mode: if color_managed {
                ColorSpaceMode::LinearFp16
            } else {
                ColorSpaceMode::EncodedSrgb
            },
            shader_cache: self.config.shader_cache.clone(),
            pipeline_preparation: self.config.pipeline_preparation.clone(),
            ..SceneRendererConfig::default()
        };

        // Non-Vulkan forced tiers skip Vulkan probing completely. A forced
        // tier runs exactly that tier: one that cannot start fails the
        // daemon, which the broker answers by drawing itself.
        if let Some(tier @ (RenderTier::Gles3 | RenderTier::Cpu)) = self.config.forced_tier {
            let mut renderer = self.open_forced_tier(tier, renderer_cfg)?;
            let fp16_linear_verified = renderer.verify_fp16_linear_support().unwrap_or(false);
            let device_identity = match tier {
                RenderTier::Gles3 => "gles3".to_owned(),
                RenderTier::Cpu => "cpu-software".to_owned(),
                RenderTier::Vulkan => unreachable!(),
            };
            return Ok(InitializedRenderer {
                renderer,
                dmabuf_ctx: None,
                transport: TransportKind::MemfdShm,
                device_identity,
                fp16_linear_verified,
                importable_formats: Vec::new(),
                host_memory: None,
                shared_device_shader_facts: None,
            });
        }

        #[cfg(test)]
        if self.imports_host_memory {
            let (device, queue, importer) = crate::host_memory::open_importing_device_for_tests();
            return Ok(InitializedRenderer {
                renderer: SceneRenderer::with_shared_vulkan(device, queue, renderer_cfg)?,
                dmabuf_ctx: None,
                transport: TransportKind::MemfdShm,
                device_identity: "host-memory-test".to_owned(),
                fp16_linear_verified: false,
                importable_formats: Vec::new(),
                host_memory: Some(importer),
                shared_device_shader_facts: None,
            });
        }

        #[cfg(test)]
        if let Some(tier) = self
            .config
            .forced_tier
            .filter(|tier| self.unavailable_tiers.contains(tier))
        {
            bail!("forced render tier {tier:?} cannot start: unavailable on this test machine");
        }

        // Probe DMA-BUF Vulkan first so we open one shared logical device/queue
        // when hardware DMA-BUF extensions are available.
        let probe = probe_vulkan_dmabuf(allow_software_vulkan);
        if let Some(ctx) = probe.context {
            match SceneRenderer::with_shared_vulkan(
                ctx.shared_device(),
                ctx.shared_queue(),
                renderer_cfg.clone(),
            ) {
                Ok(mut renderer) => {
                    let fp16_linear_verified =
                        renderer.verify_fp16_linear_support().unwrap_or(false);
                    let host_memory = ctx.host_memory_importer();
                    let shared_device_shader_facts = Some(ctx.shader_facts());
                    let use_dmabuf = preferred_transport == TransportKind::DmaBufSyncFile
                        && probe.transport == TransportKind::DmaBufSyncFile;
                    let (transport, dmabuf_ctx) = if use_dmabuf {
                        (TransportKind::DmaBufSyncFile, Some(ctx))
                    } else {
                        // Drop the DMA-BUF wrapper while `renderer` keeps the
                        // single shared `Arc<wgpu::Device>` + `Arc<wgpu::Queue>` alive.
                        (TransportKind::MemfdShm, None)
                    };
                    return Ok(InitializedRenderer {
                        renderer,
                        dmabuf_ctx,
                        transport,
                        importable_formats: probe.capabilities.importable_formats(),
                        device_identity: probe.capabilities.device_identity,
                        fp16_linear_verified,
                        host_memory,
                        shared_device_shader_facts,
                    });
                }
                Err(err) => {
                    if self.config.forced_tier == Some(RenderTier::Vulkan) {
                        return Err(err).context("initialize shared Vulkan SceneRenderer");
                    }
                    tracing::warn!(
                        error = %err,
                        "shared Vulkan SceneRenderer initialization failed; falling back below Tier 2"
                    );
                    drop(ctx);
                    let mut renderer =
                        SceneRenderer::with_tier(RenderTier::Gles3, renderer_cfg.clone())
                            .or_else(|_| SceneRenderer::with_tier(RenderTier::Cpu, renderer_cfg))?;
                    let fp16_linear_verified =
                        renderer.verify_fp16_linear_support().unwrap_or(false);
                    let device_identity = match renderer.active_tier() {
                        RenderTier::Gles3 => "gles3".to_owned(),
                        RenderTier::Cpu => "cpu-software".to_owned(),
                        RenderTier::Vulkan => unreachable!(),
                    };
                    return Ok(InitializedRenderer {
                        renderer,
                        dmabuf_ctx: None,
                        transport: TransportKind::MemfdShm,
                        device_identity,
                        fp16_linear_verified,
                        importable_formats: Vec::new(),
                        host_memory: None,
                        shared_device_shader_facts: None,
                    });
                }
            }
        }

        // Probe opened no Vulkan device (e.g. lavapipe or headless runner); let
        // `SceneRenderer` open its own Tier 2 / Tier 1 / Tier 0 backend cleanly.
        let mut renderer = match self.config.forced_tier {
            Some(tier) => self.open_forced_tier(tier, renderer_cfg)?,
            None => SceneRenderer::new(renderer_cfg),
        };
        let fp16_linear_verified = renderer.verify_fp16_linear_support().unwrap_or(false);
        let (device_identity, importable_formats) = match renderer.active_tier() {
            RenderTier::Vulkan => {
                let importable_formats = probe.capabilities.importable_formats();
                (probe.capabilities.device_identity, importable_formats)
            }
            RenderTier::Gles3 => ("gles3".to_owned(), Vec::new()),
            RenderTier::Cpu => ("cpu-software".to_owned(), Vec::new()),
        };

        Ok(InitializedRenderer {
            renderer,
            dmabuf_ctx: None,
            transport: TransportKind::MemfdShm,
            device_identity,
            fp16_linear_verified,
            importable_formats,
            host_memory: None,
            shared_device_shader_facts: None,
        })
    }

    fn open_forced_tier(
        &self,
        tier: RenderTier,
        renderer_cfg: SceneRendererConfig,
    ) -> Result<SceneRenderer> {
        #[cfg(test)]
        if self.unavailable_tiers.contains(&tier) {
            bail!("forced render tier {tier:?} cannot start: unavailable on this test machine");
        }
        SceneRenderer::with_tier(tier, renderer_cfg)
            .with_context(|| format!("forced render tier {tier:?} cannot start"))
    }

    #[cfg(test)]
    pub(crate) fn make_tier_unavailable(&mut self, tier: RenderTier) {
        self.unavailable_tiers.insert(tier);
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_configure_swapchain(
        &mut self,
        endpoint: &SeqpacketEndpoint,
        seq: u64,
        output_id: u32,
        width: u32,
        height: u32,
        refresh_mhz: u32,
        scale_percent: u16,
        slots_desc: Vec<SwapchainSlotDesc>,
        fds: Vec<OwnedFd>,
    ) -> Result<()> {
        ensure!(
            self.renderer.is_some(),
            "ConfigureOutputSwapchain received before RendererHello"
        );
        ensure!(
            width > 0 && height > 0 && scale_percent >= 1 && !slots_desc.is_empty(),
            "invalid swapchain configuration for output {output_id}"
        );

        let is_memfd = matches!(slots_desc[0], SwapchainSlotDesc::MemfdShm { .. });
        let accepted_transport = if is_memfd {
            TransportKind::MemfdShm
        } else {
            TransportKind::DmaBufSyncFile
        };

        let mut slots = Vec::with_capacity(slots_desc.len());
        if is_memfd {
            ensure!(
                fds.len() == slots_desc.len(),
                "MemfdShm swapchain for output {output_id} declared {} slots but supplied {} FDs",
                slots_desc.len(),
                fds.len()
            );
            for (desc, fd) in slots_desc.into_iter().zip(fds) {
                let SwapchainSlotDesc::MemfdShm {
                    width: sw,
                    height: sh,
                    stride,
                    size_bytes,
                } = desc
                else {
                    bail!("mixed swapchain slot kinds in ConfigureOutputSwapchain");
                };
                ensure!(
                    sw == width && sh == height,
                    "swapchain slot dimensions {sw}x{sh} do not match output {width}x{height}"
                );
                let min_stride = width
                    .checked_mul(4)
                    .context("swapchain slot stride overflow")?;
                ensure!(
                    stride >= min_stride,
                    "swapchain slot stride {stride} smaller than width*4 ({min_stride})"
                );
                let needed = u64::from(stride)
                    .checked_mul(u64::from(height))
                    .context("swapchain slot byte size overflow")?;
                ensure!(
                    size_bytes >= needed,
                    "swapchain slot size_bytes {size_bytes} smaller than stride*height ({needed})"
                );
                let len =
                    usize::try_from(size_bytes).context("swapchain slot size_bytes overflow")?;
                let memfd = SealedMemfd::map_fd(fd, len).with_context(|| {
                    format!("map MemfdShm swapchain slot for output {output_id}")
                })?;
                slots.push(SwapchainSlot::MemfdShm { memfd, stride });
            }
        } else {
            let dmabuf_ctx = self.dmabuf_ctx.as_ref().ok_or_else(|| {
                anyhow::anyhow!(
                    "DmaBuf swapchain requested for output {output_id}, but DMA-BUF transport is not active"
                )
            })?;
            let borrowed_fds: Vec<_> = fds.iter().map(AsFd::as_fd).collect();
            for (slot_idx, desc) in slots_desc.into_iter().enumerate() {
                let SwapchainSlotDesc::DmaBuf {
                    width: sw,
                    height: sh,
                    fourcc,
                    modifier,
                    planes,
                } = desc
                else {
                    bail!("mixed swapchain slot kinds in ConfigureOutputSwapchain");
                };
                ensure!(
                    sw == width && sh == height,
                    "DMA-BUF swapchain slot {slot_idx} dimensions {sw}x{sh} do not match {width}x{height}"
                );
                let label = format!("seeddesk-renderer output {output_id} slot {slot_idx}");
                let texture = match dmabuf_ctx.import_dmabuf_texture(
                    &DmaBufImportDesc {
                        label: &label,
                        width: sw,
                        height: sh,
                        fourcc,
                        modifier,
                        planes: &planes,
                        scanout_target: true,
                        y_inverted: false,
                    },
                    &borrowed_fds,
                ) {
                    Ok(texture) => texture,
                    Err(err) => {
                        tracing::warn!(
                            output_id,
                            slot_idx,
                            error = %err,
                            "DMA-BUF swapchain import failed; declining DMA-BUF so broker can fall back to MemfdShm"
                        );
                        return endpoint.send_message(
                            seq,
                            &RendererMessage::OutputSwapchainReady {
                                output_id,
                                slot_count: 0,
                                accepted_transport: TransportKind::MemfdShm,
                            },
                            &[],
                        );
                    }
                };
                slots.push(SwapchainSlot::DmaBuf { texture });
            }
        }

        // Preserve any previously configured or pre-swapchain output color transform across modesets.
        let (color_mode, output_transform) = match self.outputs.get(&output_id) {
            Some(prev) => {
                self.pending_output_colors.remove(&output_id);
                (prev.color_mode, prev.output_transform.clone())
            }
            None => self
                .pending_output_colors
                .remove(&output_id)
                .unwrap_or_else(|| {
                    (
                        self.renderer
                            .as_ref()
                            .map_or(ColorSpaceMode::EncodedSrgb, SceneRenderer::color_mode),
                        OutputColorTransform::default(),
                    )
                }),
        };

        if let Some(renderer) = self.renderer.as_mut() {
            // Only this output's planes start over; every other output keeps
            // its idle frame.
            for plane in [ScenePlaneKind::Normal, ScenePlaneKind::Exclusive] {
                renderer.invalidate_render_target(output_target_key(output_id, plane));
            }
        }
        // The output's ladder judges its frames against its own refresh from
        // now on; a modeset keeps the level it reached.
        let frame_clock = match self.outputs.get_mut(&output_id) {
            Some(prev) => {
                let mut clock = std::mem::replace(
                    &mut prev.frame_clock,
                    OutputFrameClock::new(0, QualityLevel::default()),
                );
                clock.set_refresh_mhz(refresh_mhz);
                clock
            }
            None => OutputFrameClock::new(refresh_mhz, QualityLevel::default()),
        };

        // A modeset keeps the output's viewport; one named before the output
        // existed applies now.
        let viewport = match self.outputs.get(&output_id) {
            Some(prev) if prev.viewport.explicit => prev.viewport,
            _ => self
                .pending_output_viewports
                .remove(&output_id)
                .unwrap_or_else(|| OutputViewport::unset(scale_percent)),
        };

        let slot_count = slots.len() as u32;
        let slot_planes = vec![None; slots.len()];
        let slot_drawings = vec![None; slots.len()];
        self.outputs.insert(
            output_id,
            OutputState {
                width,
                height,
                scale_percent,
                transport: accepted_transport,
                slots,
                slot_planes,
                slot_drawings,
                color_mode,
                output_transform,
                last_written_slot: None,
                last_plane: None,
                viewport,
                frame_clock,
            },
        );

        endpoint.send_message(
            seq,
            &RendererMessage::OutputSwapchainReady {
                output_id,
                slot_count,
                accepted_transport,
            },
            &[],
        )
    }

    fn handle_set_output_color(
        &mut self,
        output_id: u32,
        linear_mode: bool,
        matrix_3x3: [[f32; 3]; 3],
        lut_ring_slice: Option<RingSlice>,
        opacity: f32,
    ) -> Result<()> {
        let encode_luts = self.decode_luts_from_ring(lut_ring_slice)?;
        let color_mode = if linear_mode {
            ColorSpaceMode::LinearFp16
        } else {
            ColorSpaceMode::EncodedSrgb
        };
        let transform = OutputColorTransform {
            matrix: matrix_3x3,
            encode_luts,
            opacity,
        };
        if let Some(output) = self.outputs.get_mut(&output_id) {
            output.color_mode = color_mode;
            output.output_transform = transform;
            output.last_written_slot = None;
            output.slot_planes.fill(None);
            output.slot_drawings.fill(None);
            self.pending_output_colors.remove(&output_id);
        } else {
            self.pending_output_colors
                .insert(output_id, (color_mode, transform));
        }
        if let Some(renderer) = self.renderer.as_mut() {
            for plane in [ScenePlaneKind::Normal, ScenePlaneKind::Exclusive] {
                renderer.invalidate_render_target(output_target_key(output_id, plane));
            }
        }
        Ok(())
    }

    fn handle_set_source_color(
        &mut self,
        description_id: u64,
        matrix_3x3: [[f32; 3]; 3],
        lut_ring_slice: Option<RingSlice>,
        premultiplied: bool,
    ) -> Result<()> {
        ensure!(
            self.source_colors.contains_key(&description_id)
                || self.source_colors.len() < MAX_SOURCE_COLOR_DESCRIPTIONS,
            "source color description table reached limit {MAX_SOURCE_COLOR_DESCRIPTIONS}"
        );
        let decode_luts = self.decode_luts_from_ring(lut_ring_slice)?;
        self.source_colors.insert(
            description_id,
            SourceColorDescState {
                _matrix_3x3: matrix_3x3,
                _decode_luts: decode_luts,
                premultiplied,
            },
        );
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_register_client_buffer(
        &mut self,
        endpoint: &SeqpacketEndpoint,
        seq: u64,
        buffer_id: u64,
        surface_id: u64,
        backing: ClientBufferBacking,
        damage: Option<ClientBufferDamage>,
        fds: Vec<OwnedFd>,
    ) -> Result<()> {
        let surface_id = SurfaceId(surface_id);
        let result =
            self.register_client_buffer_inner(buffer_id, surface_id, backing, damage.as_ref(), fds);
        // Read after the new buffer took over: no copy out of an earlier one
        // can start any more.
        let reading = self
            .shm_uploads
            .as_mut()
            .map(|uploads| uploads.reading(surface_id))
            .unwrap_or_default();
        let (ok, error) = match result {
            Ok(()) => (true, None),
            Err(err) => (false, Some(format!("{err:#}"))),
        };
        let reply = RendererMessage::ClientBufferStatus {
            buffer_id,
            ok,
            error,
            reading,
        };
        endpoint.send_message(seq, &reply, &[])
    }

    fn register_client_buffer_inner(
        &mut self,
        buffer_id: u64,
        surface_id: SurfaceId,
        backing: ClientBufferBacking,
        damage: Option<&ClientBufferDamage>,
        mut fds: Vec<OwnedFd>,
    ) -> Result<()> {
        let renderer = self
            .renderer
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("RegisterClientBuffer before RendererHello"))?;

        match backing {
            ClientBufferBacking::MemfdShm {
                width,
                height,
                stride,
                size_bytes,
                fourcc,
            } => {
                ensure!(
                    width > 0 && height > 0,
                    "client buffer dimensions must be positive"
                );
                // The buffer becomes one texture on a wgpu device; the other
                // tiers have no such texture.
                if let Some(device) = renderer.shared_vulkan_device() {
                    let limit = device.limits().max_texture_dimension_2d;
                    ensure!(
                        width <= limit && height <= limit,
                        "client buffer {width}x{height} exceeds device texture limit {limit}"
                    );
                }
                let layout = ShmLayout::of(fourcc)?;
                let row_bytes = width
                    .checked_mul(4)
                    .context("client buffer row byte size overflow")?;
                ensure!(
                    stride >= row_bytes,
                    "client buffer stride {stride} smaller than width*4 ({row_bytes})"
                );
                let needed = u64::from(stride)
                    .checked_mul(u64::from(height))
                    .context("client buffer byte size overflow")?;
                ensure!(
                    size_bytes >= needed,
                    "client buffer size_bytes {size_bytes} smaller than stride*height ({needed})"
                );
                ensure!(
                    fds.len() == 1,
                    "MemfdShm client buffer requires exactly 1 FD, got {}",
                    fds.len()
                );
                let fd = fds.remove(0);
                let len = usize::try_from(size_bytes).context("client buffer size overflow")?;
                if let Some(uploads) = self.shm_uploads.as_mut() {
                    let buffer = ShmBuffer {
                        width,
                        height,
                        stride,
                        len,
                        layout,
                    };
                    uploads.register(renderer, surface_id, buffer_id, buffer, damage, fd)?;
                    self.client_buffers.insert(
                        buffer_id,
                        ClientBufferResource::UploadedShm {
                            surface_id,
                            opaque: layout.opaque,
                            y_inverted: false,
                        },
                    );
                    self.surface_active_buffer.insert(surface_id, buffer_id);
                    return Ok(());
                }
                let memfd = SealedMemfd::map_fd(fd, len).context("map MemfdShm client buffer")?;
                // Must be size-sealed: orientation flips re-read this mapping, and a shrinkable
                // memfd would leave unbacked pages (SIGBUS).
                ensure!(
                    memfd.is_size_sealed(),
                    "MemfdShm client buffer must be sealed against shrinking and growing"
                );

                let rgba = packed_rows(memfd.as_slice(), width, height, stride, false, layout);

                // Formats without an alpha channel stay opaque; alpha formats
                // are premultiplied unless their colour description says
                // otherwise (`apply_source_alpha`).
                let alpha = if layout.opaque {
                    SurfaceAlpha::Opaque
                } else {
                    SurfaceAlpha::Premultiplied
                };
                renderer.register_external_surface(surface_id, width, height, rgba, alpha)?;
                self.client_buffers.insert(
                    buffer_id,
                    ClientBufferResource::MemfdShm {
                        surface_id,
                        memfd,
                        width,
                        height,
                        stride,
                        layout,
                        y_inverted: false,
                    },
                );
                self.surface_active_buffer.insert(surface_id, buffer_id);
                Ok(())
            }
            ClientBufferBacking::DmaBuf {
                width,
                height,
                fourcc,
                modifier,
                y_inverted,
                planes,
            } => {
                let dmabuf_ctx = self.dmabuf_ctx.as_ref().ok_or_else(|| {
                    anyhow::anyhow!("DMA-BUF transport is not active on this renderer")
                })?;
                let borrowed_fds: Vec<_> = fds.iter().map(AsFd::as_fd).collect();
                let label = format!("seeddesk-renderer client buffer {buffer_id}");
                let texture = dmabuf_ctx.import_dmabuf_texture(
                    &DmaBufImportDesc {
                        label: &label,
                        width,
                        height,
                        fourcc,
                        modifier,
                        planes: &planes,
                        scanout_target: false,
                        y_inverted,
                    },
                    &borrowed_fds,
                )?;
                self.bind_imported_dmabuf(buffer_id, surface_id, texture);
                Ok(())
            }
        }
    }

    fn bind_imported_dmabuf(
        &mut self,
        buffer_id: u64,
        surface_id: SurfaceId,
        texture: ImportedDmaBufTexture,
    ) {
        let renderer = self
            .renderer
            .as_mut()
            .expect("RendererHello completed before binding a client DMA-BUF");
        let alpha = if texture.opaque {
            SurfaceAlpha::Opaque
        } else {
            // Premultiplied unless its colour description says otherwise
            // (`apply_source_alpha`).
            SurfaceAlpha::Premultiplied
        };
        renderer.register_external_gpu_texture(
            surface_id,
            Arc::clone(&texture.texture),
            Arc::clone(&texture.view),
            texture.width,
            texture.height,
            texture.y_inverted,
            alpha,
        );
        let y_inverted = texture.y_inverted;
        // A surface that showed shared memory shows none any more.
        if let Some(uploads) = self.shm_uploads.as_mut() {
            uploads.forget(surface_id);
        }
        self.client_buffers.insert(
            buffer_id,
            ClientBufferResource::DmaBuf {
                surface_id,
                texture,
                y_inverted,
            },
        );
        self.surface_active_buffer.insert(surface_id, buffer_id);
    }

    fn handle_set_output_viewport(
        &mut self,
        output_id: u32,
        origin_x: f32,
        origin_y: f32,
        scale_percent: u16,
    ) {
        if !(origin_x.is_finite()
            && origin_y.is_finite()
            && (MIN_OUTPUT_SCALE_PERCENT..=MAX_OUTPUT_SCALE_PERCENT).contains(&scale_percent))
        {
            tracing::warn!(output_id, "refused an invalid output viewport");
            return;
        }
        let viewport = OutputViewport {
            origin_x,
            origin_y,
            scale_percent,
            explicit: true,
        };
        // Moving the camera changes every drawn node's place, so the frame's
        // own damage tracking redraws exactly this output and no other.
        match self.outputs.get_mut(&output_id) {
            Some(output) => output.viewport = viewport,
            None => {
                self.pending_output_viewports.insert(output_id, viewport);
            }
        }
    }

    fn register_raster_image_inner(
        &mut self,
        resource_id: u64,
        width: u32,
        height: u32,
        size_bytes: u64,
        premultiplied: bool,
        mut fds: Vec<OwnedFd>,
    ) -> Result<()> {
        ensure!(
            resource_id != 0,
            "raster image resource_id must be non-zero"
        );
        ensure!(
            fds.len() == 1,
            "RegisterRasterImage requires exactly 1 FD, got {}",
            fds.len()
        );
        let expected = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|pixels| pixels.checked_mul(4))
            .context("raster image byte size overflow")?;
        ensure!(
            width > 0 && height > 0 && size_bytes == expected,
            "raster image size_bytes {size_bytes} does not match {width}x{height}x4"
        );
        ensure!(
            self.raster_images.contains(&resource_id)
                || self.raster_images.len() < MAX_RASTER_IMAGES,
            "raster image limit reached ({MAX_RASTER_IMAGES})"
        );
        let renderer = self
            .renderer
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("RegisterRasterImage before RendererHello"))?;
        let len = usize::try_from(size_bytes).context("raster image size overflow")?;
        let memfd = SealedMemfd::map_fd(fds.remove(0), len).context("map raster image memfd")?;
        // An unsealed descriptor could shrink under the copy below.
        ensure!(
            memfd.is_size_sealed(),
            "raster image memfd must be sealed against shrinking and growing"
        );
        let result = renderer.register_raster_image(
            ResourceId(resource_id),
            width,
            height,
            &memfd.as_slice()[..len],
            premultiplied,
        );
        match result {
            Ok(()) => {
                self.raster_images.insert(resource_id);
                Ok(())
            }
            Err(err) => {
                // A failed replacement leaves the image unregistered.
                self.raster_images.remove(&resource_id);
                Err(err).context("upload raster image")
            }
        }
    }

    fn handle_release_raster_image(&mut self, resource_id: u64) {
        if self.raster_images.remove(&resource_id) {
            if let Some(renderer) = self.renderer.as_mut() {
                renderer.remove_image(ResourceId(resource_id));
            }
        }
    }

    fn handle_set_frame_surfaces(
        &mut self,
        output_id: u32,
        plane: ScenePlaneKind,
        shell_above_clients: bool,
        surfaces: Vec<CompositedSurfacePlacement>,
    ) {
        let key = (output_id, plane);
        if plane == ScenePlaneKind::Exclusive {
            // The lock screen and credential prompts never show a client.
            if !surfaces.is_empty() {
                tracing::warn!(
                    output_id,
                    count = surfaces.len(),
                    "refused live surfaces for an exclusive plane"
                );
            }
            self.frame_surfaces.remove(&key);
            return;
        }
        if surfaces.is_empty() {
            self.frame_surfaces.remove(&key);
            return;
        }
        self.apply_surface_orientations(&surfaces);
        self.next_frame_surfaces_revision += 1;
        self.frame_surfaces.insert(
            key,
            FrameSurfaces {
                shell_above_clients,
                surfaces,
                revision: self.next_frame_surfaces_revision,
            },
        );
    }

    /// Samples each placed surface's active buffer the way up its placement
    /// says (`y_inverted`), re-registering it only when that changed.
    fn apply_surface_orientations(&mut self, surfaces: &[CompositedSurfacePlacement]) {
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        for placement in surfaces {
            let surface_id = SurfaceId(placement.surface_id);
            if placement.buffer_id == 0
                || self.surface_active_buffer.get(&surface_id) != Some(&placement.buffer_id)
            {
                continue;
            }
            match self.client_buffers.get_mut(&placement.buffer_id) {
                Some(ClientBufferResource::DmaBuf {
                    texture,
                    y_inverted,
                    ..
                }) if *y_inverted != placement.y_inverted => {
                    let alpha = if texture.opaque {
                        SurfaceAlpha::Opaque
                    } else {
                        renderer
                            .external_surface_alpha(surface_id)
                            .unwrap_or(SurfaceAlpha::Premultiplied)
                    };
                    renderer.register_external_gpu_texture(
                        surface_id,
                        Arc::clone(&texture.texture),
                        Arc::clone(&texture.view),
                        texture.width,
                        texture.height,
                        placement.y_inverted,
                        alpha,
                    );
                    *y_inverted = placement.y_inverted;
                }
                Some(ClientBufferResource::UploadedShm { y_inverted, .. })
                    if *y_inverted != placement.y_inverted =>
                {
                    if self.shm_uploads.as_ref().is_some_and(|uploads| {
                        uploads.set_orientation(renderer, surface_id, placement.y_inverted)
                    }) {
                        *y_inverted = placement.y_inverted;
                    }
                }
                Some(ClientBufferResource::MemfdShm {
                    memfd,
                    width,
                    height,
                    stride,
                    layout,
                    y_inverted,
                    ..
                }) if *y_inverted != placement.y_inverted => {
                    let rgba = packed_rows(
                        memfd.as_slice(),
                        *width,
                        *height,
                        *stride,
                        placement.y_inverted,
                        *layout,
                    );
                    let alpha = if layout.opaque {
                        SurfaceAlpha::Opaque
                    } else {
                        renderer
                            .external_surface_alpha(surface_id)
                            .unwrap_or(SurfaceAlpha::Premultiplied)
                    };
                    match renderer
                        .register_external_surface(surface_id, *width, *height, rgba, alpha)
                    {
                        Ok(()) => *y_inverted = placement.y_inverted,
                        Err(err) => tracing::warn!(
                            surface_id = placement.surface_id,
                            error = %format!("{err:#}"),
                            "could not flip a client buffer"
                        ),
                    }
                }
                _ => {}
            }
        }
    }

    fn handle_release_client_buffer(&mut self, buffer_id: u64) {
        if let Some(res) = self.client_buffers.remove(&buffer_id) {
            let sid = res.surface_id();
            if self.surface_active_buffer.get(&sid) == Some(&buffer_id) {
                self.surface_active_buffer.remove(&sid);
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.unregister_external_surface(sid);
                }
                if let Some(uploads) = self.shm_uploads.as_mut() {
                    uploads.forget(sid);
                }
            }
        }
    }

    /// Copies the newest shared-memory pixels of every surface `trees` show
    /// into their textures, ahead of drawing them. Answers whether any
    /// texture got new pixels.
    fn flush_shm_uploads<'a>(
        uploads: Option<&mut ShmUploads>,
        trees: impl IntoIterator<Item = &'a SceneTree>,
    ) -> bool {
        let Some(uploads) = uploads.filter(|uploads| uploads.has_pending()) else {
            return false;
        };
        let mut shown = BTreeSet::new();
        for tree in trees {
            for_each_shown_surface(tree, |surface_id| {
                shown.insert(surface_id);
            });
        }
        uploads.flush(|surface_id| shown.contains(&surface_id))
    }

    fn handle_apply_scene_delta(
        &mut self,
        plane: ScenePlaneKind,
        for_capture: bool,
        ring_slice: RingSlice,
        expected_prev_sequence: Option<u64>,
    ) {
        let batch = match self.decode_batch_from_ring(ring_slice) {
            Ok(batch) => batch,
            Err(err) => {
                tracing::warn!(?plane, for_capture, error = %err, "rejected invalid pipelined SceneRing batch");
                if for_capture {
                    self.poisoned_capture = true;
                } else {
                    self.poisoned_planes.insert(plane);
                }
                return;
            }
        };
        let scene_id = batch.scene_id;
        let starts_with_reset = matches!(batch.deltas.first(), Some(SceneDelta::Reset { .. }));
        if for_capture {
            if self.poisoned_capture && !starts_with_reset {
                tracing::warn!(
                    scene_id = scene_id.0,
                    seq = batch.sequence,
                    "ignoring incremental capture delta while capture stream awaits Reset"
                );
                return;
            }
            let created = !self.capture_streams.contains_key(&scene_id);
            let stream = self
                .capture_streams
                .entry(scene_id)
                .or_insert_with(|| RetainedPlaneScene::new(scene_id));
            match stream.apply_checked(batch, expected_prev_sequence) {
                Ok(_) => {
                    if starts_with_reset {
                        self.poisoned_capture = false;
                    }
                    self.latest_capture_scene = Some(scene_id);
                }
                Err(err) => {
                    tracing::warn!(scene_id = scene_id.0, error = %err, "rejected pipelined capture SceneTree delta batch");
                    if created {
                        self.capture_streams.remove(&scene_id);
                    }
                    self.poisoned_capture = true;
                }
            }
            return;
        }
        if self.poisoned_planes.contains(&plane) && !starts_with_reset {
            tracing::warn!(
                ?plane,
                scene_id = scene_id.0,
                seq = batch.sequence,
                "ignoring incremental delta while plane awaits Reset"
            );
            return;
        }
        let tree_key = (plane, scene_id);
        let created = !self.trees.contains_key(&tree_key);
        let scene = self
            .trees
            .entry(tree_key)
            .or_insert_with(|| RetainedPlaneScene::new(scene_id));
        match scene.apply_checked(batch, expected_prev_sequence) {
            Ok(_) => {
                if starts_with_reset {
                    self.poisoned_planes.remove(&plane);
                }
                self.latest_plane_scene.insert(plane, scene_id);
            }
            Err(err) => {
                tracing::warn!(?plane, scene_id = scene_id.0, error = %err, "rejected pipelined SceneTree delta batch");
                if created {
                    self.trees.remove(&tree_key);
                }
                self.poisoned_planes.insert(plane);
            }
        }
    }

    fn handle_submit_frame(
        &mut self,
        endpoint: &SeqpacketEndpoint,
        seq: u64,
        args: SubmitFrameArgs,
        fds: Vec<OwnedFd>,
    ) -> Result<()> {
        // A frame carries no descriptor: the broker holds client buffers until
        // they are drawn and never hands over a slot KMS still shows.
        if !fds.is_empty() || self.renderer.is_none() {
            return endpoint.send_message(
                seq,
                &rejected_frame_ready(args.output_id, args.swapchain_slot),
                &[],
            );
        }

        let Some((
            out_width,
            out_height,
            color_mode,
            output_transform,
            slot_valid,
            raster_scale,
            (pointer_pos, pointer_vel),
        )) = self.outputs.get(&args.output_id).map(|o| {
            (
                o.width,
                o.height,
                o.color_mode,
                o.output_transform.clone(),
                (args.swapchain_slot as usize) < o.slots.len(),
                o.viewport.scale_percent,
                // The scene draws in output pixels under the viewport
                // camera, so the pointer it reacts to must too.
                o.viewport
                    .pointer_in_output(args.pointer_pos, args.pointer_vel),
            )
        })
        else {
            return endpoint.send_message(
                seq,
                &rejected_frame_ready(args.output_id, args.swapchain_slot),
                &[],
            );
        };

        if !slot_valid {
            return endpoint.send_message(
                seq,
                &rejected_frame_ready(args.output_id, args.swapchain_slot),
                &[],
            );
        }

        let frame_start = clock::measurement();
        let measures_frames =
            self.config.adapt_quality_to_frame_time && self.config.scripted_frame_times.is_none();
        let frame_start_ns = monotonic_ns();
        // The output's previous frame, if the GPU was still drawing it when
        // it was submitted, is timed now by its fences.
        if measures_frames {
            if let Some(output) = self.outputs.get_mut(&args.output_id) {
                output
                    .frame_clock
                    .resolve_pending(frame_timing::fence_state, frame_start_ns);
            }
        }

        // Decodes and applies SceneDeltaBatch to the retained tree for (plane, scene_id); outputs
        // sharing a scene share one tree and skip duplicate seqs.
        // Normal and Exclusive trees are strictly separate map keys and never share nodes, even
        // with identical SceneIds.
        let output_key = (args.output_id, args.plane);
        let decoded_batch = if !args.ring_slice.is_empty() {
            match self.decode_batch_from_ring(args.ring_slice) {
                Ok(batch) => Some(batch),
                Err(err) => {
                    tracing::warn!(output_id = args.output_id, error = %err, "rejected invalid SceneRing batch");
                    return endpoint.send_message(
                        seq,
                        &rejected_frame_ready(args.output_id, args.swapchain_slot),
                        &[],
                    );
                }
            }
        } else {
            None
        };

        let decoded_particles = match (args.plane, args.particles_ring_slice) {
            (ScenePlaneKind::Normal, Some(slice)) if !slice.is_empty() => {
                match self.decode_particles_from_ring(slice) {
                    Ok(particles) => particles,
                    Err(err) => {
                        tracing::warn!(
                            output_id = args.output_id,
                            error = %err,
                            "rejected invalid SceneRing particle slice"
                        );
                        return endpoint.send_message(
                            seq,
                            &rejected_frame_ready(args.output_id, args.swapchain_slot),
                            &[],
                        );
                    }
                }
            }
            _ => Vec::new(),
        };

        let batch_starts_with_reset = decoded_batch
            .as_ref()
            .is_some_and(|batch| matches!(batch.deltas.first(), Some(SceneDelta::Reset { .. })));
        if batch_starts_with_reset {
            self.poisoned_planes.remove(&args.plane);
        } else if self.poisoned_planes.remove(&args.plane) {
            tracing::warn!(
                output_id = args.output_id,
                plane = ?args.plane,
                "rejecting SubmitFrame after pipelined ApplySceneDelta failure; broker must send a fresh Reset"
            );
            return endpoint.send_message(
                seq,
                &rejected_frame_ready(args.output_id, args.swapchain_slot),
                &[],
            );
        }

        let scene_id = match &decoded_batch {
            Some(batch) => batch.scene_id,
            None => self
                .output_scenes
                .get(&output_key)
                .copied()
                .or_else(|| self.latest_plane_scene.get(&args.plane).copied())
                .unwrap_or_else(|| placeholder_scene_id(args.output_id, args.plane)),
        };
        // Once an output plane shows a scene, a batch naming another scene must
        // start with `SceneDelta::Reset`; a plane still showing nothing (its
        // placeholder never received a delta) adopts the producer's scene.
        if let Some(batch) = &decoded_batch {
            let starts_with_reset = matches!(batch.deltas.first(), Some(SceneDelta::Reset { .. }));
            let established = self
                .output_scenes
                .get(&output_key)
                .filter(|current| **current != batch.scene_id)
                .and_then(|current| self.trees.get(&(args.plane, *current)))
                .is_some_and(|current| current.tree.revision() != 0 || !current.tree.is_empty());
            if established && !starts_with_reset {
                tracing::warn!(
                    output_id = args.output_id,
                    scene_id = batch.scene_id.0,
                    "rejected SceneTree delta batch naming another scene without a reset"
                );
                return endpoint.send_message(
                    seq,
                    &rejected_frame_ready(args.output_id, args.swapchain_slot),
                    &[],
                );
            }
        }
        let tree_key = (args.plane, scene_id);
        let created = !self.trees.contains_key(&tree_key);
        let scene = self
            .trees
            .entry(tree_key)
            .or_insert_with(|| RetainedPlaneScene::new(scene_id));
        if let Some(batch) = decoded_batch {
            if let Err(err) = scene.apply(batch) {
                tracing::warn!(output_id = args.output_id, error = %err, "rejected SceneTree delta batch");
                if created {
                    self.trees.remove(&tree_key);
                }
                return endpoint.send_message(
                    seq,
                    &rejected_frame_ready(args.output_id, args.swapchain_slot),
                    &[],
                );
            }
        }
        self.bind_output_scene(output_key, scene_id);

        self.poll_theme_preparation();

        {
            let renderer = self.renderer.as_mut().expect("checked renderer.is_some()");

            renderer.set_color_mode(color_mode);
            renderer.set_output_transform(output_transform);
            renderer.set_scale_percent(raster_scale);
            renderer.set_background(ColorRgba(args.background_rgba));
            renderer.set_accessibility(AccessibilityOverrides {
                high_contrast: args.high_contrast,
                reduce_motion: args.reduce_motion,
                screen_effects_off: args.screen_effects_off,
                protected_wallpaper: false,
            });

            // Activates a finished theme bundle here on vblank before rendering (all
            // shaders/textures at once, no mid-frame compile);
            // Original clears the active bundle on its vblank the same way.
            let mut theme_changed = false;
            if std::mem::take(&mut self.pending_theme_clear) {
                // Blinding inputs alone would leave an authorised overlay
                // installed. Drop its shaders, pictures and module together.
                theme_changed = self.theme_switcher.active_bundle().is_some();
                self.theme_switcher.clear_active(renderer);
                self.active_permissions = ThemeBundlePermissions::default();
            }
            if let Some(ready) = self.ready_theme.take() {
                let refused_name = ready.theme.name.clone();
                self.theme_switcher.stage(ready);
                match self.theme_switcher.commit_on_vblank(renderer, seq) {
                    Ok(Some(receipt)) => {
                        tracing::info!(
                            theme = %receipt.theme_name,
                            generation = receipt.generation,
                            materials = receipt.materials_installed,
                            "theme bundle went live on this vblank"
                        );
                        self.active_permissions = self.requested_permissions;
                        theme_changed = true;
                    }
                    Ok(None) => {}
                    Err(err) => {
                        // Plain log: this error only names a material/picture id ([a-z0-9._-]);
                        // errors quoting theme files go through theme_refusal_text.
                        tracing::warn!(
                            theme = %refused_name,
                            error = %format!("{err:#}"),
                            "staged theme bundle refused on its vblank"
                        );
                        // As for a theme that could not be prepared: another
                        // theme's bundle goes now, on this same vblank.
                        if self
                            .theme_switcher
                            .active_theme_name()
                            .is_some_and(|active| active != refused_name)
                        {
                            self.theme_switcher.clear_active(renderer);
                            self.active_permissions = ThemeBundlePermissions::default();
                            theme_changed = true;
                        }
                    }
                }
            }
            if theme_changed {
                // The new theme's module, if it brings one, starts afresh on
                // every output; the previous one's instances and results go.
                self.theme_module.install(
                    self.theme_switcher
                        .active_bundle()
                        .and_then(|bundle| bundle.module.clone()),
                );
                self.last_theme_decorations = None;
                // Every idle frame and composed tree drew the previous theme's
                // shaders and pictures: this frame draws afresh.
                self.composed_frames.clear();
                for &output_id in self.outputs.keys() {
                    for plane in [ScenePlaneKind::Normal, ScenePlaneKind::Exclusive] {
                        renderer.forget_render_target(output_target_key(output_id, plane));
                    }
                }
            }
        }

        // Decide from this frame before any theme code sees it. Exclusive
        // planes and administrator prompts suppress every theme regardless of
        // origin; open host cards, dialogs, private fields and the On-screen
        // Keyboard suppress only Asset Repository themes, while built-in
        // themes and Original keep drawing.
        let frame_zones = (args.plane == ScenePlaneKind::Normal).then(|| {
            frame_protected_zones(
                self.trees
                    .get(&tree_key)
                    .expect("plane tree initialized above"),
                self.frame_surfaces.get(&output_key),
                self.outputs.get(&args.output_id).map(|o| o.viewport),
                self.theme_module.is_active(),
            )
        });
        let output_rect = RectF::new(0.0, 0.0, out_width as f32, out_height as f32);
        let exclusive_or_auth_output = args.plane == ScenePlaneKind::Exclusive
            || frame_zones
                .as_ref()
                .is_some_and(|zones| zones.shows_authentication_surface(output_rect));
        let exclusive_or_auth = args.plane == ScenePlaneKind::Exclusive
            || frame_zones
                .as_ref()
                .is_some_and(HostProtectedZones::shows_authentication);
        let repository_theme = self
            .theme_switcher
            .active_bundle()
            .is_some_and(|bundle| !matches!(bundle.trust, WasmTrustContext::BuiltInTheme))
            || (self.pending_theme_prepare.is_some() && self.requested_repository_theme);
        let protected_output = exclusive_or_auth_output
            || (repository_theme
                && frame_zones
                    .as_ref()
                    .is_some_and(|zones| zones.shows_protected_surface(output_rect)));
        let private_input_present = args.host_card_shown
            || frame_zones
                .as_ref()
                .is_some_and(HostProtectedZones::shows_private_input);
        let private_input = exclusive_or_auth || (repository_theme && private_input_present);
        if exclusive_or_auth {
            self.pointer_withheld_at = Some(args.pointer_pos);
            self.pointer_withheld_for_all = true;
        } else if private_input_present {
            self.pointer_withheld_at = Some(args.pointer_pos);
        } else if self.pointer_withheld_at != Some(args.pointer_pos) {
            self.pointer_withheld_at = None;
            self.pointer_withheld_for_all = false;
        }
        // Live animation bindings can feed pointer coordinates into shader
        // uniforms independently of the material's own pointer input.
        let has_bundle = self.theme_switcher.active_bundle().is_some();
        let screen_denied = has_bundle && !self.active_permissions.read_screen;
        let pointer_denied = has_bundle && !self.active_permissions.read_pointer;
        let pointer_withheld = self.pointer_withheld_at.is_some()
            && (self.pointer_withheld_for_all || repository_theme);
        let withheld = pointer_withheld || pointer_denied;
        let eval_ctx = FrameEvalContext {
            present_time_ns: args.target_present_ns,
            pointer_pos: if withheld { [0.0; 2] } else { pointer_pos },
            pointer_vel: if withheld { [0.0; 2] } else { pointer_vel },
            reduce_motion: args.reduce_motion,
            ..FrameEvalContext::default()
        };
        if let Some(renderer) = self.renderer.as_mut() {
            let (screen_blind, pointer_blind) =
                material_input_limits(self.theme_switcher.active_bundle(), screen_denied, withheld);
            renderer.set_material_input_limits(&screen_blind, &pointer_blind);
        }

        let retained = self
            .trees
            .get(&tree_key)
            .expect("plane tree initialized above");
        let tree = &retained.tree;
        let renderer = self.renderer.as_mut().expect("checked renderer.is_some()");
        // Each output plane draws under its own render target key: switching
        // outputs never invalidates another output's idle frame, and a
        // `Normal` frame can never be presented on `Exclusive`.
        renderer.set_render_target_key(output_target_key(args.output_id, args.plane));
        if let Some(output) = self.outputs.get(&args.output_id) {
            renderer.set_quality_level(output.frame_clock.level());
        }
        // Leaving the lock screen frees its idle frame and working target at
        // once: the next lock draws afresh rather than holding a full-screen
        // texture per output for the whole unlocked session.
        let previous_plane = self
            .outputs
            .get_mut(&args.output_id)
            .and_then(|output| output.last_plane.replace(args.plane));
        if args.plane == ScenePlaneKind::Normal && previous_plane == Some(ScenePlaneKind::Exclusive)
        {
            renderer
                .forget_render_target(output_target_key(args.output_id, ScenePlaneKind::Exclusive));
            self.composed_frames
                .remove(&(args.output_id, ScenePlaneKind::Exclusive));
        }

        // Theme module ticks off-thread (never on Exclusive); request this frame's tick and
        // composite only the latest finished result clamped to current protected zones/a11y.
        // Never splice a prior module result into a private frame; effects-off disables library
        // effects, custom passes, particles, and cached frames on desktop only.
        if protected_output {
            let protected_wallpaper = args.plane == ScenePlaneKind::Normal
                && !exclusive_or_auth_output
                && !args.screen_effects_off
                && !args.high_contrast
                && !args.host_card_shown
                && *retained
                    .safe_wallpaper
                    .get_or_init(|| only_underlay_backgrounds(tree));
            renderer.set_accessibility(AccessibilityOverrides {
                screen_effects_off: true,
                protected_wallpaper,
                ..renderer.accessibility()
            });
        }
        if self.theme_module.is_active() {
            match args.plane {
                ScenePlaneKind::Exclusive => {
                    self.last_theme_decorations = Some(SandboxTickResult {
                        decorations: Vec::new(),
                        fuel_used: 0,
                        fuel_remaining: 0,
                        stats: SanitizeStats {
                            suppressed_by_exclusive_plane: true,
                            ..SanitizeStats::default()
                        },
                        quarantined: self.theme_module.is_quarantined(),
                    });
                }
                ScenePlaneKind::Normal if protected_output => {
                    self.last_theme_decorations = None;
                }
                ScenePlaneKind::Normal => {
                    let protected = frame_zones.unwrap_or_default();
                    let scale_percent = self
                        .outputs
                        .get(&args.output_id)
                        .map_or(100, |output| output.scale_percent);
                    let accessibility = renderer.accessibility();
                    let viewport_size = [out_width as f32, out_height as f32];
                    let input = SandboxFrameInput {
                        time_ms: args.target_present_ns as f64 / 1_000_000.0,
                        // The runner measures each output's own interval.
                        dt_ms: 0.0,
                        // The runner counts each output's own ticks: how
                        // many messages the broker sent says how busy apps
                        // are.
                        frame_seq: 0,
                        pointer_pos: eval_ctx.pointer_pos,
                        pointer_vel: eval_ctx.pointer_vel,
                        viewport_size,
                        scale_factor: f32::from(scale_percent) / 100.0,
                        accessibility,
                        plane_policy: SandboxPlanePolicy::Normal,
                    };
                    let allowed_layers = self
                        .theme_switcher
                        .active_bundle()
                        .and_then(|bundle| bundle.module.as_ref())
                        .map_or(&[][..], |module| &module.config().allowed_layers[..]);
                    // Takes only a module result finished before this frame (no racing) matching
                    // this output's current size and scale.
                    let finished = self
                        .theme_module
                        .latest(args.output_id)
                        .filter(|finished| {
                            finished.input.viewport_size == viewport_size
                                && finished.input.scale_factor == input.scale_factor
                        })
                        .map(|finished| finished.result);
                    self.theme_module.request(
                        args.output_id,
                        ModuleTickRequest {
                            input,
                            protected: protected.clone(),
                        },
                    );
                    #[cfg(test)]
                    if self.theme_module_ticks_within_frame {
                        self.theme_module.wait_idle();
                    }
                    self.last_theme_decorations = finished.map(|mut tick| {
                        let (decorations, stats) = sanitize_decorations(
                            std::mem::take(&mut tick.decorations),
                            allowed_layers,
                            &protected,
                            accessibility,
                            SandboxPlanePolicy::Normal,
                            viewport_size,
                        );
                        tick.decorations = decorations;
                        tick.stats.absorb(stats);
                        tick
                    });
                }
            }
        } else {
            self.last_theme_decorations = None;
        }

        // Composites live surfaces, decorations, and viewport camera onto a copy of the retained
        // tree so unmapped surfaces/dropped decorations vanish automatically
        // (never on Exclusive); undecorated compositions are cached while inputs stay unchanged.
        let camera = self
            .outputs
            .get(&args.output_id)
            .and_then(|output| output.viewport.camera());
        let surfaces = match args.plane {
            ScenePlaneKind::Normal => self.frame_surfaces.get(&output_key),
            ScenePlaneKind::Exclusive => None,
        };
        let decorations = match (args.plane, self.last_theme_decorations.as_ref()) {
            (ScenePlaneKind::Normal, Some(tick)) if !tick.decorations.is_empty() => {
                Some(tick.decorations.as_slice())
            }
            _ => None,
        };
        let drew_theme_decorations = decorations.is_some();
        let has_particles = !decoded_particles.is_empty();
        let strip_placeholder_particles =
            args.plane == ScenePlaneKind::Normal && has_placeholder_particles(tree);
        let hide_desktop_art = private_input
            && args.plane == ScenePlaneKind::Normal
            && *retained
                .has_decorations
                .get_or_init(|| has_desktop_decorations(tree));
        if !hide_desktop_art
            && !has_particles
            && !strip_placeholder_particles
            && decorations.is_none()
            && surfaces.is_none()
            && camera.is_none()
        {
            self.composed_frames.remove(&output_key);
        } else {
            let surfaces_revision = surfaces.map(|surfaces| surfaces.revision);
            // A frame holding decorations or broker-simulated particles is never reused,
            // nor is any frame composed with them: decorations or particles that stopped
            // must be gone from the very next frame.
            let reusable = decorations.is_none()
                && !has_particles
                && self.composed_frames.get(&output_key).is_some_and(|cached| {
                    !cached.decorated
                        && !cached.has_particles
                        && cached.stripped_particles == strip_placeholder_particles
                        && cached.private_input == hide_desktop_art
                        && cached.tree_key == tree_key
                        && cached.tree_revision == tree.revision()
                        && cached.surfaces_revision == surfaces_revision
                        && cached.camera == camera
                });
            if !reusable {
                let mut composed = tree.clone();
                if hide_desktop_art {
                    if let Err(reason) = withdraw_desktop_decorations(&mut composed) {
                        tracing::warn!(%reason, "rejecting a frame with stale desktop decorations");
                        self.composed_frames.remove(&output_key);
                        return endpoint.send_message(
                            seq,
                            &rejected_frame_ready(args.output_id, args.swapchain_slot),
                            &[],
                        );
                    }
                }
                if has_particles || strip_placeholder_particles {
                    let particle_scale = if camera.is_some() {
                        f32::from(raster_scale) / 100.0
                    } else {
                        1.0
                    };
                    if let Err(reason) =
                        splice_frame_particles(&mut composed, &decoded_particles, particle_scale)
                    {
                        tracing::warn!(%reason, "rejecting a frame its particles do not fit");
                        self.composed_frames.remove(&output_key);
                        return endpoint.send_message(
                            seq,
                            &rejected_frame_ready(args.output_id, args.swapchain_slot),
                            &[],
                        );
                    }
                }
                if let Some(surfaces) = surfaces {
                    if let Err(reason) = splice_frame_surfaces(&mut composed, surfaces) {
                        // Scanning out the desktop without its windows would
                        // look like every application vanished; the broker
                        // keeps its previous frame instead.
                        if !std::mem::replace(&mut self.frame_surfaces_refused, true) {
                            tracing::warn!(%reason, "rejecting a frame its live surfaces do not fit");
                        }
                        self.composed_frames.remove(&output_key);
                        return endpoint.send_message(
                            seq,
                            &rejected_frame_ready(args.output_id, args.swapchain_slot),
                            &[],
                        );
                    }
                    self.frame_surfaces_refused = false;
                }
                // Viewport camera maps logical desktop and surfaces into output pixels;
                // theme decorations are already in output pixels (viewport/pointer/protected
                // zones), so they wrap outside the camera.
                if let Some(camera) = camera {
                    if let Err(reason) = apply_viewport_camera(&mut composed, camera) {
                        tracing::warn!(%reason, "drawing without the output's viewport");
                    }
                }
                if let Some(decorations) = decorations {
                    match compose_theme_decorations_into(&mut composed, decorations) {
                        Ok(()) => self.theme_decorations_refused = false,
                        Err(reason) => {
                            // Said once while it lasts, not on every frame.
                            if !std::mem::replace(&mut self.theme_decorations_refused, true) {
                                tracing::warn!(%reason, "drawing without the theme's decorations");
                            }
                        }
                    }
                }
                self.composed_frames.insert(
                    output_key,
                    ComposedFrame {
                        tree_key,
                        tree_revision: tree.revision(),
                        surfaces_revision,
                        camera,
                        private_input: hide_desktop_art,
                        decorated: decorations.is_some(),
                        has_particles,
                        stripped_particles: strip_placeholder_particles,
                        tree: composed,
                    },
                );
            }
        }
        let tree = self
            .composed_frames
            .get(&output_key)
            .map_or(tree, |composed| &composed.tree);
        apply_source_alpha(
            renderer,
            tree,
            &self.source_colors,
            &self.surface_active_buffer,
            &self.client_buffers,
        );
        let uploaded_pixels = Self::flush_shm_uploads(self.shm_uploads.as_mut(), [tree]);

        // Whether anything beyond the planned scene keeps this display
        // drawing. While it does, every frame is presented, changed or not.
        let keeps_drawing = uploaded_pixels
            || drew_theme_decorations
            || has_particles
            || self.pending_theme_prepare.is_some()
            || self.ready_theme.is_some()
            || self.pending_theme_clear
            || self.theme_switcher.has_staged()
            || (!protected_output
                && self.theme_module.is_active()
                && theme_module_draws(self.theme_module.is_quarantined(), &args));

        let output = self
            .outputs
            .get_mut(&args.output_id)
            .expect("output presence verified above");
        // The slot this answer names: the one drawn into, unless the slot on
        // screen holds the frame already.
        let mut answered_slot = args.swapchain_slot;
        let slot_idx = args.swapchain_slot as usize;
        let slot_plane_mismatch =
            output.slot_planes.get(slot_idx).copied().flatten() != Some(args.plane);

        let mut gpu_timed = false;
        let mut submitted_ns = 0;
        let (
            reused_idle_frame,
            desktop_has_active_animations,
            damage_rects,
            pass_timings,
            render_done_fd,
        ) = match &mut output.slots[slot_idx] {
            SwapchainSlot::MemfdShm { memfd, stride } => {
                let rendered =
                    match renderer.render_scene_shared(tree, &eval_ctx, [out_width, out_height]) {
                        Ok(frame) => frame,
                        Err(err) => {
                            tracing::warn!(
                                output_id = args.output_id,
                                error = %err,
                                "render_scene failed"
                            );
                            return endpoint.send_message(
                                seq,
                                &rejected_frame_ready(args.output_id, args.swapchain_slot),
                                &[],
                            );
                        }
                    };
                let must_write_slot = !rendered.reused_idle_frame
                    || output.last_written_slot != Some(args.swapchain_slot)
                    || slot_plane_mismatch;
                if must_write_slot {
                    write_rgba8_strided(
                        memfd.as_mut_slice(),
                        *stride,
                        out_width,
                        out_height,
                        &rendered.pixels,
                    )?;
                    output.last_written_slot = Some(args.swapchain_slot);
                    output.slot_planes[slot_idx] = Some(args.plane);
                }
                (
                    rendered.reused_idle_frame,
                    rendered.has_active_animations,
                    rendered.damage,
                    rendered.timings,
                    None,
                )
            }
            gpu_slot => {
                let planned = renderer.plan_gpu_frame(tree, &eval_ctx, [out_width, out_height]);
                // Skip presenting only when !keeps_drawing and the broker-confirmed shown_slot
                // already holds this exact DrawingId
                // (broker clears shown_slot after its own frames, modesets, or session switches).
                let shown = args.shown_slot.filter(|&shown| {
                    !keeps_drawing
                        && planned.unchanged_drawing().is_some_and(|drawing| {
                            output.slot_drawings.get(shown as usize) == Some(&Some(drawing))
                        })
                });
                if let Some(shown) = shown {
                    answered_slot = shown;
                    if let Some(dmabuf_ctx) = self.dmabuf_ctx.as_mut() {
                        dmabuf_ctx.reap_completed_semaphores();
                    }
                    (true, false, Vec::new(), FramePassTimings::default(), None)
                } else {
                    let client_dmabuf_images = collect_client_dmabuf_images(
                        tree,
                        &self.surface_active_buffer,
                        &self.client_buffers,
                    );
                    gpu_timed = measures_frames;
                    output.slot_drawings[slot_idx] = None;
                    let (gpu_frame, sync_fd, submitted) = match gpu_slot.present(
                        self.dmabuf_ctx.as_mut(),
                        &client_dmabuf_images,
                        |encoder, target_view, target_format| {
                            renderer.render_planned_to_gpu_target(
                                planned,
                                target_view,
                                target_format,
                                encoder,
                            )
                        },
                    ) {
                        Ok(result) => result,
                        Err(err) => {
                            // Whatever was planned as drawn may never have
                            // reached the GPU: the next frame draws afresh.
                            renderer.invalidate_render_target(output_target_key(
                                args.output_id,
                                args.plane,
                            ));
                            tracing::warn!(
                                output_id = args.output_id,
                                error = %err,
                                "zero-copy DMA-BUF present failed"
                            );
                            return endpoint.send_message(
                                seq,
                                &rejected_frame_ready(args.output_id, args.swapchain_slot),
                                &[],
                            );
                        }
                    };
                    submitted_ns = submitted;
                    output.last_written_slot = Some(args.swapchain_slot);
                    output.slot_planes[slot_idx] = Some(args.plane);
                    output.slot_drawings[slot_idx] = Some(gpu_frame.drawing);
                    (
                        gpu_frame.reused_idle_frame,
                        gpu_frame.has_active_animations,
                        gpu_frame.damage,
                        gpu_frame.timings,
                        sync_fd,
                    )
                }
            }
        };

        // Pending themes (if broker lacks frame wake) and active modules keep animating unless on
        // Exclusive/a11y/effects-off/quarantined.
        // If a newly quarantined module's decorations were still drawn on this frame, request one
        // more frame so the next frame clears them.
        let theme_module_quarantined = self.theme_module.is_quarantined();
        let theme_module_animating = self.theme_module.is_active()
            && !protected_output
            && ((drew_theme_decorations && theme_module_quarantined)
                || theme_module_draws(theme_module_quarantined, &args));
        let has_active_animations = desktop_has_active_animations
            || (self.pending_theme_prepare.is_some() && !self.frame_wake_handed_over)
            || theme_module_animating;

        let mut timings = convert_timings(pass_timings);
        // A drawn frame the GPU draws after this point is timed when its
        // render-done fence can say how long it took.
        let mut gpu_frame = None;
        if !reused_idle_frame {
            let elapsed_us =
                u64::try_from(clock::measured_since(frame_start).as_micros()).unwrap_or(u64::MAX);
            timings.total_us = timings.total_us.max(elapsed_us);
            if self.config.adapt_quality_to_frame_time {
                let frame_clock = &mut self
                    .outputs
                    .get_mut(&args.output_id)
                    .expect("output presence verified above")
                    .frame_clock;
                if let Some(script) = &self.config.scripted_frame_times {
                    if let Some(duration_us) = script.next() {
                        frame_clock.record(duration_us);
                    }
                } else if gpu_timed && render_done_fd.is_some() {
                    gpu_frame = Some(timings.total_us);
                } else {
                    frame_clock.record(timings.total_us);
                }
            }
        }

        // Frames the GPU has finished since, whether or not this one drew.
        if let Some(output) = self.outputs.get_mut(&args.output_id) {
            timings.completed_gpu = output.frame_clock.take_completed_gpu();
        }

        let status = if reused_idle_frame {
            FrameStatus::ReusedIdle
        } else {
            FrameStatus::Rendered
        };
        let damage: Vec<DamageRectF> = damage_rects
            .into_iter()
            .map(|r| DamageRectF {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
            })
            .collect();
        let theme_settled = args.plane == ScenePlaneKind::Normal
            && self.pending_theme_prepare.is_none()
            && self.ready_theme.is_none()
            && !self.pending_theme_clear
            && !self.theme_switcher.has_staged();
        let reply = RendererMessage::FrameReady {
            output_id: args.output_id,
            swapchain_slot: answered_slot,
            status,
            damage,
            has_render_done_fence: render_done_fd.is_some(),
            has_active_animations,
            reused_idle_frame,
            timings,
            theme_settled,
        };
        let Some(done_fd) = render_done_fd else {
            return endpoint.send_message(seq, &reply, &[]);
        };
        endpoint.send_message(seq, &reply, &[done_fd.as_fd()])?;
        if let Some(cpu_us) = gpu_frame {
            if let Some(output) = self.outputs.get_mut(&args.output_id) {
                output.frame_clock.defer_gpu_frame(
                    PendingGpuFrame {
                        start_ns: frame_start_ns,
                        cpu_us,
                        submitted_ns,
                        done: done_fd,
                    },
                    frame_timing::fence_state,
                    monotonic_ns(),
                );
            }
        }
        Ok(())
    }

    fn handle_submit_capture(
        &mut self,
        endpoint: &SeqpacketEndpoint,
        seq: u64,
        args: CaptureArgs,
        fds: Vec<OwnedFd>,
    ) -> Result<()> {
        let output_id = args.output_id;
        let outcome = self.capture_canonical_sdr(args, fds);
        let reply = match outcome {
            Ok(bytes_written) => RendererMessage::CaptureReady {
                output_id,
                ok: true,
                bytes_written,
                error: None,
            },
            Err(err) => RendererMessage::CaptureReady {
                output_id,
                ok: false,
                bytes_written: 0,
                error: Some(format!("{err:#}")),
            },
        };
        endpoint.send_message(seq, &reply, &[])
    }

    /// Renders canonical SDR sRGB (`Normal` plane only, strictly omitting
    /// `ScenePlaneKind::Exclusive`, output LUTs, 3x3 color matrices, magnification, and
    /// full-screen post-processing). When `args.composite_desktop` is true (minor >= 12),
    /// composites live `Normal` surfaces, output viewport/scale, desktop theme materials/accents,
    /// backdrop blurs, and sanitized theme decorations under the same privacy rules as live
    /// presentation; otherwise preserves the legacy stripped capture for older callers.
    fn capture_canonical_sdr(&mut self, args: CaptureArgs, mut fds: Vec<OwnedFd>) -> Result<u64> {
        ensure!(
            fds.len() == 1,
            "SubmitCapture requires exactly 1 target MemfdShm FD, got {}",
            fds.len()
        );
        let target_fd = fds.remove(0);
        let target_len = usize::try_from(args.output_size_bytes)
            .context("capture output_size_bytes overflow")?;
        let mut target_memfd =
            SealedMemfd::map_fd(target_fd, target_len).context("map SubmitCapture target memfd")?;

        // Strictly isolate captures from Exclusive; supports dedicated per-output
        // capture_retained_scene deltas,
        // one-off capture overlays without mutating Normal, and RingSlice::EMPTY fallback to
        // capture tree or live Normal.
        let capture_tree = if !args.ring_slice.is_empty() {
            let batch = self.decode_batch_from_ring(args.ring_slice)?;
            let starts_with_reset = matches!(batch.deltas.first(), Some(SceneDelta::Reset { .. }));
            let has_capture_tree = self.capture_trees.contains_key(&args.output_id);
            let normal_matches_scene = self
                .scene_tree(args.output_id, ScenePlaneKind::Normal)
                .is_some_and(|normal| normal.scene_id() == batch.scene_id);

            if starts_with_reset || has_capture_tree || !normal_matches_scene {
                let entry = self
                    .capture_trees
                    .entry(args.output_id)
                    .or_insert_with(|| SceneTree::new(batch.scene_id));
                if entry.revision() == 0 && entry.is_empty() && entry.scene_id() != batch.scene_id {
                    *entry = SceneTree::new(batch.scene_id);
                }
                entry
                    .apply_batch(batch)
                    .context("apply capture SceneDeltaBatch")?;
                entry.clone()
            } else {
                let mut cloned_normal = self
                    .scene_tree(args.output_id, ScenePlaneKind::Normal)
                    .cloned()
                    .unwrap_or_else(|| SceneTree::new(batch.scene_id));
                apply_producer_batch(&mut cloned_normal, batch)
                    .context("apply capture overlay SceneDeltaBatch")?;
                cloned_normal
            }
        } else if self.poisoned_capture {
            self.poisoned_capture = false;
            bail!(
                "capture retained scene stream requires a full Reset after pipelined delta failure"
            );
        } else if let Some(dedicated) = self.capture_trees.get(&args.output_id) {
            dedicated.clone()
        } else if let Some(stream) = self
            .latest_capture_scene
            .and_then(|id| self.capture_streams.get(&id))
        {
            stream.tree.clone()
        } else {
            self.scene_tree(args.output_id, ScenePlaneKind::Normal)
                .cloned()
                .unwrap_or_else(|| SceneTree::new(SceneId(u64::from(args.output_id))))
        };

        let (
            composed_tree,
            eval_ctx,
            capture_accessibility,
            raster_scale,
            material_limits,
            capture_quality,
        ) = if args.composite_desktop {
            let viewport = self
                .outputs
                .get(&args.output_id)
                .map(|output| output.viewport)
                .or_else(|| self.pending_output_viewports.get(&args.output_id).copied());
            let raster_scale = viewport.map_or(100, |vp| vp.scale_percent);
            let (pointer_pos, _) = viewport.map_or((args.pointer_pos, [0.0; 2]), |vp| {
                vp.pointer_in_output(args.pointer_pos, [0.0; 2])
            });
            let surfaces = self
                .frame_surfaces
                .get(&(args.output_id, ScenePlaneKind::Normal));
            let output_rect = RectF::new(0.0, 0.0, args.width as f32, args.height as f32);
            let capture_zones = protected_zones_for_tree(
                &capture_tree,
                surfaces,
                viewport,
                self.theme_module.is_active(),
            );
            // Credential prompts are stripped from `capture_retained_scene`, so consult the live
            // `Normal` tree too when deciding whether administrator authentication is active.
            let normal_auth = self
                .scene_tree(args.output_id, ScenePlaneKind::Normal)
                .is_some_and(|normal| {
                    HostProtectedZones::private_input_from_scene_tree(normal).shows_authentication()
                });
            let exclusive_or_auth = normal_auth || capture_zones.shows_authentication();
            let repository_theme = self
                .theme_switcher
                .active_bundle()
                .is_some_and(|bundle| !matches!(bundle.trust, WasmTrustContext::BuiltInTheme))
                || (self.pending_theme_prepare.is_some() && self.requested_repository_theme);
            let protected_output = exclusive_or_auth
                || (repository_theme && capture_zones.shows_protected_surface(output_rect));
            let private_input_present = args.host_card_shown || capture_zones.shows_private_input();
            let private_input = exclusive_or_auth || (repository_theme && private_input_present);
            let has_bundle = self.theme_switcher.active_bundle().is_some();
            let screen_denied = has_bundle && !self.active_permissions.read_screen;
            let pointer_denied = has_bundle && !self.active_permissions.read_pointer;
            let pointer_withheld = private_input
                || (self.pointer_withheld_at.is_some()
                    && (self.pointer_withheld_for_all || repository_theme));
            let withheld = pointer_withheld || pointer_denied;

            let eval_ctx = FrameEvalContext {
                present_time_ns: args.target_present_ns,
                pointer_pos: if withheld { [0.0; 2] } else { pointer_pos },
                pointer_vel: [0.0; 2],
                reduce_motion: args.reduce_motion,
                ..FrameEvalContext::default()
            };
            let mut accessibility = AccessibilityOverrides {
                high_contrast: args.high_contrast,
                reduce_motion: args.reduce_motion,
                screen_effects_off: args.screen_effects_off,
                protected_wallpaper: false,
            };
            if protected_output {
                let protected_wallpaper = !exclusive_or_auth
                    && !args.screen_effects_off
                    && !args.high_contrast
                    && !args.host_card_shown
                    && only_underlay_backgrounds(&capture_tree);
                accessibility.screen_effects_off = true;
                accessibility.protected_wallpaper = protected_wallpaper;
            }
            let limits =
                material_input_limits(self.theme_switcher.active_bundle(), screen_denied, withheld);

            let mut composed = capture_tree;
            if private_input && has_desktop_decorations(&composed) {
                withdraw_desktop_decorations(&mut composed)
                    .map_err(|reason| anyhow::anyhow!(reason))?;
            }
            if let Some(surfaces) = surfaces {
                splice_frame_surfaces(&mut composed, surfaces)
                    .map_err(|reason| anyhow::anyhow!(reason))?;
            }
            if let Some(camera) = viewport.and_then(OutputViewport::camera) {
                apply_viewport_camera(&mut composed, camera)
                    .map_err(|reason| anyhow::anyhow!(reason))?;
            }
            if !protected_output && self.theme_module.is_active() {
                let viewport_size = [args.width as f32, args.height as f32];
                let scale_factor = f32::from(raster_scale) / 100.0;
                let allowed_layers = self
                    .theme_switcher
                    .active_bundle()
                    .and_then(|bundle| bundle.module.as_ref())
                    .map_or(&[][..], |module| &module.config().allowed_layers[..]);
                if let Some(finished) =
                    self.theme_module.latest(args.output_id).filter(|finished| {
                        finished.input.viewport_size == viewport_size
                            && finished.input.scale_factor == scale_factor
                    })
                {
                    let (decorations, _) = sanitize_decorations(
                        finished.result.decorations,
                        allowed_layers,
                        &capture_zones,
                        accessibility,
                        SandboxPlanePolicy::Normal,
                        viewport_size,
                    );
                    if !decorations.is_empty() {
                        if let Err(reason) =
                            compose_theme_decorations_into(&mut composed, &decorations)
                        {
                            tracing::warn!(%reason, "capturing without the theme's decorations");
                        }
                    }
                }
            }
            let quality = self
                .outputs
                .get(&args.output_id)
                .map(|output| output.frame_clock.level());
            (
                composed,
                eval_ctx,
                accessibility,
                raster_scale,
                Some(limits),
                quality,
            )
        } else {
            (
                capture_tree,
                FrameEvalContext::default(),
                AccessibilityOverrides {
                    high_contrast: false,
                    reduce_motion: false,
                    screen_effects_off: true,
                    protected_wallpaper: false,
                },
                100,
                None,
                None,
            )
        };

        let renderer = self
            .renderer
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("SubmitCapture before RendererHello"))?;
        Self::flush_shm_uploads(self.shm_uploads.as_mut(), [&composed_tree]);

        let prev_color_mode = renderer.color_mode();
        let prev_transform = renderer.output_transform().clone();
        let prev_accessibility = renderer.accessibility();
        let prev_background = renderer.background();
        let prev_quality = renderer.quality_ladder().level();

        // Force canonical SDR sRGB before output LUT.
        renderer.set_color_mode(ColorSpaceMode::EncodedSrgb);
        renderer.set_output_transform(OutputColorTransform::default());
        renderer.set_background(ColorRgba(args.background_rgba));
        renderer.set_accessibility(capture_accessibility);
        if let Some((screen_blind, pointer_blind)) = &material_limits {
            renderer.set_material_input_limits(screen_blind, pointer_blind);
        }
        if let Some(level) = capture_quality {
            renderer.set_quality_level(level);
        }
        apply_source_alpha(
            renderer,
            &composed_tree,
            &self.source_colors,
            &self.surface_active_buffer,
            &self.client_buffers,
        );

        // Captures draw under their own render target key, so they neither
        // reuse an output's idle frame nor disturb one.
        let previous_key = renderer.render_target_key();
        let previous_scale = renderer.scale_percent();
        renderer.set_render_target_key(CAPTURE_TARGET_KEY);
        renderer.set_scale_percent(raster_scale);

        let client_dmabuf_images = collect_client_dmabuf_images(
            &composed_tree,
            &self.surface_active_buffer,
            &self.client_buffers,
        );
        let render_result: Result<()> = if let Some(dmabuf_ctx) = self
            .dmabuf_ctx
            .as_mut()
            .filter(|_| !client_dmabuf_images.is_empty())
        {
            let planned =
                renderer.plan_gpu_frame(&composed_tree, &eval_ctx, [args.width, args.height]);
            dmabuf_ctx
                .capture_with_dmabuf_clients(
                    args.width,
                    args.height,
                    &client_dmabuf_images,
                    target_memfd.as_mut_slice(),
                    args.output_stride,
                    |encoder, target_view, target_format| {
                        renderer
                            .render_planned_to_gpu_target(
                                planned,
                                target_view,
                                target_format,
                                encoder,
                            )
                            .map(|_| ())
                    },
                )
                .context("render canonical SDR capture with DMA-BUF clients")
        } else {
            renderer
                .render_scene_shared(&composed_tree, &eval_ctx, [args.width, args.height])
                .context("render canonical SDR capture")
                .and_then(|frame| {
                    write_rgba8_strided(
                        target_memfd.as_mut_slice(),
                        args.output_stride,
                        args.width,
                        args.height,
                        &frame.pixels,
                    )
                })
        };

        // A capture is never reused: keep nothing of it.
        renderer.forget_render_target(CAPTURE_TARGET_KEY);
        renderer.set_render_target_key(previous_key);
        renderer.set_scale_percent(previous_scale);

        // Always restore live presentation state and prevent capture pixels from masquerading
        // as an idle swapchain frame on the next SubmitFrame.
        renderer.set_color_mode(prev_color_mode);
        renderer.set_output_transform(prev_transform);
        renderer.set_accessibility(prev_accessibility);
        renderer.set_background(prev_background);
        renderer.set_quality_level(prev_quality);

        render_result?;
        Ok(u64::from(args.output_stride) * u64::from(args.height))
    }

    fn decode_batch_from_ring(&self, slice: RingSlice) -> Result<seeddesk_scene::SceneDeltaBatch> {
        let ring = self
            .ring
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("SceneRing memfd is not attached"))?;
        let bytes = slice.slice_from(ring.as_slice())?;
        decode_batch(bytes, &SceneBudget::default())
            .context("decode SceneDeltaBatch from SceneRing")
    }

    fn decode_particles_from_ring(&self, slice: RingSlice) -> Result<Vec<FrameParticle>> {
        let ring = self
            .ring
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("SceneRing memfd is not attached"))?;
        let bytes = slice.slice_from(ring.as_slice())?;
        decode_frame_particles(bytes).context("decode FrameParticles from SceneRing")
    }

    fn decode_luts_from_ring(
        &self,
        lut_slice: Option<RingSlice>,
    ) -> Result<Option<[TransferLut; 3]>> {
        let Some(slice) = lut_slice else {
            return Ok(None);
        };
        if slice.is_empty() {
            return Ok(None);
        }
        let ring = self
            .ring
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("SceneRing memfd is not attached for LUT slice"))?;
        let bytes = slice.slice_from(ring.as_slice())?;
        let [r, g, b] = decode_transfer_luts_blob(bytes)?;
        Ok(Some([
            TransferLut::new(r)?,
            TransferLut::new(g)?,
            TransferLut::new(b)?,
        ]))
    }
}

/// Reads every client buffer `tree` shows with the alpha its format and colour
/// description require: formats without an alpha channel stay
/// [`SurfaceAlpha::Opaque`]; formats with alpha take the node's colour
/// description, or premultiplied, the Wayland convention, when the node names
/// none or one this daemon does not hold.
fn apply_source_alpha(
    renderer: &mut SceneRenderer,
    tree: &SceneTree,
    source_colors: &BTreeMap<u64, SourceColorDescState>,
    surface_active_buffer: &BTreeMap<SurfaceId, u64>,
    client_buffers: &BTreeMap<u64, ClientBufferResource>,
) {
    if client_buffers.is_empty() {
        return;
    }
    for node in tree.nodes().values() {
        let NodeKind::ExternalSurface {
            surface_id,
            color_description_id,
            ..
        } = &node.kind
        else {
            continue;
        };
        let Some(active) = surface_active_buffer
            .get(surface_id)
            .and_then(|buffer_id| client_buffers.get(buffer_id))
        else {
            continue;
        };
        let alpha = if active.is_opaque() {
            SurfaceAlpha::Opaque
        } else {
            let premultiplied = color_description_id
                .and_then(|id| source_colors.get(&id))
                .is_none_or(|description| description.premultiplied);
            if premultiplied {
                SurfaceAlpha::Premultiplied
            } else {
                SurfaceAlpha::Straight
            }
        };
        renderer.set_external_surface_alpha(*surface_id, alpha);
    }
}

struct InitializedRenderer {
    renderer: SceneRenderer,
    dmabuf_ctx: Option<VulkanDmaBufContext>,
    transport: TransportKind,
    device_identity: String,
    fp16_linear_verified: bool,
    importable_formats: Vec<DrmFormatModifier>,
    host_memory: Option<HostMemoryImporter>,
    /// wgpu shader facts from the DMA-BUF context's Vulkan device, captured before the DMA-BUF
    /// context may be dropped while renderer keeps the device.
    shared_device_shader_facts: Option<VulkanShaderFacts>,
}

/// Collects the deduplicated `vk::Image` handles of all active client DMA-BUF
/// buffers referenced by `tree` on this frame, so `present_to_dmabuf_slot`
/// brackets them with `VK_QUEUE_FAMILY_FOREIGN_EXT` acquire/release barriers.
fn collect_client_dmabuf_images(
    tree: &SceneTree,
    surface_active_buffer: &BTreeMap<SurfaceId, u64>,
    client_buffers: &BTreeMap<u64, ClientBufferResource>,
) -> Vec<vk::Image> {
    let mut seen_images: BTreeSet<u64> = BTreeSet::new();
    let mut images = Vec::new();
    let mut push_buffer = |buffer_id: u64| {
        if let Some(ClientBufferResource::DmaBuf { texture, .. }) = client_buffers.get(&buffer_id) {
            if seen_images.insert(texture.raw_image.as_raw()) {
                images.push(texture.raw_image);
            }
        }
    };
    for_each_shown_surface(tree, |sid| {
        if let Some(&buffer_id) = surface_active_buffer.get(&sid) {
            push_buffer(buffer_id);
        }
    });
    images
}

fn for_each_shown_surface(tree: &SceneTree, mut push_surface: impl FnMut(SurfaceId)) {
    for node in tree.nodes().values() {
        match &node.kind {
            NodeKind::ExternalSurface { surface_id, .. } => push_surface(*surface_id),
            NodeKind::MaterialPass { inputs, .. } => {
                for input in inputs {
                    if let MaterialInput::Surface(sid) = input {
                        push_surface(*sid);
                    }
                }
            }
            NodeKind::Mesh3D { material, .. } => {
                if let Some(res_id) = material.albedo_texture {
                    push_surface(SurfaceId(res_id.0));
                }
            }
            _ => {}
        }
    }
}

struct SubmitFrameArgs {
    output_id: u32,
    target_present_ns: u64,
    swapchain_slot: u32,
    plane: ScenePlaneKind,
    ring_slice: RingSlice,
    background_rgba: [f32; 4],
    pointer_pos: [f32; 2],
    pointer_vel: [f32; 2],
    reduce_motion: bool,
    high_contrast: bool,
    screen_effects_off: bool,
    host_card_shown: bool,
    shown_slot: Option<u32>,
    particles_ring_slice: Option<RingSlice>,
}

struct CaptureArgs {
    output_id: u32,
    width: u32,
    height: u32,
    ring_slice: RingSlice,
    background_rgba: [f32; 4],
    output_stride: u32,
    output_size_bytes: u64,
    target_present_ns: u64,
    pointer_pos: [f32; 2],
    reduce_motion: bool,
    high_contrast: bool,
    screen_effects_off: bool,
    host_card_shown: bool,
    composite_desktop: bool,
}

fn theme_module_draws(quarantined: bool, args: &SubmitFrameArgs) -> bool {
    !args.high_contrast && !args.reduce_motion && !args.screen_effects_off && !quarantined
}

/// The root a frame's theme decorations are composed under. Sandbox nodes take
/// ids from [`seeddesk_render::sandbox::SANDBOX_NODE_ID_BASE`] up to
/// `i64::MAX`, so this one can never be a decoration's.
const THEME_COMPOSITE_ROOT_ID: NodeId = NodeId(u64::MAX);

/// Composites sanitized decorations around desktop root (Background behind, Chrome/Foreground in
/// front) in viewport coordinates;
/// refuses decorations on NodeId collision or budget overflow rather than dropping host nodes. Prod
/// calls compose_theme_decorations_into.
#[cfg(test)]
fn compose_theme_decorations(
    tree: &SceneTree,
    decorations: &[EmittedDecoration],
) -> Result<Option<SceneTree>, String> {
    if decorations.is_empty() {
        return Ok(None);
    }
    let mut composed = tree.clone();
    compose_theme_decorations_into(&mut composed, decorations)?;
    Ok(Some(composed))
}

/// Control what a bundle may read independently of whether its passes
/// are shown. Private input on any display overrides every pointer grant.
fn material_input_limits(
    bundle: Option<&PreparedThemeBundle>,
    screen_denied: bool,
    withheld: bool,
) -> (BTreeSet<ShaderId>, BTreeSet<ShaderId>) {
    let Some(bundle) = bundle else {
        return (BTreeSet::new(), BTreeSet::new());
    };
    let mut screen_blind = BTreeSet::new();
    let mut pointer_blind = BTreeSet::new();
    for material in &bundle.materials {
        if screen_denied && material.role == BundleMaterialRole::ScreenPost {
            screen_blind.insert(material.shader_id);
        }
        if withheld {
            pointer_blind.insert(material.shader_id);
        }
    }
    (screen_blind, pointer_blind)
}

/// Protected zones in output pixels for chrome/foreground decorations: host text/controls plus live
/// surfaces above desktop background
/// (windows, popups, Mutator cards, panels, overlays, drag icon; wallpaper inlays stay open),
/// mapped via viewport.
fn frame_protected_zones(
    scene: &RetainedPlaneScene,
    surfaces: Option<&FrameSurfaces>,
    viewport: Option<OutputViewport>,
    has_module: bool,
) -> HostProtectedZones {
    let zones = if has_module {
        HostProtectedZones::from_scene_tree(&scene.tree)
    } else {
        scene
            .private_input
            .get_or_init(|| HostProtectedZones::private_input_from_scene_tree(&scene.tree))
            .clone()
    };
    finish_protected_zones(zones, surfaces, viewport, has_module)
}

fn protected_zones_for_tree(
    tree: &SceneTree,
    surfaces: Option<&FrameSurfaces>,
    viewport: Option<OutputViewport>,
    has_module: bool,
) -> HostProtectedZones {
    let zones = if has_module {
        HostProtectedZones::from_scene_tree(tree)
    } else {
        HostProtectedZones::private_input_from_scene_tree(tree)
    };
    finish_protected_zones(zones, surfaces, viewport, has_module)
}

fn finish_protected_zones(
    mut zones: HostProtectedZones,
    surfaces: Option<&FrameSurfaces>,
    viewport: Option<OutputViewport>,
    has_module: bool,
) -> HostProtectedZones {
    for placement in surfaces.map_or(&[][..], |surfaces| &surfaces.surfaces) {
        let kind = match placement.layer {
            _ if placement.shows_host_card => ProtectedZoneKind::HostCard,
            _ if !has_module => continue,
            CompositedSurfaceLayer::BelowWindows => continue,
            CompositedSurfaceLayer::Window
            | CompositedSurfaceLayer::Popup
            | CompositedSurfaceLayer::DragIcon => ProtectedZoneKind::ClientWindow,
            CompositedSurfaceLayer::TopPanel | CompositedSurfaceLayer::Overlay => {
                ProtectedZoneKind::SystemOverlay
            }
        };
        let bounds = rect_of(placement.bounds);
        let shown = match placement.clip.map(rect_of) {
            Some(clip) => bounds.intersect(clip),
            None => Some(bounds),
        };
        if let Some(shown) = shown.filter(|rect| rect.is_valid() && !rect.is_empty()) {
            zones.push(kind, shown);
        }
    }
    if let Some(viewport) = viewport {
        for zone in &mut zones.zones {
            zone.bounds = viewport.rect_in_output(zone.bounds);
        }
    }
    zones
}

/// Composites decorations into composed (which may already hold live surfaces);
/// on error, root stays unchanged so any inserted decoration nodes remain unreachable.
fn compose_theme_decorations_into(
    composed: &mut SceneTree,
    decorations: &[EmittedDecoration],
) -> Result<(), String> {
    if decorations.is_empty() {
        return Ok(());
    }
    if composed.node(THEME_COMPOSITE_ROOT_ID).is_some()
        || decorations
            .iter()
            .any(|decoration| composed.node(decoration.node.id).is_some())
    {
        return Err("the desktop already uses a decoration's node id".to_owned());
    }

    let too_big = |err: SceneError| format!("the decorations do not fit the frame: {err}");
    // The sandbox emits every child after the group naming it, so inserting
    // in reverse puts each child in place before its group is validated.
    for decoration in decorations.iter().rev() {
        composed
            .upsert_node(decoration.node.clone())
            .map_err(too_big)?;
    }

    let top_level = |layer: DecorationLayer| {
        decorations
            .iter()
            .filter(move |decoration| decoration.parent_id.is_none() && decoration.layer == layer)
            .map(|decoration| decoration.node.id)
    };
    let mut children: Vec<NodeId> = top_level(DecorationLayer::Background).collect();
    children.extend(composed.root());
    children.extend(top_level(DecorationLayer::WindowChromeDecoration));
    children.extend(top_level(DecorationLayer::AmbientForeground));
    let root = SceneNode::new(
        THEME_COMPOSITE_ROOT_ID,
        NodeKind::Group {
            transform: Transform3D::IDENTITY,
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Auto,
            children,
        },
    );
    composed.upsert_node(root).map_err(too_big)?;
    composed
        .set_root(Some(THEME_COMPOSITE_ROOT_ID))
        .map_err(too_big)?;
    Ok(())
}

/// Packs height x width pixels (stride bytes/row, flipped if flip) into tight RGBA8; caller
/// guarantees src has >= stride * height bytes.
fn packed_rows(
    src: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    flip: bool,
    layout: ShmLayout,
) -> Vec<u8> {
    let row = width as usize * 4;
    let stride = stride as usize;
    let rows = height as usize;
    let mut rgba = vec![0u8; row * rows];
    for y in 0..rows {
        let from = if flip { rows - 1 - y } else { y } * stride;
        let packed = &mut rgba[y * row..(y + 1) * row];
        packed.copy_from_slice(&src[from..from + row]);
        if layout.red_third || layout.opaque {
            for pixel in packed.as_chunks_mut::<4>().0 {
                if layout.red_third {
                    pixel.swap(0, 2);
                }
                if layout.opaque {
                    pixel[3] = u8::MAX;
                }
            }
        }
    }
    rgba
}

const VIEWPORT_ROOT_ID: NodeId = NodeId(u64::MAX - 1);

/// The root holding a frame's live surfaces around a scene that has no
/// desktop layer groups to splice them between.
const SURFACE_STACK_ROOT_ID: NodeId = NodeId(u64::MAX - 2);

/// The root holding broker-simulated particles around a scene that has no
/// desktop layer groups to splice them into.
const PARTICLE_STACK_ROOT_ID: NodeId = NodeId(u64::MAX - 3);

/// Live surface `i` draws as node `SURFACE_NODE_ID_BASE + 2 * i`, inside its
/// clip group `SURFACE_NODE_ID_BASE + 2 * i + 1`. Like the composite roots,
/// these ids lie above `i64::MAX`, apart from every sandbox decoration id.
const SURFACE_NODE_ID_BASE: u64 = 0xFFFF_FF00_0000_0000;

/// Broker-simulated particle `i` draws as `PARTICLE_NODE_ID_BASE + i`, apart
/// from desktop nodes, sandbox decorations, and live surface placements.
const PARTICLE_NODE_ID_BASE: u64 = 0xFFFF_FE00_0000_0000;

const GROUP_PARTICLES_DESKTOP_ID: NodeId = NodeId(15);
const GROUP_PARTICLES_WINDOWS_ID: NodeId = NodeId(16);
const GROUP_PARTICLES_FRONT_ID: NodeId = NodeId(12);

/// Desktop retained-scene layer IDs in paint order: living bg (2), bg grid (3), desktop particles
/// (15), windows motion (4), shell primitives (6),
/// window particles (16), chrome (5), presentations (7), text (8), controls (9), title bars (10),
/// front particles (12), foreground (14), pointer flair (11), screen effect (13).
const DESKTOP_ROOT_ID: NodeId = NodeId(1);
const DESKTOP_LAYER_ORDER: [u64; 15] = [2, 3, 15, 4, 6, 16, 5, 7, 8, 9, 10, 12, 14, 11, 13];

/// Where a live surface goes among the desktop's layers: after every layer
/// up to and including the one named, before the layers that follow it.
///
/// This mirrors the broker's own composition (`frame_elements`), which
/// stacks, back to front: the desktop's art, its desktop particles,
/// Background/Bottom panels, windows with their lower popups, Top panels,
/// then the shell's primitives, the window particles and the shell's art on
/// the chrome plane, then the frontmost window's popups and Overlay panels,
/// the front particles, the drag icon, the foreground and the cursor. On
/// the modal plane the shell's primitives, the window particles and the
/// shell's art stand in front of the overlays, frontmost popups and drag
/// icon too, and only the front particles, the foreground and the cursor
/// cover it.
const SLOT_BELOW_WINDOWS: u64 = 15; // after the desktop particles, under the windows
const SLOT_UNDER_SHELL: u64 = 4; // after windows motion, under the shell and its window particles
const SLOT_OVER_SHELL: u64 = 10; // after the live title bars, under the front particles
const SLOT_DRAG_ICON: u64 = 12; // after the front particles, under the foreground

fn desktop_layer_rank(id: u64) -> Option<usize> {
    DESKTOP_LAYER_ORDER.iter().position(|&layer| layer == id)
}

/// Whether `placement` draws in front of the shell's chrome: the drag icon,
/// the frontmost popups and Overlay panels on the Chrome plane, and none of
/// them once the shell stands above every client (`shell_above_clients`, the
/// modal plane).
fn draws_above_shell(placement: &CompositedSurfacePlacement, shell_above_clients: bool) -> bool {
    match placement.layer {
        CompositedSurfaceLayer::DragIcon => !shell_above_clients,
        CompositedSurfaceLayer::Overlay => !shell_above_clients,
        _ => placement.above_shell && !shell_above_clients,
    }
}

fn desktop_slot(placement: &CompositedSurfacePlacement, shell_above_clients: bool) -> u64 {
    if placement.layer == CompositedSurfaceLayer::DragIcon && !shell_above_clients {
        SLOT_DRAG_ICON
    } else if draws_above_shell(placement, shell_above_clients) {
        SLOT_OVER_SHELL
    } else if placement.layer == CompositedSurfaceLayer::BelowWindows && !placement.above_shell {
        SLOT_BELOW_WINDOWS
    } else {
        SLOT_UNDER_SHELL
    }
}

/// Paint order among the surfaces above a scene without desktop layers:
/// the drag icon covers every other one, as the broker draws it right
/// behind the cursor.
fn slot_rank(placement: &CompositedSurfacePlacement) -> u8 {
    u8::from(placement.layer == CompositedSurfaceLayer::DragIcon)
}

fn rect_of(rect: [f32; 4]) -> RectF {
    RectF::new(rect[0], rect[1], rect[2], rect[3])
}

/// Inserts live surface `index` into `composed`, returning the id that
/// paints it: its clip group when it has a clip or rounded corners,
/// otherwise its `ExternalSurface` node.
fn insert_surface(
    composed: &mut SceneTree,
    index: usize,
    placement: &CompositedSurfacePlacement,
) -> Result<NodeId, SceneError> {
    let leaf_id = NodeId(SURFACE_NODE_ID_BASE + 2 * index as u64);
    let bounds = rect_of(placement.bounds);
    composed.upsert_node(SceneNode::new(
        leaf_id,
        NodeKind::ExternalSurface {
            bounds,
            surface_id: SurfaceId(placement.surface_id),
            buffer_id: placement.buffer_id,
            // A zero-sized source samples the whole buffer on every tier.
            source_rect: rect_of(placement.source_rect),
            opacity: placement.opacity,
            color_description_id: placement.color_description_id,
        },
    ))?;
    if placement.clip.is_none() && placement.corner_radius <= 0.0 {
        return Ok(leaf_id);
    }
    let rect = placement.clip.map_or(bounds, rect_of);
    let clip = if placement.corner_radius > 0.0 {
        ClipShape::RoundedRect {
            rect,
            corners: [CornerSpec::Radius(placement.corner_radius); 4],
        }
    } else {
        ClipShape::Rect(rect)
    };
    let group_id = NodeId(leaf_id.0 + 1);
    composed.upsert_node(SceneNode::new(
        group_id,
        NodeKind::Group {
            transform: Transform3D::IDENTITY,
            clip: Some(clip),
            opacity: 1.0,
            tile_cache: TileCacheHint::Dynamic,
            children: vec![leaf_id],
        },
    ))?;
    Ok(group_id)
}

/// An identity-transform group `id` painting `children` in order. It never
/// becomes a cached picture tile: what it holds is composed anew per frame.
fn composite_group(id: NodeId, transform: Transform3D, children: Vec<NodeId>) -> SceneNode {
    SceneNode::new(
        id,
        NodeKind::Group {
            transform,
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Dynamic,
            children,
        },
    )
}

fn uses_desktop_layers(tree: &SceneTree) -> bool {
    tree.root() == Some(DESKTOP_ROOT_ID)
        && matches!(
            tree.node(DESKTOP_ROOT_ID).map(|root| &root.kind),
            Some(NodeKind::Group { children, .. }) if children.iter().any(|child| {
                desktop_layer_rank(child.0).is_some()
                    && matches!(
                        tree.node(*child).map(|node| &node.kind),
                        Some(NodeKind::Group { .. })
                    )
            })
        )
}

/// Allow the host's input-free sky to stay behind a microphone tooltip.
/// Never opt a client, a custom shader, an overlay, or a shared node into
/// the exception. The tree and this decision have the same lifetime.
fn only_underlay_backgrounds(tree: &SceneTree) -> bool {
    use seeddesk_render::effects::{builtin_of, EffectFamily};
    let group = |id| match &tree.node(id)?.kind {
        NodeKind::Group { children, .. } => Some(children.as_slice()),
        _ => None,
    };
    let marks = NodeId(17);
    let sky = NodeId(2);
    if tree.root() != Some(DESKTOP_ROOT_ID)
        || !group(DESKTOP_ROOT_ID).is_some_and(|layers| layers.starts_with(&[marks, sky]))
    {
        return false;
    }
    let Some(anchors) = group(marks) else {
        return false;
    };
    if anchors.is_empty() || !anchors.iter().all(|id| {
        matches!(tree.node(*id).map(|n| &n.kind), Some(NodeKind::ControlAnchorNode { role, .. }) if role == seeddesk_scene::DIALOG_CONTROL_ROLE)
    }) {return false;}
    // A scene node has one parent. Verify every library background,
    // including any outside this group, before granting a frame-wide
    // exception. Do not permit custom nodes in the sky group itself.
    let Some(base) = group(sky) else { return false };
    let mut passes = 0;
    for (&id, node) in tree.nodes() {
        let is_bg_material = builtin_of(&node.kind)
            .is_some_and(|(effect, _)| effect.family() == EffectFamily::Background);
        let is_wave = matches!(&node.kind, NodeKind::WaveField { .. });
        if !is_bg_material && !is_wave {
            continue;
        }
        if tree.parent(id) != Some(sky) {
            return false;
        }
        if is_bg_material
            && (!matches!(&node.kind, NodeKind::MaterialPass { inputs, ping_pong_id: None, .. } if inputs.is_empty())
                || !node.animations.iter().all(|binding| {
                    matches!(
                        binding.track,
                        seeddesk_scene::AnimationTrack::Live {
                            source: seeddesk_scene::LiveSource::TimeSeconds,
                            scale: 0.0,
                            ..
                        }
                    )
                }))
        {
            return false;
        }
        if is_wave && !node.animations.is_empty() {
            return false;
        }
        passes += 1;
    }
    passes > 0 && passes == base.len()
}

/// Only the transition can require an extra frame copy. The next desktop
/// composition already omits decorations. Check its layers once per batch.
fn has_desktop_decorations(tree: &SceneTree) -> bool {
    uses_desktop_layers(tree)
        && decoration_layers().any(|id| {
            matches!(tree.node(id).map(|node| &node.kind), Some(NodeKind::Group { children, .. })
            if children.iter().any(|&child| is_desktop_decoration(id, child)))
        })
}

fn decoration_layers() -> impl Iterator<Item = NodeId> {
    // Shell chrome, shell primitives and the desktop root.
    [NodeId(5), NodeId(6), DESKTOP_ROOT_ID].into_iter()
}

fn is_desktop_decoration(layer: NodeId, child: NodeId) -> bool {
    if layer == DESKTOP_ROOT_ID {
        matches!(child.0, 10 | 11) // live title bars and animated pointer flair
    } else {
        child.0 >> 56 == u64::from(seeddesk_core::renderer_protocol::DESKTOP_DECORATION_TAG)
    }
}

/// The client's protected buffer can arrive before the generation's next
/// desktop composition. Only edit our copy, never the tree that subsequent
/// deltas address. Invalidate tiles that could still contain these children.
fn withdraw_desktop_decorations(tree: &mut SceneTree) -> Result<(), SceneError> {
    for id in decoration_layers() {
        let Some(mut node) = tree.node(id).cloned() else {
            continue;
        };
        let NodeKind::Group {
            children,
            tile_cache,
            ..
        } = &mut node.kind
        else {
            continue;
        };
        let previous = children.len();
        children.retain(|&child| !is_desktop_decoration(id, child));
        if id == DESKTOP_ROOT_ID || previous != children.len() {
            *tile_cache = TileCacheHint::Dynamic;
            tree.upsert_node(node)?;
        }
    }
    Ok(())
}

fn is_placeholder_particle_pass(tree: &SceneTree, id: NodeId) -> bool {
    matches!(
        tree.node(id).map(|node| &node.kind),
        Some(NodeKind::MaterialPass { shader_id, .. })
            if matches!(
                seeddesk_render::effects::BuiltinEffect::from_shader_id(*shader_id),
                Some((seeddesk_render::effects::BuiltinEffect::Particles, _))
            )
    )
}

fn has_placeholder_particles(tree: &SceneTree) -> bool {
    uses_desktop_layers(tree)
        && [
            GROUP_PARTICLES_DESKTOP_ID,
            GROUP_PARTICLES_WINDOWS_ID,
            GROUP_PARTICLES_FRONT_ID,
        ]
        .into_iter()
        .any(|id| {
            matches!(
                tree.node(id).map(|node| &node.kind),
                Some(NodeKind::Group { children, .. })
                    if children
                        .iter()
                        .any(|&child| is_placeholder_particle_pass(tree, child))
            )
        })
}

fn frame_particle_node(particle: &FrameParticle, scale: f32) -> NodeKind {
    let scale = scale.max(0.5);
    let grow = if particle.glow > 0.0 { 2.0 } else { 1.0 };
    let along = particle.extent[0] * grow;
    let across = particle.extent[1] * grow;
    let reach_x = particle.axis[0].abs() * along + particle.axis[1].abs() * across + 1.0 / scale;
    let reach_y = particle.axis[1].abs() * along + particle.axis[0].abs() * across + 1.0 / scale;
    let bounds = RectF::new(
        particle.centre[0] - reach_x,
        particle.centre[1] - reach_y,
        reach_x * 2.0,
        reach_y * 2.0,
    );
    let sprite = seeddesk_render::effects::particles::ParticleSprite {
        centre: [particle.centre[0] * scale, particle.centre[1] * scale],
        axis: particle.axis,
        extent: [particle.extent[0] * scale, particle.extent[1] * scale],
        flip: particle.flip,
        colour: particle.colour,
        glow: particle.glow,
        sprite: particle.sprite,
        variant: particle.variant,
    };
    NodeKind::MaterialPass {
        bounds,
        shader_id: seeddesk_render::effects::BuiltinEffect::Particles.shader_id(),
        uniforms: sprite.uniforms([bounds.x * scale, bounds.y * scale]),
        inputs: Vec::new(),
        ping_pong_id: None,
        quality_cost: 0,
    }
}

/// Replaces desktop retained-scene placeholder particle passes with the frame's
/// broker-simulated particle sprites (back to front) in their exact layer groups
/// (`NodeId(15)` Desktop, `NodeId(16)` Windows, `NodeId(12)` Front).
fn splice_frame_particles(
    composed: &mut SceneTree,
    particles: &[FrameParticle],
    scale: f32,
) -> Result<(), String> {
    let reserved = |id: NodeId| composed.node(id).is_some();
    if (0..particles.len() as u64).any(|offset| reserved(NodeId(PARTICLE_NODE_ID_BASE + offset))) {
        return Err("the scene already uses a frame particle's node id".to_owned());
    }
    let too_big = |err: SceneError| format!("the frame's particles do not fit the tree: {err}");
    let desktop = uses_desktop_layers(composed);
    if !desktop && !particles.is_empty() && reserved(PARTICLE_STACK_ROOT_ID) {
        return Err("the scene already uses the particle stack root's node id".to_owned());
    }

    let mut desktop_ids = Vec::new();
    let mut windows_ids = Vec::new();
    let mut front_ids = Vec::new();
    // Broker supplies particles front-to-back; SceneTree paints children back-to-front.
    for (index, particle) in particles.iter().rev().enumerate() {
        let id = NodeId(PARTICLE_NODE_ID_BASE + index as u64);
        composed
            .upsert_node(SceneNode::new(id, frame_particle_node(particle, scale)))
            .map_err(too_big)?;
        match particle.layer {
            FrameParticleLayer::Desktop => desktop_ids.push(id),
            FrameParticleLayer::Windows => windows_ids.push(id),
            FrameParticleLayer::Front => front_ids.push(id),
        }
    }

    if desktop {
        let mut added_groups = Vec::new();
        for (group_id, ids) in [
            (GROUP_PARTICLES_DESKTOP_ID, desktop_ids),
            (GROUP_PARTICLES_WINDOWS_ID, windows_ids),
            (GROUP_PARTICLES_FRONT_ID, front_ids),
        ] {
            let has_new = !ids.is_empty();
            if let Some(mut existing) = composed.node(group_id).cloned() {
                if let NodeKind::Group {
                    children,
                    tile_cache,
                    ..
                } = &mut existing.kind
                {
                    let kept: Vec<NodeId> = children
                        .iter()
                        .copied()
                        .filter(|&child| !is_placeholder_particle_pass(composed, child))
                        .collect();
                    let stripped = kept.len() != children.len();
                    if stripped || has_new {
                        *children = kept;
                        children.extend(ids);
                        *tile_cache = TileCacheHint::Dynamic;
                        composed.upsert_node(existing).map_err(too_big)?;
                    }
                    if has_new {
                        added_groups.push(group_id);
                    }
                }
            } else if has_new {
                composed
                    .upsert_node(composite_group(group_id, Transform3D::IDENTITY, ids))
                    .map_err(too_big)?;
                added_groups.push(group_id);
            }
        }
        if !added_groups.is_empty() {
            let Some(mut root) = composed.node(DESKTOP_ROOT_ID).cloned() else {
                return Err("the desktop root vanished".to_owned());
            };
            let NodeKind::Group {
                children,
                tile_cache,
                ..
            } = &mut root.kind
            else {
                return Err("the desktop root is not a group".to_owned());
            };
            let mut changed = false;
            for group_id in added_groups {
                if children.contains(&group_id) {
                    continue;
                }
                let target_rank = desktop_layer_rank(group_id.0).unwrap_or(usize::MAX);
                let insert_at = children
                    .iter()
                    .position(|child| {
                        desktop_layer_rank(child.0).is_some_and(|rank| rank > target_rank)
                    })
                    .unwrap_or(children.len());
                children.insert(insert_at, group_id);
                changed = true;
            }
            if changed {
                *tile_cache = TileCacheHint::Dynamic;
                composed.upsert_node(root).map_err(too_big)?;
            }
        }
    } else if !particles.is_empty() {
        let mut children = desktop_ids;
        children.extend(composed.root());
        children.extend(windows_ids);
        children.extend(front_ids);
        composed
            .upsert_node(composite_group(
                PARTICLE_STACK_ROOT_ID,
                Transform3D::IDENTITY,
                children,
            ))
            .map_err(too_big)?;
        composed
            .set_root(Some(PARTICLE_STACK_ROOT_ID))
            .map_err(too_big)?;
    }
    Ok(())
}

/// Splices `surfaces`' live Wayland surfaces into `composed`, a copy of the
/// retained tree, in painter's order:
///
/// - In the desktop's scene, among its fixed layers: layer-shell inlays
///   beneath windows after the desktop particles; windows, top panels and
///   lower popups after the windows layer and beneath the window particles,
///   shell primitives and chrome on every plane (so a `BackdropBlur` in the
///   chrome blurs them); the frontmost popups and overlays after the live
///   title bars and beneath the front particles on the chrome plane, or
///   with the windows, beneath the window particles and the shell, when
///   `shell_above_clients`; the drag icon after the front particles and
///   beneath the foreground on the chrome plane, or frontmost among the
///   surfaces beneath the window particles and the shell when
///   `shell_above_clients`.
/// - In any other scene: everything not above the shell beneath its root,
///   the rest above it, with the drag icon frontmost in whichever side it
///   falls into.
///
/// Every node added has an id no producer uses ([`SURFACE_NODE_ID_BASE`]);
/// a tree already using one draws without its surfaces rather than losing a node.
fn splice_frame_surfaces(composed: &mut SceneTree, surfaces: &FrameSurfaces) -> Result<(), String> {
    let reserved = |id: NodeId| composed.node(id).is_some();
    if reserved(SURFACE_STACK_ROOT_ID)
        || (0..surfaces.surfaces.len() as u64 * 2)
            .any(|offset| reserved(NodeId(SURFACE_NODE_ID_BASE + offset)))
    {
        return Err("the scene already uses a live surface's node id".to_owned());
    }
    let too_big = |err: SceneError| format!("the live surfaces do not fit the frame: {err}");
    let desktop = uses_desktop_layers(composed);
    let mut painted = Vec::with_capacity(surfaces.surfaces.len());
    for (index, placement) in surfaces.surfaces.iter().enumerate() {
        let id = insert_surface(composed, index, placement).map_err(too_big)?;
        painted.push((id, placement));
    }
    painted.sort_by_key(|(_, placement)| slot_rank(placement));

    if desktop {
        let Some(mut root) = composed.node(DESKTOP_ROOT_ID).cloned() else {
            return Err("the desktop root vanished".to_owned());
        };
        let NodeKind::Group {
            children,
            tile_cache,
            ..
        } = &mut root.kind
        else {
            return Err("the desktop root is not a group".to_owned());
        };
        let slots = [
            SLOT_BELOW_WINDOWS,
            SLOT_UNDER_SHELL,
            SLOT_OVER_SHELL,
            SLOT_DRAG_ICON,
        ];
        let in_slot = |slot: u64| {
            painted
                .iter()
                .filter(move |(_, placement)| {
                    desktop_slot(placement, surfaces.shell_above_clients) == slot
                })
                .map(|(id, _)| *id)
        };
        let mut spliced = Vec::with_capacity(children.len() + painted.len());
        let mut next_slot = 0;
        for &child in children.iter() {
            if let Some(rank) = desktop_layer_rank(child.0) {
                while next_slot < slots.len()
                    && desktop_layer_rank(slots[next_slot]).is_some_and(|slot| rank > slot)
                {
                    spliced.extend(in_slot(slots[next_slot]));
                    next_slot += 1;
                }
            }
            spliced.push(child);
        }
        for &slot in &slots[next_slot..] {
            spliced.extend(in_slot(slot));
        }
        *children = spliced;
        // The copy of the root holds live surfaces now, so it must never
        // be served from a picture tile drawn before their latest frame.
        *tile_cache = TileCacheHint::Dynamic;
        composed.upsert_node(root).map_err(too_big)?;
    } else {
        let above = |placement: &CompositedSurfacePlacement| {
            draws_above_shell(placement, surfaces.shell_above_clients)
        };
        let mut children: Vec<NodeId> = painted
            .iter()
            .filter(|(_, placement)| !above(placement))
            .map(|(id, _)| *id)
            .collect();
        children.extend(composed.root());
        children.extend(painted.iter().filter(|(_, p)| above(p)).map(|(id, _)| *id));
        composed
            .upsert_node(composite_group(
                SURFACE_STACK_ROOT_ID,
                Transform3D::IDENTITY,
                children,
            ))
            .map_err(too_big)?;
        composed
            .set_root(Some(SURFACE_STACK_ROOT_ID))
            .map_err(too_big)?;
    }
    Ok(())
}

fn apply_viewport_camera(composed: &mut SceneTree, camera: Transform3D) -> Result<(), String> {
    if composed.node(VIEWPORT_ROOT_ID).is_some() {
        return Err("the scene already uses the viewport root's node id".to_owned());
    }
    let too_big = |err: SceneError| format!("the viewport does not fit the frame: {err}");
    let children: Vec<NodeId> = composed.root().into_iter().collect();
    composed
        .upsert_node(composite_group(VIEWPORT_ROOT_ID, camera, children))
        .map_err(too_big)?;
    composed.set_root(Some(VIEWPORT_ROOT_ID)).map_err(too_big)
}

fn rejected_frame_ready(output_id: u32, swapchain_slot: u32) -> RendererMessage {
    RendererMessage::FrameReady {
        output_id,
        swapchain_slot,
        status: FrameStatus::Rejected,
        damage: Vec::new(),
        has_render_done_fence: false,
        has_active_animations: false,
        reused_idle_frame: false,
        timings: RendererPassTimings::default(),
        theme_settled: false,
    }
}

fn convert_timings(t: FramePassTimings) -> RendererPassTimings {
    RendererPassTimings {
        shell_us: t.shell_us,
        windows_us: t.windows_us,
        backdrop_blur_us: t.backdrop_blur_us,
        screen_effect_us: t.screen_effect_us,
        window_effect_us: t.window_effect_us,
        living_background_us: t.living_background_us,
        particles_us: t.particles_us,
        color_transform_us: t.color_transform_us,
        capture_us: t.capture_us,
        total_us: t.total_us,
        completed_gpu: None,
    }
}

/// The `CLOCK_MONOTONIC` measurement time in nanoseconds: the clock a
/// signalled `sync_file` is stamped on.
pub(crate) fn monotonic_ns() -> u64 {
    u64::try_from(clock::measurement_monotonic().as_nanos()).unwrap_or(u64::MAX)
}

pub fn write_rgba8_strided(
    dst: &mut [u8],
    stride: u32,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<()> {
    let row_bytes = (width as usize)
        .checked_mul(4)
        .context("row byte length overflow")?;
    let stride_usize = stride as usize;
    ensure!(
        stride_usize >= row_bytes,
        "destination stride {stride_usize} smaller than row_bytes {row_bytes}"
    );
    let expected_src = row_bytes
        .checked_mul(height as usize)
        .context("source pixel length overflow")?;
    ensure!(
        rgba.len() == expected_src,
        "source RGBA length {} does not match {width}x{height}x4 ({expected_src})",
        rgba.len()
    );
    let needed_dst = stride_usize
        .checked_mul(height as usize)
        .context("destination byte length overflow")?;
    ensure!(
        dst.len() >= needed_dst,
        "destination buffer length {} smaller than stride*height ({needed_dst})",
        dst.len()
    );
    for y in 0..(height as usize) {
        let s0 = y * row_bytes;
        let d0 = y * stride_usize;
        dst[d0..d0 + row_bytes].copy_from_slice(&rgba[s0..s0 + row_bytes]);
    }
    Ok(())
}

/// How long a test waits for the daemon's reply before it fails: a hang
/// guard on real time no load reaches, so a reply that never comes fails
/// its test at once rather than at the job's bound.
#[cfg(test)]
pub(crate) fn reply_bound() -> impl seeddesk_wait::Bound {
    let guard = seeddesk_test_seal::hang_guard::deadline(std::time::Duration::from_secs(120));
    move || seeddesk_test_seal::hang_guard::remaining(guard)
}

#[cfg(test)]
mod test_support {
    use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
    use std::thread;

    use seeddesk_core::renderer_protocol::{
        RENDERER_PROTOCOL_MAJOR, RENDERER_PROTOCOL_MINOR, SHM_ABGR8888_FOURCC,
    };
    use seeddesk_scene::{
        encode_batch, AnimatableProperty, AnimationBinding, AnimationCurve, AnimationTrack,
        AnimationValue, BoxFill, CornerSpec, Keyframe, LoopMode, NodeId, NodeKind, RectF,
        SceneBudget, SceneDelta, SceneDeltaBatch, SceneId, SceneNode, TileCacheHint, Transform3D,
    };

    use super::*;

    pub(super) const IDENTITY_MATRIX: [[f32; 3]; 3] =
        [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

    pub(super) fn test_server_config(tier: RenderTier, build_id: &str) -> RendererServerConfig {
        RendererServerConfig {
            forced_tier: Some(tier),
            build_id: Some(build_id.to_owned()),
            shader_cache: None,
            promote_submit_thread: false,
            adapt_quality_to_frame_time: false,
            pipeline_preparation: PipelinePreparation::OnFirstUse,
            scripted_frame_times: None,
        }
    }

    #[track_caller]
    fn write_bytes_to_ring(ring: &mut SealedMemfd, cursor: &mut usize, bytes: &[u8]) -> RingSlice {
        let offset = *cursor;
        ring.as_mut_slice()[offset..offset + bytes.len()].copy_from_slice(bytes);
        *cursor += bytes.len();
        RingSlice {
            offset: offset as u32,
            len: bytes.len() as u32,
        }
    }

    #[track_caller]
    pub(super) fn write_batch_to_ring(
        ring: &mut SealedMemfd,
        cursor: &mut usize,
        batch: &SceneDeltaBatch,
    ) -> RingSlice {
        let bytes = encode_batch(batch, &SceneBudget::default()).unwrap();
        write_bytes_to_ring(ring, cursor, &bytes)
    }

    #[track_caller]
    pub(super) fn pixel_at(slot: &SealedMemfd, stride: u32, x: u32, y: u32) -> [u8; 4] {
        let idx = (y as usize) * (stride as usize) + (x as usize) * 4;
        let s = slot.as_slice();
        [s[idx], s[idx + 1], s[idx + 2], s[idx + 3]]
    }

    pub(super) fn shm_backing(fourcc: u32, size: [u32; 2], stride: u32) -> ClientBufferBacking {
        ClientBufferBacking::MemfdShm {
            width: size[0],
            height: size[1],
            stride,
            size_bytes: u64::from(stride) * u64::from(size[1]),
            fourcc,
        }
    }

    #[track_caller]
    pub(super) fn shm_memfd(bytes: &[u8]) -> SealedMemfd {
        let mut memfd = SealedMemfd::create("client-buffer", bytes.len(), true).unwrap();
        memfd.as_mut_slice().copy_from_slice(bytes);
        memfd
    }

    #[track_caller]
    pub(super) fn solid_shm_memfd(size: [u32; 2], pixel: [u8; 4]) -> SealedMemfd {
        shm_memfd(&pixel.repeat((size[0] * size[1]) as usize))
    }

    pub(super) fn solid_box(id: u64, rect: [f32; 4], rgba: [f32; 4]) -> SceneNode {
        SceneNode::new(
            NodeId(id),
            NodeKind::SdfBox {
                bounds: RectF::new(rect[0], rect[1], rect[2], rect[3]),
                corners: [CornerSpec::Square; 4],
                fill: BoxFill::Solid(ColorRgba(rgba)),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        )
    }

    fn group_with_cache(id: u64, tile_cache: TileCacheHint, children: Vec<u64>) -> SceneNode {
        SceneNode::new(
            NodeId(id),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache,
                children: children.into_iter().map(NodeId).collect(),
            },
        )
    }

    pub(super) fn group_node(id: u64, children: Vec<u64>) -> SceneNode {
        group_with_cache(id, TileCacheHint::Dynamic, children)
    }

    pub(super) fn auto_group_node(id: u64, children: Vec<u64>) -> SceneNode {
        group_with_cache(id, TileCacheHint::Auto, children)
    }

    pub(super) fn external_surface(
        id: u64,
        surface_id: u64,
        buffer_id: u64,
        bounds: [f32; 4],
        source_rect: [f32; 4],
        color_description_id: Option<u64>,
    ) -> SceneNode {
        SceneNode::new(
            NodeId(id),
            NodeKind::ExternalSurface {
                surface_id: SurfaceId(surface_id),
                buffer_id,
                bounds: RectF::new(bounds[0], bounds[1], bounds[2], bounds[3]),
                source_rect: RectF::new(
                    source_rect[0],
                    source_rect[1],
                    source_rect[2],
                    source_rect[3],
                ),
                opacity: 1.0,
                color_description_id,
            },
        )
    }

    pub(super) fn opacity_fade_group(id: u64, child_id: u64, duration_ns: u64) -> SceneNode {
        SceneNode {
            animations: vec![AnimationBinding {
                property: AnimatableProperty::Opacity,
                track: AnimationTrack::Keyframes {
                    start_time_ns: 0,
                    duration_ns,
                    loop_mode: LoopMode::Once,
                    keyframes: vec![
                        Keyframe {
                            offset: 0.0,
                            value: AnimationValue::Scalar(0.0),
                            curve: AnimationCurve::Linear,
                        },
                        Keyframe {
                            offset: 1.0,
                            value: AnimationValue::Scalar(1.0),
                            curve: AnimationCurve::Linear,
                        },
                    ],
                    reduce_motion_snap: true,
                },
            }],
            ..group_node(id, vec![child_id])
        }
    }

    pub(super) fn surface_placement(
        surface_id: u64,
        buffer_id: u64,
        bounds: [f32; 4],
        layer: CompositedSurfaceLayer,
        above_shell: bool,
    ) -> CompositedSurfacePlacement {
        CompositedSurfacePlacement {
            surface_id,
            buffer_id,
            bounds,
            source_rect: [0.0; 4],
            clip: None,
            corner_radius: 0.0,
            opacity: 1.0,
            layer,
            above_shell,
            color_description_id: None,
            y_inverted: false,
            shows_host_card: false,
        }
    }

    pub(super) fn scene_batch(
        scene_id: u64,
        sequence: u64,
        deltas: Vec<SceneDelta>,
    ) -> SceneDeltaBatch {
        SceneDeltaBatch {
            scene_id: SceneId(scene_id),
            sequence,
            deltas,
        }
    }

    pub(super) fn single_node_batch(
        scene_id: u64,
        sequence: u64,
        reset: bool,
        node: SceneNode,
    ) -> SceneDeltaBatch {
        let root_id = node.id;
        let mut deltas = Vec::with_capacity(if reset { 3 } else { 2 });
        if reset {
            deltas.push(SceneDelta::Reset {
                scene_id: SceneId(scene_id),
            });
        }
        deltas.push(SceneDelta::UpsertNode(node));
        deltas.push(SceneDelta::SetRoot(Some(root_id)));
        scene_batch(scene_id, sequence, deltas)
    }

    #[derive(Clone, Copy)]
    pub(super) struct FrameRequest {
        output_id: u32,
        target_present_ns: u64,
        swapchain_slot: u32,
        plane: ScenePlaneKind,
        ring_slice: RingSlice,
        background_rgba: [f32; 4],
        pointer_pos: [f32; 2],
        pointer_vel: [f32; 2],
        reduce_motion: bool,
        high_contrast: bool,
        screen_effects_off: bool,
        host_card_shown: bool,
        shown_slot: Option<u32>,
        particles_ring_slice: Option<RingSlice>,
    }

    impl FrameRequest {
        pub(super) fn new(output_id: u32) -> Self {
            Self {
                output_id,
                target_present_ns: 1_000_000_000,
                swapchain_slot: 0,
                plane: ScenePlaneKind::Normal,
                ring_slice: RingSlice::EMPTY,
                background_rgba: [0.0, 0.0, 0.0, 1.0],
                pointer_pos: [0.0, 0.0],
                pointer_vel: [0.0, 0.0],
                reduce_motion: false,
                high_contrast: false,
                screen_effects_off: false,
                host_card_shown: false,
                shown_slot: None,
                particles_ring_slice: None,
            }
        }

        pub(super) fn at(mut self, target_present_ns: u64) -> Self {
            self.target_present_ns = target_present_ns;
            self
        }

        pub(super) fn slot(mut self, swapchain_slot: u32) -> Self {
            self.swapchain_slot = swapchain_slot;
            self
        }

        pub(super) fn plane(mut self, plane: ScenePlaneKind) -> Self {
            self.plane = plane;
            self
        }

        pub(super) fn slice(mut self, ring_slice: RingSlice) -> Self {
            self.ring_slice = ring_slice;
            self
        }

        pub(super) fn background(mut self, background_rgba: [f32; 4]) -> Self {
            self.background_rgba = background_rgba;
            self
        }

        pub(super) fn pointer(mut self, pos: [f32; 2], vel: [f32; 2]) -> Self {
            self.pointer_pos = pos;
            self.pointer_vel = vel;
            self
        }

        pub(super) fn a11y(
            mut self,
            [high_contrast, reduce_motion, screen_effects_off]: [bool; 3],
        ) -> Self {
            self.high_contrast = high_contrast;
            self.reduce_motion = reduce_motion;
            self.screen_effects_off = screen_effects_off;
            self
        }

        pub(super) fn high_contrast(mut self, high_contrast: bool) -> Self {
            self.high_contrast = high_contrast;
            self
        }

        pub(super) fn host_card_shown(mut self, host_card_shown: bool) -> Self {
            self.host_card_shown = host_card_shown;
            self
        }

        pub(super) fn particles_slice(mut self, particles_ring_slice: Option<RingSlice>) -> Self {
            self.particles_ring_slice = particles_ring_slice;
            self
        }

        fn into_message(self) -> RendererMessage {
            RendererMessage::SubmitFrame {
                output_id: self.output_id,
                target_present_ns: self.target_present_ns,
                swapchain_slot: self.swapchain_slot,
                plane: self.plane,
                ring_slice: self.ring_slice,
                background_rgba: self.background_rgba,
                pointer_pos: self.pointer_pos,
                pointer_vel: self.pointer_vel,
                reduce_motion: self.reduce_motion,
                high_contrast: self.high_contrast,
                screen_effects_off: self.screen_effects_off,
                host_card_shown: self.host_card_shown,
                shown_slot: self.shown_slot,
                particles_ring_slice: self.particles_ring_slice,
            }
        }
    }

    pub(super) struct TestOutput {
        id: u32,
        width: u32,
        height: u32,
        stride: u32,
        slots: Vec<SealedMemfd>,
    }

    impl TestOutput {
        #[track_caller]
        fn pixel(&self, slot: usize, x: u32, y: u32) -> [u8; 4] {
            pixel_at(&self.slots[slot], self.stride, x, y)
        }
    }

    pub(super) trait RendererBroker {
        #[track_caller]
        fn exchange_message(
            &mut self,
            msg: RendererMessage,
            fds: Vec<OwnedFd>,
        ) -> (u64, RendererMessage, Vec<OwnedFd>);

        #[track_caller]
        fn send_silent(&mut self, msg: RendererMessage, fds: Vec<OwnedFd>);

        fn ring_state_mut(&mut self) -> (&mut SealedMemfd, &mut usize);
        fn test_outputs(&self) -> &[TestOutput];
        fn test_outputs_mut(&mut self) -> &mut Vec<TestOutput>;

        #[track_caller]
        fn send(&mut self, msg: RendererMessage, fds: Vec<OwnedFd>) -> RendererMessage {
            self.exchange_message(msg, fds).1
        }

        #[track_caller]
        fn send_with_fds(
            &mut self,
            msg: RendererMessage,
            fds: Vec<OwnedFd>,
        ) -> (RendererMessage, Vec<OwnedFd>) {
            let (_, reply, reply_fds) = self.exchange_message(msg, fds);
            (reply, reply_fds)
        }

        #[track_caller]
        fn post(&mut self, msg: RendererMessage) {
            self.send_silent(msg, Vec::new());
        }

        #[track_caller]
        fn write_bytes(&mut self, bytes: &[u8]) -> RingSlice {
            let (ring, cursor) = self.ring_state_mut();
            write_bytes_to_ring(ring, cursor, bytes)
        }

        #[track_caller]
        fn write_batch(&mut self, batch: &SceneDeltaBatch) -> RingSlice {
            let (ring, cursor) = self.ring_state_mut();
            write_batch_to_ring(ring, cursor, batch)
        }

        #[track_caller]
        fn hello_raw(
            &mut self,
            minor: u16,
            color_managed: bool,
        ) -> (u64, RendererMessage, Vec<OwnedFd>) {
            self.exchange_message(
                RendererMessage::RendererHello {
                    protocol_major: RENDERER_PROTOCOL_MAJOR,
                    protocol_minor: minor,
                    preferred_transport: TransportKind::MemfdShm,
                    allow_software_vulkan: true,
                    color_managed,
                },
                Vec::new(),
            )
        }

        #[track_caller]
        fn configure_output_slots(
            &mut self,
            output_id: u32,
            width: u32,
            height: u32,
            stride: u32,
            refresh_mhz: u32,
            slot_count: usize,
        ) -> RendererMessage {
            let slot_size = (stride as usize) * (height as usize);
            let mut slots = Vec::with_capacity(slot_count);
            let mut fds = Vec::with_capacity(slot_count);
            for i in 0..slot_count {
                let slot =
                    SealedMemfd::create(&format!("test-slot-{output_id}-{i}"), slot_size, true)
                        .unwrap();
                fds.push(slot.try_clone_fd().unwrap());
                slots.push(slot);
            }
            let reply = self.send(
                RendererMessage::ConfigureOutputSwapchain {
                    output_id,
                    width,
                    height,
                    refresh_mhz,
                    scale_percent: 100,
                    slots: vec![
                        SwapchainSlotDesc::MemfdShm {
                            width,
                            height,
                            stride,
                            size_bytes: slot_size as u64,
                        };
                        slot_count
                    ],
                },
                fds,
            );
            if matches!(reply, RendererMessage::OutputSwapchainReady { .. }) {
                let outputs = self.test_outputs_mut();
                outputs.retain(|o| o.id != output_id);
                outputs.push(TestOutput {
                    id: output_id,
                    width,
                    height,
                    stride,
                    slots,
                });
            }
            reply
        }

        #[track_caller]
        fn configure_output(&mut self, output_id: u32, width: u32, height: u32, refresh_mhz: u32) {
            let reply =
                self.configure_output_slots(output_id, width, height, width * 4, refresh_mhz, 1);
            assert!(
                matches!(reply, RendererMessage::OutputSwapchainReady { .. }),
                "{reply:?}"
            );
        }

        #[track_caller]
        fn submit(&mut self, req: FrameRequest) -> RendererMessage {
            self.send(req.into_message(), Vec::new())
        }

        #[track_caller]
        fn submit_capture(
            &mut self,
            output_id: u32,
            width: u32,
            height: u32,
            ring_slice: RingSlice,
            background_rgba: [f32; 4],
        ) -> (RendererMessage, SealedMemfd) {
            let stride = width * 4;
            let size = (stride as usize) * (height as usize);
            let target = SealedMemfd::create("test-capture", size, true).unwrap();
            let reply = self.send(
                RendererMessage::SubmitCapture {
                    output_id,
                    width,
                    height,
                    ring_slice,
                    background_rgba,
                    output_stride: stride,
                    output_size_bytes: size as u64,
                    target_present_ns: 0,
                    pointer_pos: [0.0; 2],
                    reduce_motion: false,
                    high_contrast: false,
                    screen_effects_off: false,
                    host_card_shown: false,
                    composite_desktop: false,
                },
                vec![target.try_clone_fd().unwrap()],
            );
            (reply, target)
        }

        #[track_caller]
        fn register_shm_buffer(
            &mut self,
            buffer_id: u64,
            surface_id: u64,
            backing: ClientBufferBacking,
            memfd: &SealedMemfd,
        ) -> RendererMessage {
            self.send(
                RendererMessage::RegisterClientBuffer {
                    buffer_id,
                    surface_id,
                    backing,
                    damage: None,
                },
                vec![memfd.try_clone_fd().unwrap()],
            )
        }

        #[track_caller]
        fn pixel_in_slot(&self, output_id: u32, slot: usize, x: u32, y: u32) -> [u8; 4] {
            self.test_outputs()
                .iter()
                .find(|o| o.id == output_id)
                .unwrap()
                .pixel(slot, x, y)
        }

        #[track_caller]
        fn pixel(&self, output_id: u32, x: u32, y: u32) -> [u8; 4] {
            self.pixel_in_slot(output_id, 0, x, y)
        }

        #[track_caller]
        fn pixels_on(&self, output_id: u32) -> Vec<[u8; 4]> {
            let output = self
                .test_outputs()
                .iter()
                .find(|o| o.id == output_id)
                .unwrap();
            let mut pixels = Vec::with_capacity((output.width as usize) * (output.height as usize));
            for y in 0..output.height {
                for x in 0..output.width {
                    pixels.push(output.pixel(0, x, y));
                }
            }
            pixels
        }
    }

    pub(super) struct RendererTestHarness {
        pub(super) server: RendererServer,
        broker: SeqpacketEndpoint,
        daemon: SeqpacketEndpoint,
        pub(super) ring: SealedMemfd,
        pub(super) ring_cursor: usize,
        pub(super) seq: u64,
        outputs: Vec<TestOutput>,
        pub(super) frame_wake: Option<OwnedFd>,
        pub(super) last_theme_settled: bool,
        pub(super) host_card_shown: bool,
    }

    impl RendererBroker for RendererTestHarness {
        #[track_caller]
        fn exchange_message(
            &mut self,
            msg: RendererMessage,
            fds: Vec<OwnedFd>,
        ) -> (u64, RendererMessage, Vec<OwnedFd>) {
            self.seq += 1;
            assert!(self
                .server
                .handle_message(&self.daemon, self.seq, msg, fds)
                .unwrap());
            self.broker
                .recv_message(&crate::server::reply_bound())
                .unwrap()
                .unwrap()
        }

        #[track_caller]
        fn send_silent(&mut self, msg: RendererMessage, fds: Vec<OwnedFd>) {
            self.seq += 1;
            assert!(self
                .server
                .handle_message(&self.daemon, self.seq, msg, fds)
                .unwrap());
        }

        fn ring_state_mut(&mut self) -> (&mut SealedMemfd, &mut usize) {
            (&mut self.ring, &mut self.ring_cursor)
        }

        fn test_outputs(&self) -> &[TestOutput] {
            &self.outputs
        }

        fn test_outputs_mut(&mut self) -> &mut Vec<TestOutput> {
            &mut self.outputs
        }
    }

    impl RendererTestHarness {
        #[track_caller]
        pub(super) fn new(tier: RenderTier, outputs: &[(u32, u32, u32)]) -> Self {
            let outputs: Vec<_> = outputs
                .iter()
                .map(|&(id, width, height)| (id, width, height, 144_000))
                .collect();
            Self::with_config(test_server_config(tier, "multi-output-test"), &outputs)
        }

        /// A CPU-tier daemon with one `size`×`size` 120 Hz color-managed output
        /// for theme-switch tests.
        #[track_caller]
        pub(super) fn theme(size: u32) -> Self {
            Self::theme_with_minor(size, RENDERER_PROTOCOL_MINOR)
        }

        #[track_caller]
        pub(super) fn theme_with_minor(size: u32, minor: u16) -> Self {
            Self::with_server(
                test_server_config(RenderTier::Cpu, "theme-switch-test"),
                &[(1, size, size, 120_000)],
                minor,
                true,
                |_| {},
            )
        }

        /// A daemon under `config` serving MemfdShm outputs of
        /// `(id, width, height, refresh_mhz)`.
        #[track_caller]
        pub(super) fn with_config(
            config: RendererServerConfig,
            outputs: &[(u32, u32, u32, u32)],
        ) -> Self {
            Self::with_config_minor(config, outputs, RENDERER_PROTOCOL_MINOR)
        }

        #[track_caller]
        pub(super) fn with_config_minor(
            config: RendererServerConfig,
            outputs: &[(u32, u32, u32, u32)],
            minor: u16,
        ) -> Self {
            Self::with_server(config, outputs, minor, false, |_| {})
        }

        #[track_caller]
        pub(super) fn importing(outputs: &[(u32, u32, u32)], minor: u16) -> Self {
            let outputs: Vec<_> = outputs
                .iter()
                .map(|&(id, width, height)| (id, width, height, 144_000))
                .collect();
            Self::with_server(
                test_server_config(RenderTier::Vulkan, "multi-output-test"),
                &outputs,
                minor,
                false,
                |server| server.imports_host_memory = true,
            )
        }

        #[track_caller]
        fn with_server(
            config: RendererServerConfig,
            outputs: &[(u32, u32, u32, u32)],
            minor: u16,
            color_managed: bool,
            prepare: impl FnOnce(&mut RendererServer),
        ) -> Self {
            let tier = config.forced_tier.expect("a test names its tier");
            let (broker, daemon) = SeqpacketEndpoint::socketpair().unwrap();
            let ring = SealedMemfd::create("test-scene-ring", SCENE_RING_BYTES, true).unwrap();
            let daemon_ring =
                SealedMemfd::map_fd(ring.try_clone_fd().unwrap(), SCENE_RING_BYTES).unwrap();
            let mut server = RendererServer::new(config, Some(daemon_ring)).unwrap();
            prepare(&mut server);
            let mut harness = Self {
                server,
                broker,
                daemon,
                ring,
                // Delta slices start at offset 64, as the broker's do.
                ring_cursor: 64,
                seq: 0,
                outputs: Vec::new(),
                frame_wake: None,
                last_theme_settled: false,
                host_card_shown: false,
            };
            let (_, reply, mut fds) = harness.hello_raw(minor, color_managed);
            assert!(
                matches!(reply, RendererMessage::RendererReady { .. }),
                "{reply:?}"
            );
            assert!(
                fds.len() <= 1,
                "RendererReady carries at most the frame wake"
            );
            harness.frame_wake = fds.pop();
            assert_eq!(harness.renderer().active_tier(), tier);
            for &(id, width, height, refresh_mhz) in outputs {
                harness.configure_output(id, width, height, refresh_mhz);
            }
            harness
        }

        #[track_caller]
        pub(super) fn renderer(&self) -> &SceneRenderer {
            self.server.renderer.as_ref().unwrap()
        }

        #[track_caller]
        pub(super) fn frame(
            &mut self,
            output_id: u32,
            plane: ScenePlaneKind,
            batch: Option<&SceneDeltaBatch>,
        ) -> FrameStatus {
            self.frame_on(output_id, plane, batch, [0.0, 0.0, 0.0, 1.0])
        }

        #[track_caller]
        pub(super) fn frame_on(
            &mut self,
            output_id: u32,
            plane: ScenePlaneKind,
            batch: Option<&SceneDeltaBatch>,
            background_rgba: [f32; 4],
        ) -> FrameStatus {
            match self.submit_frame(output_id, plane, batch, background_rgba) {
                RendererMessage::FrameReady { status, .. } => status,
                other => panic!("expected FrameReady, got {other:?}"),
            }
        }

        #[track_caller]
        pub(super) fn submit_frame(
            &mut self,
            output_id: u32,
            plane: ScenePlaneKind,
            batch: Option<&SceneDeltaBatch>,
            background_rgba: [f32; 4],
        ) -> RendererMessage {
            let ring_slice = batch.map_or(RingSlice::EMPTY, |batch| self.write_batch(batch));
            self.submit(
                FrameRequest::new(output_id)
                    .plane(plane)
                    .slice(ring_slice)
                    .background(background_rgba),
            )
        }

        #[track_caller]
        pub(super) fn stage_theme(
            &mut self,
            theme_name: &str,
            bundle_dir: Option<&std::path::Path>,
            trust_mode: ThemeBundleTrustMode,
        ) {
            let message = RendererMessage::StageThemeBundle {
                theme_name: theme_name.to_owned(),
                bundle_dir: bundle_dir.map(|dir| dir.to_string_lossy().into_owned()),
                trust_mode,
            };
            message.validate().unwrap();
            self.post(message);
        }

        #[track_caller]
        fn next_theme_frame(
            &mut self,
            plane: ScenePlaneKind,
            batch: Option<&SceneDeltaBatch>,
        ) -> FrameRequest {
            // Each frame draws what the theme module made for the one before.
            self.server.wait_for_theme_module();
            let ring_slice = batch.map_or(RingSlice::EMPTY, |batch| self.write_batch(batch));
            FrameRequest::new(1)
                .at((self.seq + 1) * 8_333_333)
                .plane(plane)
                .slice(ring_slice)
        }

        #[track_caller]
        fn submit_theme_frame(&mut self, req: FrameRequest) -> (FrameStatus, bool) {
            match self.submit(req) {
                RendererMessage::FrameReady {
                    status,
                    has_active_animations,
                    theme_settled,
                    ..
                } => {
                    assert_ne!(status, FrameStatus::Rejected, "frame {}", self.seq);
                    self.last_theme_settled = theme_settled;
                    (status, has_active_animations)
                }
                other => panic!("expected FrameReady, got {other:?}"),
            }
        }

        /// Submits one frame on output 1 carrying `batch` under `a11y`'s High
        /// contrast, Reduce motion and screen effects off, returning its status
        /// and whether it asked for another vblank.
        #[track_caller]
        pub(super) fn present(
            &mut self,
            plane: ScenePlaneKind,
            a11y: [bool; 3],
            batch: Option<&SceneDeltaBatch>,
        ) -> (FrameStatus, bool) {
            self.present_at(plane, a11y, batch, [0.0, 0.0])
        }

        #[track_caller]
        pub(super) fn present_at(
            &mut self,
            plane: ScenePlaneKind,
            a11y: [bool; 3],
            batch: Option<&SceneDeltaBatch>,
            pointer_pos: [f32; 2],
        ) -> (FrameStatus, bool) {
            let req = self
                .next_theme_frame(plane, batch)
                .a11y(a11y)
                .pointer(pointer_pos, [0.0, 0.0])
                .host_card_shown(self.host_card_shown);
            self.submit_theme_frame(req)
        }

        #[track_caller]
        pub(super) fn theme_frame(&mut self, plane: ScenePlaneKind, high_contrast: bool) -> u64 {
            self.theme_frame_with(plane, high_contrast, None)
        }

        #[track_caller]
        pub(super) fn theme_frame_with(
            &mut self,
            plane: ScenePlaneKind,
            high_contrast: bool,
            batch: Option<&SceneDeltaBatch>,
        ) -> u64 {
            let req = self
                .next_theme_frame(plane, batch)
                .high_contrast(high_contrast);
            self.submit_theme_frame(req);
            self.seq
        }

        #[track_caller]
        pub(super) fn theme_frame_of(&mut self, output_id: u32, present_ns: u64) {
            self.server.wait_for_theme_module();
            self.submit_theme_frame(FrameRequest::new(output_id).at(present_ns));
        }

        #[track_caller]
        pub(super) fn register_raster(
            &mut self,
            resource_id: u64,
            size: [u32; 2],
            rgba: &[u8],
            premultiplied: bool,
        ) -> RendererMessage {
            let mut memfd = SealedMemfd::create("raster-image", rgba.len(), true).unwrap();
            memfd.as_mut_slice().copy_from_slice(rgba);
            self.send(
                RendererMessage::RegisterRasterImage {
                    resource_id,
                    width: size[0],
                    height: size[1],
                    size_bytes: rgba.len() as u64,
                    premultiplied,
                },
                vec![memfd.try_clone_fd().unwrap()],
            )
        }

        #[track_caller]
        pub(super) fn register_buffer(
            &mut self,
            buffer_id: u64,
            surface_id: u64,
            size: u32,
            color: [u8; 4],
        ) {
            let memfd = solid_shm_memfd([size, size], color);
            let reply = self.register_shm_buffer(
                buffer_id,
                surface_id,
                shm_backing(SHM_ABGR8888_FOURCC, [size, size], size * 4),
                &memfd,
            );
            assert!(
                matches!(reply, RendererMessage::ClientBufferStatus { ok: true, .. }),
                "{reply:?}"
            );
        }

        #[track_caller]
        pub(super) fn viewport(&mut self, output_id: u32, origin_x: f32, scale_percent: u16) {
            self.post(RendererMessage::SetOutputViewport {
                output_id,
                origin_x,
                origin_y: 0.0,
                scale_percent,
            });
        }

        #[track_caller]
        pub(super) fn surfaces(
            &mut self,
            output_id: u32,
            plane: ScenePlaneKind,
            shell_above_clients: bool,
            surfaces: Vec<CompositedSurfacePlacement>,
        ) {
            self.post(RendererMessage::SetFrameSurfaces {
                output_id,
                plane,
                shell_above_clients,
                surfaces,
            });
        }

        /// Registers `memfd` as `buffer_id` of `surface_id`, answering which
        /// buffers of it the GPU still reads.
        #[track_caller]
        pub(super) fn register_shm(
            &mut self,
            buffer_id: u64,
            surface_id: u64,
            backing: ClientBufferBacking,
            memfd: &SealedMemfd,
        ) -> Vec<u64> {
            match self.register_shm_buffer(buffer_id, surface_id, backing, memfd) {
                RendererMessage::ClientBufferStatus {
                    ok: true, reading, ..
                } => reading,
                other => panic!("expected an accepted client buffer, got {other:?}"),
            }
        }

        #[track_caller]
        pub(super) fn uploads(&self) -> &ShmUploads {
            self.server.shm_uploads.as_ref().expect("a Vulkan daemon")
        }

        #[track_caller]
        pub(super) fn shm_texture(&self, surface_id: u64) -> Arc<wgpu::Texture> {
            self.uploads()
                .texture(SurfaceId(surface_id))
                .expect("a shared-memory surface")
        }

        /// `(mappings, imported buffers)` left once the GPU is done.
        #[track_caller]
        pub(super) fn live_uploads(&self) -> (usize, usize) {
            self.uploads().wait_idle();
            self.uploads().live()
        }
    }

    /// A real [`RendererServer::run`] loop on a background thread driven over
    /// a `SeqpacketEndpoint::socketpair()`, sharing the [`RendererBroker`]
    /// protocol helpers with [`RendererTestHarness`].
    pub(super) struct ThreadedDaemon<T = ()> {
        broker: SeqpacketEndpoint,
        ring: SealedMemfd,
        ring_cursor: usize,
        pub(super) seq: u64,
        outputs: Vec<TestOutput>,
        server_thread: thread::JoinHandle<T>,
    }

    impl<T> RendererBroker for ThreadedDaemon<T> {
        #[track_caller]
        fn exchange_message(
            &mut self,
            msg: RendererMessage,
            fds: Vec<OwnedFd>,
        ) -> (u64, RendererMessage, Vec<OwnedFd>) {
            self.send_silent(msg, fds);
            self.broker
                .recv_message(&crate::server::reply_bound())
                .unwrap()
                .unwrap()
        }

        #[track_caller]
        fn send_silent(&mut self, msg: RendererMessage, fds: Vec<OwnedFd>) {
            self.seq += 1;
            let borrowed: Vec<BorrowedFd<'_>> = fds.iter().map(AsFd::as_fd).collect();
            self.broker.send_message(self.seq, &msg, &borrowed).unwrap();
        }

        fn ring_state_mut(&mut self) -> (&mut SealedMemfd, &mut usize) {
            (&mut self.ring, &mut self.ring_cursor)
        }

        fn test_outputs(&self) -> &[TestOutput] {
            &self.outputs
        }

        fn test_outputs_mut(&mut self) -> &mut Vec<TestOutput> {
            &mut self.outputs
        }
    }

    impl ThreadedDaemon<()> {
        #[track_caller]
        pub(super) fn spawn(build_id: &str) -> Self {
            Self::spawn_with_inspect(build_id, |_| {})
        }

        /// Spawns a CPU daemon, completes `RendererHello`, and configures a
        /// single `width`×`height` 144 Hz swapchain on output 1.
        #[track_caller]
        pub(super) fn cpu_output(width: u32, height: u32) -> Self {
            let mut daemon = Self::spawn("cpu-output-test");
            let (_, reply, _) = daemon.hello_raw(RENDERER_PROTOCOL_MINOR, false);
            assert!(
                matches!(reply, RendererMessage::RendererReady { .. }),
                "{reply:?}"
            );
            daemon.configure_output(1, width, height, 144_000);
            daemon
        }
    }

    impl<T: Send + 'static> ThreadedDaemon<T> {
        #[track_caller]
        pub(super) fn spawn_with_inspect(
            build_id: &str,
            inspect: impl FnOnce(&RendererServer) -> T + Send + 'static,
        ) -> Self {
            let (broker, daemon_ep) = SeqpacketEndpoint::socketpair().unwrap();
            let ring = SealedMemfd::create("seeddesk-scene-ring", SCENE_RING_BYTES, true).unwrap();
            let daemon_ring =
                SealedMemfd::map_fd(ring.try_clone_fd().unwrap(), SCENE_RING_BYTES).unwrap();
            let config = test_server_config(RenderTier::Cpu, build_id);
            let server_thread = thread::spawn(move || {
                let mut server = RendererServer::new(config, Some(daemon_ring)).unwrap();
                server.run(&daemon_ep).unwrap();
                inspect(&server)
            });
            Self {
                broker,
                ring,
                // Delta slices start at offset 64, as the broker's do.
                ring_cursor: 64,
                seq: 0,
                outputs: Vec::new(),
                server_thread,
            }
        }

        #[track_caller]
        pub(super) fn drain_and_join(mut self) -> T {
            self.post(RendererMessage::DrainAndExit);
            self.server_thread.join().unwrap()
        }
    }
}

#[cfg(test)]
mod tests {
    use seeddesk_core::renderer_protocol::{
        RENDERER_PROTOCOL_MINOR, SHM_ABGR8888_FOURCC, SHM_ARGB8888_FOURCC, SHM_XBGR8888_FOURCC,
        SHM_XRGB8888_FOURCC,
    };
    use seeddesk_scene::{
        encode_batch, CornerSpec, NodeId, NodeKind, RectF, SceneBudget, SceneDelta, SceneId,
        SceneNode,
    };

    use super::test_support::*;
    use super::*;

    /// A client buffer shown under a colour description is read with the
    /// alpha the description names; without one, or under a description the
    /// daemon does not hold, it is premultiplied, as Wayland defines. A
    /// surface registered without a client buffer keeps its registered alpha.
    #[test]
    fn client_buffers_take_their_alpha_from_their_colour_description() {
        let mut renderer =
            SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
        let buffer = SurfaceId(5);
        let scene_texture = SurfaceId(6);
        for (id, alpha) in [
            (buffer, SurfaceAlpha::Premultiplied),
            (scene_texture, SurfaceAlpha::Straight),
        ] {
            renderer
                .register_external_surface(id, 1, 1, vec![64, 0, 0, 128], alpha)
                .unwrap();
        }
        let mut surface_active_buffer = BTreeMap::new();
        surface_active_buffer.insert(buffer, 1);
        let mut client_buffers = BTreeMap::new();
        client_buffers.insert(
            1,
            ClientBufferResource::MemfdShm {
                surface_id: buffer,
                memfd: SealedMemfd::create("client-buffer", 4, true).unwrap(),
                width: 1,
                height: 1,
                stride: 4,
                layout: ShmLayout {
                    red_third: false,
                    opaque: false,
                },
                y_inverted: false,
            },
        );
        let mut source_colors = BTreeMap::new();
        source_colors.insert(
            7,
            SourceColorDescState {
                _matrix_3x3: IDENTITY_MATRIX,
                _decode_luts: None,
                premultiplied: false,
            },
        );
        let showing = |description: Option<u64>| {
            let mut tree = SceneTree::new(SceneId(1));
            for (node, surface) in [(1, buffer), (2, scene_texture)] {
                tree.upsert_node(external_surface(
                    node,
                    surface.0,
                    node,
                    [0.0, 0.0, 1.0, 1.0],
                    [0.0; 4],
                    description,
                ))
                .unwrap();
            }
            tree
        };
        for (description, expected) in [
            (Some(7), SurfaceAlpha::Straight),
            (Some(8), SurfaceAlpha::Premultiplied),
            (Some(7), SurfaceAlpha::Straight),
            (None, SurfaceAlpha::Premultiplied),
        ] {
            apply_source_alpha(
                &mut renderer,
                &showing(description),
                &source_colors,
                &surface_active_buffer,
                &client_buffers,
            );
            assert_eq!(
                renderer.external_surface_alpha(buffer),
                Some(expected),
                "{description:?}"
            );
            assert_eq!(
                renderer.external_surface_alpha(scene_texture),
                Some(SurfaceAlpha::Straight)
            );
        }
    }

    #[test]
    fn refresh_mhz_derives_exact_display_frame_budget() {
        assert_eq!(frame_budget_us_from_refresh_mhz(144_000), Some(6_944));
        assert_eq!(frame_budget_us_from_refresh_mhz(165_000), Some(6_060));
        assert_eq!(frame_budget_us_from_refresh_mhz(240_000), Some(4_166));
        assert_eq!(frame_budget_us_from_refresh_mhz(60_000), Some(16_666));
        assert_eq!(frame_budget_us_from_refresh_mhz(0), None);
    }

    #[test]
    fn end_to_end_protocol_swapchain_animation_exclusive_isolation_and_canonical_capture() {
        let mut daemon = ThreadedDaemon::spawn("test-renderer-build");

        let (reply_seq, reply_msg, _) = daemon.hello_raw(RENDERER_PROTOCOL_MINOR, true);
        assert_eq!(reply_seq, daemon.seq);
        match reply_msg {
            RendererMessage::RendererReady {
                backend,
                transport,
                fp16_linear_verified,
                build_id,
                ..
            } => {
                assert_eq!(backend, RendererBackendKind::Cpu);
                assert_eq!(transport, TransportKind::MemfdShm);
                assert!(fp16_linear_verified);
                assert_eq!(build_id, "test-renderer-build");
            }
            other => panic!("expected RendererReady, got {other:?}"),
        }

        let (width, height) = (64u32, 48u32);
        let stride = width * 4 + 16; // explicit row padding to verify stride handling
        let reply_msg = daemon.configure_output_slots(1, width, height, stride, 144_000, 3);
        assert_eq!(
            reply_msg,
            RendererMessage::OutputSwapchainReady {
                output_id: 1,
                slot_count: 3,
                accepted_transport: TransportKind::MemfdShm,
            }
        );

        let client_memfd = solid_shm_memfd([16, 16], [0, 255, 0, 255]);
        let reply_msg = daemon.register_shm_buffer(
            101,
            500,
            shm_backing(SHM_ABGR8888_FOURCC, [16, 16], 16 * 4),
            &client_memfd,
        );
        assert_eq!(
            reply_msg,
            RendererMessage::ClientBufferStatus {
                buffer_id: 101,
                ok: true,
                error: None,
                reading: Vec::new(),
            }
        );

        let batch_normal = scene_batch(
            1,
            1,
            vec![
                SceneDelta::UpsertNode(solid_box(2, [4.0, 4.0, 20.0, 20.0], [1.0, 0.0, 0.0, 1.0])),
                SceneDelta::UpsertNode(external_surface(
                    3,
                    500,
                    101,
                    [36.0, 4.0, 16.0, 16.0],
                    [0.0, 0.0, 16.0, 16.0],
                    None,
                )),
                SceneDelta::UpsertNode(solid_box(5, [4.0, 28.0, 16.0, 16.0], [0.0, 0.0, 1.0, 1.0])),
                SceneDelta::UpsertNode(opacity_fade_group(4, 5, 100_000_000)),
                SceneDelta::UpsertNode(group_node(1, vec![2, 3, 4])),
                SceneDelta::SetRoot(Some(NodeId(1))),
                SceneDelta::Commit { sequence: 1 },
            ],
        );
        let slice1 = daemon.write_batch(&batch_normal);

        // Set EncodedSrgb for exact 8-bit pixel assertions on the first frame.
        daemon.post(RendererMessage::SetOutputColor {
            output_id: 1,
            linear_mode: false,
            matrix_3x3: IDENTITY_MATRIX,
            lut_ring_slice: None,
            opacity: 1.0,
        });

        match daemon.submit(FrameRequest::new(1).at(50_000_000).slice(slice1)) {
            RendererMessage::FrameReady {
                status,
                has_active_animations,
                reused_idle_frame,
                ..
            } => {
                assert_eq!(status, FrameStatus::Rendered);
                assert!(has_active_animations);
                assert!(!reused_idle_frame);
            }
            other => panic!("expected FrameReady, got {other:?}"),
        }
        assert_eq!(daemon.pixel_in_slot(1, 0, 10, 10), [255, 0, 0, 255]);
        assert_eq!(daemon.pixel_in_slot(1, 0, 42, 10), [0, 255, 0, 255]);
        let mid_blue = daemon.pixel_in_slot(1, 0, 10, 34);
        assert!(
            (110..=145).contains(&mid_blue[2]),
            "animated blue box should be ~50% opacity at 50ms, got {mid_blue:?}"
        );

        match daemon.submit(FrameRequest::new(1).at(200_000_000).slot(1)) {
            RendererMessage::FrameReady {
                status,
                has_active_animations,
                reused_idle_frame,
                ..
            } => {
                assert_eq!(status, FrameStatus::Rendered);
                assert!(!has_active_animations);
                assert!(!reused_idle_frame);
            }
            other => panic!("expected settled FrameReady, got {other:?}"),
        }
        assert_eq!(daemon.pixel_in_slot(1, 1, 10, 34), [0, 0, 255, 255]);

        match daemon.submit(FrameRequest::new(1).at(220_000_000).slot(1)) {
            RendererMessage::FrameReady {
                status,
                reused_idle_frame,
                has_active_animations,
                damage,
                ..
            } => {
                assert_eq!(status, FrameStatus::ReusedIdle);
                assert!(reused_idle_frame);
                assert!(!has_active_animations);
                assert!(damage.is_empty());
            }
            other => panic!("expected idle FrameReady, got {other:?}"),
        }

        // Exclusive isolation proof: Normal's red box and green client surface must not bleed into
        // an empty Exclusive frame.
        match daemon.submit(
            FrameRequest::new(1)
                .at(240_000_000)
                .slot(2)
                .plane(ScenePlaneKind::Exclusive)
                .background([0.2, 0.2, 0.2, 1.0]),
        ) {
            RendererMessage::FrameReady {
                status,
                reused_idle_frame,
                ..
            } => {
                assert_eq!(status, FrameStatus::Rendered);
                assert!(!reused_idle_frame);
            }
            other => panic!("expected Exclusive FrameReady, got {other:?}"),
        }
        assert_eq!(
            daemon.pixel_in_slot(1, 2, 10, 10),
            [51, 51, 51, 255],
            "Normal-plane red box leaked into Exclusive plane!"
        );
        assert_eq!(
            daemon.pixel_in_slot(1, 2, 42, 10),
            [51, 51, 51, 255],
            "Normal-plane ExternalSurface leaked into Exclusive plane!"
        );

        // Canonical SDR capture proof: live swapchain applies linear R<->B swap + BackdropBlur
        // tint,
        // while SubmitCapture strips color LUT/screen effects and omits Exclusive plane's yellow
        // box.
        let batch_exclusive = single_node_batch(
            1 | (1u64 << 32),
            1,
            false,
            solid_box(90, [0.0, 0.0, 64.0, 48.0], [1.0, 1.0, 0.0, 1.0]),
        );
        let slice_excl = daemon.write_batch(&batch_exclusive);
        let _ = daemon.submit(
            FrameRequest::new(1)
                .at(260_000_000)
                .slot(2)
                .plane(ScenePlaneKind::Exclusive)
                .slice(slice_excl),
        );
        assert_eq!(daemon.pixel_in_slot(1, 2, 10, 10), [255, 255, 0, 255]);

        let batch_blur = scene_batch(
            1,
            2,
            vec![
                SceneDelta::UpsertNode(SceneNode::new(
                    NodeId(6),
                    NodeKind::BackdropBlur {
                        bounds: RectF::new(4.0, 4.0, 20.0, 20.0),
                        corners: [CornerSpec::Square; 4],
                        blur_radius: 4.0,
                        tint: ColorRgba([1.0, 1.0, 1.0, 0.5]),
                    },
                )),
                SceneDelta::SetChildren {
                    parent: NodeId(1),
                    children: vec![NodeId(2), NodeId(3), NodeId(4), NodeId(6)],
                },
            ],
        );
        let slice_blur = daemon.write_batch(&batch_blur);

        daemon.post(RendererMessage::SetOutputColor {
            output_id: 1,
            linear_mode: true,
            matrix_3x3: [[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]],
            lut_ring_slice: None,
            opacity: 1.0,
        });

        let _ = daemon.submit(FrameRequest::new(1).at(280_000_000).slice(slice_blur));
        let transformed_px = daemon.pixel_in_slot(1, 0, 10, 10);
        assert!(
            transformed_px[2] > transformed_px[0],
            "output color transform should swap R<->B on live swapchain, got {transformed_px:?}"
        );

        let cap_stride = width * 4;
        let cap_size = (cap_stride as usize) * (height as usize);
        let (reply_msg, capture_memfd) =
            daemon.submit_capture(1, width, height, RingSlice::EMPTY, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(
            reply_msg,
            RendererMessage::CaptureReady {
                output_id: 1,
                ok: true,
                bytes_written: cap_size as u64,
                error: None,
            }
        );
        assert_eq!(
            pixel_at(&capture_memfd, cap_stride, 10, 10),
            [255, 0, 0, 255],
            "canonical SDR capture must omit output LUT/matrix, BackdropBlur effect, and Exclusive plane"
        );
        assert_eq!(
            pixel_at(&capture_memfd, cap_stride, 42, 10),
            [0, 255, 0, 255],
            "canonical SDR capture must retain Normal-plane client surface without output LUT"
        );

        daemon.post(RendererMessage::ReleaseClientBuffer { buffer_id: 101 });
        assert_eq!(
            daemon.send(RendererMessage::Ping { nonce: 0x1234_5678 }, Vec::new()),
            RendererMessage::Pong { nonce: 0x1234_5678 }
        );
        daemon.drain_and_join();
    }

    #[test]
    fn a_colour_table_that_does_not_decode_is_refused_without_ending_the_daemon() {
        let (broker, daemon_ep) = SeqpacketEndpoint::socketpair().unwrap();
        let ring =
            SealedMemfd::create("seeddesk-scene-ring-bad-lut", SCENE_RING_BYTES, true).unwrap();
        // Bytes that are no transfer table: every channel claims zero samples.
        let garbage = RingSlice {
            offset: 64,
            len: 64,
        };
        let daemon_ring =
            SealedMemfd::map_fd(ring.try_clone_fd().unwrap(), SCENE_RING_BYTES).unwrap();
        let mut server = RendererServer::new(
            test_server_config(RenderTier::Cpu, "bad-lut-test-build"),
            Some(daemon_ring),
        )
        .unwrap();
        assert!(server
            .handle_message(
                &daemon_ep,
                1,
                RendererMessage::SetOutputColor {
                    output_id: 1,
                    linear_mode: false,
                    matrix_3x3: IDENTITY_MATRIX,
                    lut_ring_slice: Some(garbage),
                    opacity: 1.0,
                },
                Vec::new(),
            )
            .unwrap());
        assert!(server
            .handle_message(
                &daemon_ep,
                2,
                RendererMessage::SetSourceColorDescription {
                    description_id: 7,
                    matrix_3x3: IDENTITY_MATRIX,
                    lut_ring_slice: Some(garbage),
                    premultiplied: true,
                },
                Vec::new(),
            )
            .unwrap());
        // It still answers the next request.
        assert!(server
            .handle_message(
                &daemon_ep,
                3,
                RendererMessage::Ping { nonce: 9 },
                Vec::new()
            )
            .unwrap());
        let (seq, reply, _) = broker.recv_message(&seeddesk_wait::Now).unwrap().unwrap();
        assert_eq!((seq, reply), (3, RendererMessage::Pong { nonce: 9 }));
    }

    #[test]
    fn incremental_deltas_reset_exclusive_isolation_same_scene_id_and_capture_stream() {
        let mut daemon = ThreadedDaemon::spawn_with_inspect("inc-test-build", |server| {
            let normal = server
                .scene_tree(1, ScenePlaneKind::Normal)
                .expect("normal scene tree present");
            let exclusive = server
                .scene_tree(1, ScenePlaneKind::Exclusive)
                .expect("exclusive scene tree present");
            let capture = server
                .capture_tree(1)
                .expect("dedicated capture scene tree present");
            assert_eq!(normal.scene_id(), SceneId(99));
            assert_eq!(exclusive.scene_id(), SceneId(42));
            assert_eq!(capture.scene_id(), SceneId(77));
            assert_eq!(
                server.output_color_mode(1),
                Some(ColorSpaceMode::EncodedSrgb)
            );
        });

        let _ = daemon.hello_raw(RENDERER_PROTOCOL_MINOR, true);

        // SetOutputColor sent before ConfigureOutputSwapchain must be preserved via pending_output_colors.
        daemon.post(RendererMessage::SetOutputColor {
            output_id: 1,
            linear_mode: false,
            matrix_3x3: IDENTITY_MATRIX,
            lut_ring_slice: None,
            opacity: 1.0,
        });

        let (width, height) = (32u32, 32u32);
        let stride = width * 4;
        let _ = daemon.configure_output_slots(1, width, height, stride, 120_000, 2);

        let initial_normal = scene_batch(
            42,
            1,
            vec![
                SceneDelta::UpsertNode(solid_box(10, [0.0, 0.0, 16.0, 16.0], [1.0, 0.0, 0.0, 1.0])),
                SceneDelta::UpsertNode(group_node(1, vec![10])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        );
        let s1 = daemon.write_batch(&initial_normal);
        let msg = daemon.submit(FrameRequest::new(1).at(10_000_000).slice(s1));
        assert!(matches!(
            msg,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        assert_eq!(daemon.pixel_in_slot(1, 0, 4, 4), [255, 0, 0, 255]);
        assert_eq!(daemon.pixel_in_slot(1, 0, 24, 24), [0, 0, 0, 255]);

        let incremental_normal = scene_batch(
            42,
            2,
            vec![
                SceneDelta::UpsertNode(solid_box(
                    11,
                    [16.0, 16.0, 16.0, 16.0],
                    [0.0, 1.0, 0.0, 1.0],
                )),
                SceneDelta::SetChildren {
                    parent: NodeId(1),
                    children: vec![NodeId(10), NodeId(11)],
                },
            ],
        );
        let s2 = daemon.write_batch(&incremental_normal);
        let msg = daemon.submit(FrameRequest::new(1).at(20_000_000).slot(1).slice(s2));
        assert!(matches!(
            msg,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        assert_eq!(daemon.pixel_in_slot(1, 1, 4, 4), [255, 0, 0, 255]);
        assert_eq!(daemon.pixel_in_slot(1, 1, 24, 24), [0, 255, 0, 255]);

        // 3. A mismatched SceneId without Reset must be rejected without corrupting Normal.
        let bad_scene = scene_batch(555, 3, vec![SceneDelta::SetRoot(None)]);
        let s_bad = daemon.write_batch(&bad_scene);
        let msg = daemon.submit(FrameRequest::new(1).at(30_000_000).slot(1).slice(s_bad));
        assert!(matches!(
            msg,
            RendererMessage::FrameReady {
                status: FrameStatus::Rejected,
                ..
            }
        ));

        // 4. Exclusive plane using the same SceneId(42) and the same swapchain slot 0:
        //    must stay strictly isolated (only blue box, zero red/green Normal bleed).
        let exclusive_same_id = single_node_batch(
            42,
            1,
            false,
            solid_box(20, [16.0, 0.0, 16.0, 16.0], [0.0, 0.0, 1.0, 1.0]),
        );
        let s_excl = daemon.write_batch(&exclusive_same_id);
        let msg = daemon.submit(
            FrameRequest::new(1)
                .at(40_000_000)
                .plane(ScenePlaneKind::Exclusive)
                .slice(s_excl),
        );
        assert!(matches!(
            msg,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        assert_eq!(daemon.pixel_in_slot(1, 0, 4, 4), [0, 0, 0, 255]);
        assert_eq!(daemon.pixel_in_slot(1, 0, 24, 4), [0, 0, 255, 255]);

        let reset_normal = single_node_batch(
            99,
            4,
            true,
            solid_box(30, [0.0, 16.0, 16.0, 16.0], [1.0, 1.0, 1.0, 1.0]),
        );
        let s_reset = daemon.write_batch(&reset_normal);
        let _ = daemon.submit(FrameRequest::new(1).at(50_000_000).slice(s_reset));
        assert_eq!(daemon.pixel_in_slot(1, 0, 4, 4), [0, 0, 0, 255]);
        assert_eq!(daemon.pixel_in_slot(1, 0, 4, 24), [255, 255, 255, 255]);

        // 6. Dedicated incremental capture_retained_scene stream (SceneId(77)) on SubmitCapture:
        //    must persist incrementally across captures and never mutate Normal or leak Exclusive.
        let cap_reset = scene_batch(
            77,
            1,
            vec![
                SceneDelta::Reset {
                    scene_id: SceneId(77),
                },
                SceneDelta::UpsertNode(solid_box(70, [0.0, 0.0, 16.0, 16.0], [0.0, 1.0, 1.0, 1.0])),
                SceneDelta::UpsertNode(group_node(71, vec![70])),
                SceneDelta::SetRoot(Some(NodeId(71))),
            ],
        );
        let s_cap1 = daemon.write_batch(&cap_reset);
        let (msg, cap_target) =
            daemon.submit_capture(1, width, height, s_cap1, [0.0, 0.0, 0.0, 1.0]);
        assert!(matches!(
            msg,
            RendererMessage::CaptureReady { ok: true, .. }
        ));
        assert_eq!(pixel_at(&cap_target, stride, 4, 4), [0, 255, 255, 255]);
        assert_eq!(pixel_at(&cap_target, stride, 24, 24), [0, 0, 0, 255]);

        let cap_inc = scene_batch(
            77,
            2,
            vec![
                SceneDelta::UpsertNode(solid_box(
                    72,
                    [16.0, 16.0, 16.0, 16.0],
                    [1.0, 0.0, 1.0, 1.0],
                )),
                SceneDelta::SetChildren {
                    parent: NodeId(71),
                    children: vec![NodeId(70), NodeId(72)],
                },
            ],
        );
        let s_cap2 = daemon.write_batch(&cap_inc);
        let (msg, cap_target) =
            daemon.submit_capture(1, width, height, s_cap2, [0.0, 0.0, 0.0, 1.0]);
        assert!(matches!(
            msg,
            RendererMessage::CaptureReady { ok: true, .. }
        ));
        assert_eq!(pixel_at(&cap_target, stride, 4, 4), [0, 255, 255, 255]);
        assert_eq!(pixel_at(&cap_target, stride, 24, 24), [255, 0, 255, 255]);

        let (msg, cap_target) =
            daemon.submit_capture(1, width, height, RingSlice::EMPTY, [0.0, 0.0, 0.0, 1.0]);
        assert!(matches!(
            msg,
            RendererMessage::CaptureReady { ok: true, .. }
        ));
        assert_eq!(pixel_at(&cap_target, stride, 4, 4), [0, 255, 255, 255]);
        assert_eq!(pixel_at(&cap_target, stride, 24, 24), [255, 0, 255, 255]);

        daemon.drain_and_join();
    }

    #[test]
    fn gpu_scene_retained_payloads_render_and_capture_actual_pixels_end_to_end() {
        use seeddesk_core::desktop_protocol::{GpuScene, RetainedScenePayload};

        let mut daemon = ThreadedDaemon::spawn("gpu-scene-payload-test");
        let _ = daemon.hello_raw(RENDERER_PROTOCOL_MINOR, false);

        let (width, height) = (32u32, 32u32);
        let stride = width * 4;
        daemon.configure_output(7, width, height, 165_000);

        // Build real `GpuScene` carrying `retained_scene` and `capture_retained_scene`
        // opaque `RetainedScenePayload::delta_bytes`, matching the broker <-> desktop wire contract.
        let reset_batch = scene_batch(
            700,
            1,
            vec![
                SceneDelta::Reset {
                    scene_id: SceneId(700),
                },
                SceneDelta::UpsertNode(solid_box(2, [2.0, 2.0, 12.0, 12.0], [1.0, 0.5, 0.0, 1.0])),
                SceneDelta::UpsertNode(group_node(1, vec![2])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        );
        let capture_batch = single_node_batch(
            701,
            1,
            true,
            solid_box(5, [0.0, 0.0, 32.0, 32.0], [0.0, 0.5, 1.0, 1.0]),
        );

        let gpu_scene = GpuScene {
            retained_scene: Some(RetainedScenePayload {
                scene_id: 700,
                revision: 1,
                is_full_reset: true,
                has_active_animations: false,
                delta_bytes: Arc::from(
                    encode_batch(&reset_batch, &SceneBudget::default()).unwrap(),
                ),
            }),
            capture_retained_scene: Some(RetainedScenePayload {
                scene_id: 701,
                revision: 1,
                is_full_reset: true,
                has_active_animations: false,
                delta_bytes: Arc::from(
                    encode_batch(&capture_batch, &SceneBudget::default()).unwrap(),
                ),
            }),
            ..GpuScene::default()
        };

        let retained = gpu_scene.retained_scene.as_ref().unwrap();
        retained.validate().unwrap();
        let slice = daemon.write_bytes(&retained.delta_bytes);

        let msg = daemon.submit(
            FrameRequest::new(7)
                .at(6_060_606)
                .slice(slice)
                .pointer([12.0, 12.0], [0.0, 0.0]),
        );
        assert!(matches!(
            msg,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        let orange = daemon.pixel(7, 6, 6);
        assert_eq!(orange[0], 255);
        assert!(
            (126..=130).contains(&orange[1]),
            "expected ~0.5 green, got {orange:?}"
        );
        assert_eq!(orange[2], 0);
        assert_eq!(orange[3], 255);

        let capture_payload = gpu_scene.capture_retained_scene.as_ref().unwrap();
        capture_payload.validate().unwrap();
        let cap_slice = daemon.write_bytes(&capture_payload.delta_bytes);
        let (msg, cap_memfd) =
            daemon.submit_capture(7, width, height, cap_slice, [0.0, 0.0, 0.0, 1.0]);
        assert!(matches!(
            msg,
            RendererMessage::CaptureReady { ok: true, .. }
        ));
        let sky = pixel_at(&cap_memfd, stride, 16, 16);
        assert_eq!(sky[0], 0);
        assert!(
            (126..=130).contains(&sky[1]),
            "expected ~0.5 green, got {sky:?}"
        );
        assert_eq!(sky[2], 255);
        assert_eq!(sky[3], 255);

        daemon.drain_and_join();
    }

    #[test]
    fn initialize_renderer_shares_single_vulkan_device_when_dmabuf_is_available() {
        let server = RendererServer::new(RendererServerConfig::default(), None).unwrap();
        let init = server
            .initialize_renderer(TransportKind::DmaBufSyncFile, true, false)
            .expect("initialize_renderer must succeed");
        assert!(!init.device_identity.is_empty());
        if let Some(ctx) = init.dmabuf_ctx {
            assert_eq!(init.transport, TransportKind::DmaBufSyncFile);
            assert_eq!(init.renderer.active_tier(), RenderTier::Vulkan);
            assert!(Arc::ptr_eq(
                init.renderer
                    .shared_vulkan_device()
                    .expect("Vulkan renderer must expose shared device"),
                &ctx.shared_device(),
            ));
            assert!(Arc::ptr_eq(
                init.renderer
                    .shared_vulkan_queue()
                    .expect("Vulkan renderer must expose shared queue"),
                &ctx.shared_queue(),
            ));
        } else {
            assert_eq!(init.transport, TransportKind::MemfdShm);
        }
    }

    #[test]
    fn collect_client_dmabuf_images_handles_empty_and_memfd_surfaces_cleanly() {
        let mut tree = SceneTree::new(SceneId(808));
        tree.upsert_node(external_surface(
            1,
            500,
            101,
            [0.0, 0.0, 16.0, 16.0],
            [0.0, 0.0, 16.0, 16.0],
            None,
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();

        let memfd = SealedMemfd::create("client-shm-collect", 64, true).unwrap();
        let mut client_buffers = BTreeMap::new();
        client_buffers.insert(
            101u64,
            ClientBufferResource::MemfdShm {
                surface_id: SurfaceId(500),
                memfd,
                width: 4,
                height: 4,
                stride: 16,
                layout: ShmLayout {
                    red_third: false,
                    opaque: false,
                },
                y_inverted: false,
            },
        );
        let mut surface_active_buffer = BTreeMap::new();
        surface_active_buffer.insert(SurfaceId(500), 101u64);

        let images = collect_client_dmabuf_images(&tree, &surface_active_buffer, &client_buffers);
        assert!(images.is_empty());
    }

    /// Tests wl_shm format byte orders (ARGB8888/XRGB8888 are blue-first) and that X-format zero
    /// padding stays opaque;
    /// unreadable formats are refused rather than misdrawn.
    #[test]
    fn shared_memory_client_buffers_are_drawn_in_the_colours_their_format_means() {
        let mut daemon = ThreadedDaemon::cpu_output(16, 4);
        // The same opaque red in each format's own byte order; each padding
        // byte holds something other than 255.
        let buffers = [
            (SHM_ARGB8888_FOURCC, [0, 0, 255, 255]),
            (SHM_XRGB8888_FOURCC, [0, 0, 255, 0]),
            (SHM_ABGR8888_FOURCC, [255, 0, 0, 255]),
            (SHM_XBGR8888_FOURCC, [255, 0, 0, 7]),
        ];
        let mut memfds = Vec::new();
        let mut deltas = Vec::new();
        for (index, (fourcc, pixel)) in buffers.into_iter().enumerate() {
            let memfd = solid_shm_memfd([4, 4], pixel);
            let surface_id = 1000 + index as u64;
            let msg = daemon.register_shm_buffer(
                surface_id,
                surface_id,
                shm_backing(fourcc, [4, 4], 16),
                &memfd,
            );
            assert_eq!(
                msg,
                RendererMessage::ClientBufferStatus {
                    buffer_id: surface_id,
                    ok: true,
                    error: None,
                    reading: Vec::new(),
                },
                "fourcc {fourcc:#010x}"
            );
            memfds.push(memfd);
            deltas.push(SceneDelta::UpsertNode(external_surface(
                2 + index as u64,
                surface_id,
                surface_id,
                [4.0 * index as f32, 0.0, 4.0, 4.0],
                [0.0, 0.0, 4.0, 4.0],
                None,
            )));
        }
        deltas.push(SceneDelta::UpsertNode(auto_group_node(1, (2..6).collect())));
        deltas.push(SceneDelta::SetRoot(Some(NodeId(1))));
        let batch = scene_batch(1, 1, deltas);
        let slice = daemon.write_batch(&batch);
        let msg = daemon.submit(FrameRequest::new(1).at(10_000_000).slice(slice));
        assert!(
            matches!(
                msg,
                RendererMessage::FrameReady {
                    status: FrameStatus::Rendered,
                    ..
                }
            ),
            "{msg:?}"
        );
        for (index, (fourcc, _)) in buffers.into_iter().enumerate() {
            assert_eq!(
                daemon.pixel(1, 4 * index as u32 + 2, 2),
                [255, 0, 0, 255],
                "fourcc {fourcc:#010x} is drawn in another colour"
            );
        }

        // A two-byte format is refused, never read as four-byte pixels.
        let unread = SealedMemfd::create("shm-unread-format", 64, true).unwrap();
        let msg = daemon.register_shm_buffer(
            2000,
            2000,
            shm_backing(u32::from_le_bytes(*b"RG16"), [4, 4], 16),
            &unread,
        );
        assert!(
            matches!(
                &msg,
                RendererMessage::ClientBufferStatus {
                    buffer_id: 2000,
                    ok: false,
                    error: Some(error),
                    ..
                } if error.contains("not read")
            ),
            "{msg:?}"
        );

        daemon.drain_and_join();
        drop(memfds);
    }

    /// A shared memfd the renderer keeps mapped must be sealed against
    /// shrinking: one its writer could still shrink would leave the mapping
    /// over unbacked pages, and the next read would kill the renderer for
    /// every client. Refusing it leaves the renderer serving.
    #[test]
    fn shm_buffers_not_sealed_against_resizing_are_refused() {
        let mut daemon = ThreadedDaemon::cpu_output(16, 16);
        let backing = shm_backing(SHM_ABGR8888_FOURCC, [4, 4], 16);

        let unsealed_pixels = SealedMemfd::create("unsealed-client-shm", 4 * 4 * 4, false).unwrap();
        let msg = daemon.register_shm_buffer(77, 902, backing.clone(), &unsealed_pixels);
        let RendererMessage::ClientBufferStatus {
            buffer_id: 77,
            ok: false,
            error: Some(error),
            ..
        } = msg
        else {
            panic!("an unsealed MemfdShm client buffer must be refused, got {msg:?}");
        };
        assert!(error.contains("sealed against shrinking"), "{error}");

        // The same request with a sealed memfd is accepted.
        let sealed_pixels = SealedMemfd::create("sealed-client-shm", 4 * 4 * 4, true).unwrap();
        let msg = daemon.register_shm_buffer(78, 902, backing, &sealed_pixels);
        assert_eq!(
            msg,
            RendererMessage::ClientBufferStatus {
                buffer_id: 78,
                ok: true,
                error: None,
                reading: Vec::new(),
            }
        );

        daemon.drain_and_join();
    }
}

#[cfg(test)]
mod theme_switch_tests {
    use seeddesk_core::renderer_protocol::RENDERER_PROTOCOL_MINOR;
    use seeddesk_render::pass3d::MATERIAL_PASS_PRELUDE_WGSL;
    use seeddesk_render::theme_bundle::{
        bundle_file_sha256, derive_bundle_shader_id, BundleAsset, BundleAssetKind, BundleMaterial,
        BundleMaterialRole, BundleWasmModule, InMemoryAssetSource, Theme, ThemeBundleLoader,
        ThemeBundleSpec, WasmDecorationLayer, WasmOriginPolicy, WasmTrustContext, BUNDLE_SCHEMA,
    };
    use seeddesk_scene::{PositionedGlyph, RectF, SceneDeltaBatch, ShownLine};

    use super::test_support::*;
    use super::*;

    /// A theme module whose `tick` draws one 20×20 background box through
    /// `seeddesk_theme_v1::emit_sdf_box`.
    const ONE_BOX_MODULE: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x13, 0x02, 0x60, 0x0b, 0x7e, 0x7d,
        0x7d, 0x7d, 0x7d, 0x7d, 0x7d, 0x7d, 0x7d, 0x7d, 0x7f, 0x01, 0x7e, 0x60, 0x00, 0x00, 0x02,
        0x22, 0x01, 0x11, 0x73, 0x65, 0x65, 0x64, 0x64, 0x65, 0x73, 0x6b, 0x5f, 0x74, 0x68, 0x65,
        0x6d, 0x65, 0x5f, 0x76, 0x31, 0x0c, 0x65, 0x6d, 0x69, 0x74, 0x5f, 0x73, 0x64, 0x66, 0x5f,
        0x62, 0x6f, 0x78, 0x00, 0x00, 0x03, 0x02, 0x01, 0x01, 0x07, 0x08, 0x01, 0x04, 0x74, 0x69,
        0x63, 0x6b, 0x00, 0x01, 0x0a, 0x38, 0x01, 0x36, 0x00, 0x42, 0x00, 0x43, 0x00, 0x00, 0x00,
        0x00, 0x43, 0x00, 0x00, 0x00, 0x00, 0x43, 0x00, 0x00, 0xa0, 0x41, 0x43, 0x00, 0x00, 0xa0,
        0x41, 0x43, 0x00, 0x00, 0x00, 0x40, 0x43, 0x00, 0x00, 0x80, 0x3f, 0x43, 0x00, 0x00, 0x00,
        0x3f, 0x43, 0x00, 0x00, 0x00, 0x00, 0x43, 0x00, 0x00, 0x80, 0x3f, 0x41, 0x00, 0x10, 0x00,
        0x1a, 0x0b,
    ];

    const SIZE: u32 = 32;

    fn glow_wgsl() -> String {
        format!(
            "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    return load_input0(v.position.xy) + mp.params[0];
}}
"
        )
    }

    /// The material `glow` in `role`: a simulation runs its own ping-pong
    /// target, which no other role may name.
    fn glow_material(wgsl_path: &str, wgsl: &str, role: BundleMaterialRole) -> BundleMaterial {
        BundleMaterial {
            id: "glow".to_owned(),
            role,
            wgsl_path: wgsl_path.to_owned(),
            sha256: bundle_file_sha256(wgsl.as_bytes()),
            ping_pong_id: (role == BundleMaterialRole::PingPongSim).then_some(1),
            quality_cost: 1,
            kept_under_reduce_motion: false,
        }
    }

    #[track_caller]
    fn prepare_theme_bundle(
        name: &str,
        trust: WasmTrustContext,
        module: Option<&[u8]>,
        layers: Vec<WasmDecorationLayer>,
        material: Option<BundleMaterialRole>,
    ) -> PreparedThemeBundle {
        let wgsl = glow_wgsl();
        let mut source = InMemoryAssetSource::new();
        source.insert("glow.wgsl", wgsl.as_bytes().to_vec());
        if let Some(module) = module {
            source.insert("decor.wasm", module.to_vec());
        }
        let mut theme = Theme::original();
        theme.name = name.to_owned();
        theme.label = name.to_owned();
        theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: Vec::new(),
            materials: material
                .map(|role| glow_material("glow.wgsl", &wgsl, role))
                .into_iter()
                .collect(),
            wasm: module.map(|module| BundleWasmModule {
                path: "decor.wasm".to_owned(),
                sha256: bundle_file_sha256(module),
                max_fuel_per_frame: 500_000,
                max_memory_bytes: 1024 * 1024,
                origin: WasmOriginPolicy::BuiltIn,
                allowed_layers: layers,
            }),
        });
        let worker = ShaderCompileWorker::new(seeddesk_render::wgsl::ShaderCompileWorkerConfig {
            worker_threads: 1,
            ..seeddesk_render::wgsl::ShaderCompileWorkerConfig::default()
        })
        .unwrap();
        let mut probe =
            SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
        ThemeBundleLoader::prepare(theme, trust, &source, &worker, &mut probe).unwrap()
    }

    #[track_caller]
    pub(super) fn prepared(name: &str) -> PreparedThemeBundle {
        prepared_with(
            name,
            ONE_BOX_MODULE,
            vec![WasmDecorationLayer::Background],
            true,
        )
    }

    #[track_caller]
    fn prepared_with(
        name: &str,
        module: &[u8],
        layers: Vec<WasmDecorationLayer>,
        with_material: bool,
    ) -> PreparedThemeBundle {
        prepare_theme_bundle(
            name,
            WasmTrustContext::BuiltInTheme,
            Some(module),
            layers,
            with_material.then_some(BundleMaterialRole::ScreenPost),
        )
    }

    /// A theme `name` from an external repository whose commit the person
    /// has not approved, bringing one material, `glow`, in `role`, whose CPU
    /// stand-in adds red, and no module.
    #[track_caller]
    fn prepared_external(name: &str, role: BundleMaterialRole) -> PreparedThemeBundle {
        prepare_theme_bundle(name, LEAST_TRUST, None, Vec::new(), Some(role))
    }

    #[track_caller]
    pub(super) fn prepared_external_screen_post(name: &str) -> PreparedThemeBundle {
        prepared_external(name, BundleMaterialRole::ScreenPost)
    }

    #[track_caller]
    fn harness() -> RendererTestHarness {
        RendererTestHarness::theme(SIZE)
    }

    #[test]
    fn a_staged_theme_waits_for_the_next_frame_and_goes_live_on_that_vblank_alone() {
        let mut harness = harness();
        harness.theme_frame(ScenePlaneKind::Normal, false);
        let glow = derive_bundle_shader_id("aurora", "glow");

        harness
            .server
            .stage_prepared_theme_bundle(prepared("aurora"));
        assert_eq!(harness.server.active_theme_generation(), 0);
        assert_eq!(harness.server.active_theme_name(), None);
        assert!(harness.server.last_theme_switch().is_none());
        assert!(!harness.renderer().material_shaders().contains(glow));

        let vblank = harness.theme_frame(ScenePlaneKind::Normal, false);
        assert_eq!(harness.server.active_theme_generation(), 1);
        assert_eq!(harness.server.active_theme_name(), Some("aurora"));
        let receipt = harness.server.last_theme_switch().unwrap();
        assert_eq!(receipt.vblank_seq, vblank);
        assert_eq!(receipt.materials_installed, 1);
        assert!(receipt.has_sandbox);
        assert!(harness.renderer().material_shaders().contains(glow));
        // The module, started on that vblank, draws from the next frame.
        assert!(harness.server.last_theme_decorations().is_none());
        harness.theme_frame(ScenePlaneKind::Normal, false);
        let tick = harness.server.last_theme_decorations().unwrap();
        assert_eq!(tick.decorations.len(), 1, "{:?}", tick.stats);

        harness.theme_frame(ScenePlaneKind::Normal, false);
        assert_eq!(harness.server.active_theme_generation(), 1);
        assert_eq!(
            harness.server.last_theme_switch().unwrap().vblank_seq,
            vblank
        );

        harness
            .server
            .stage_prepared_theme_bundle(prepared("borealis"));
        let next = harness.theme_frame(ScenePlaneKind::Normal, false);
        assert_eq!(harness.server.active_theme_generation(), 2);
        assert_eq!(harness.server.active_theme_name(), Some("borealis"));
        assert_eq!(harness.server.last_theme_switch().unwrap().vblank_seq, next);
        assert!(!harness.renderer().material_shaders().contains(glow));
        assert!(harness
            .renderer()
            .material_shaders()
            .contains(derive_bundle_shader_id("borealis", "glow")));
    }

    #[test]
    fn an_exclusive_plane_never_runs_the_theme_module() {
        let mut harness = harness();
        harness
            .server
            .stage_prepared_theme_bundle(prepared("aurora"));
        harness.theme_frame(ScenePlaneKind::Exclusive, false);
        // The theme goes live on an exclusive frame too, but its module
        // does not run there.
        assert_eq!(harness.server.active_theme_generation(), 1);
        let locked = harness.server.last_theme_decorations().unwrap();
        assert!(locked.decorations.is_empty());
        assert_eq!(locked.fuel_used, 0);
        assert!(locked.stats.suppressed_by_exclusive_plane);

        // The first ordinary frame asks the module for its decorations,
        // which the next one draws.
        harness.theme_frame(ScenePlaneKind::Normal, false);
        assert!(harness.server.last_theme_decorations().is_none());
        harness.theme_frame(ScenePlaneKind::Normal, false);
        let normal = harness.server.last_theme_decorations().unwrap();
        assert_eq!(normal.decorations.len(), 1);
        assert!(normal.fuel_used > 0);

        // The person's High contrast takes the decorations away on its
        // first frame and reaches the module through it, which then runs no
        // more.
        harness.theme_frame(ScenePlaneKind::Normal, true);
        let high_contrast = harness.server.last_theme_decorations().unwrap();
        assert!(high_contrast.decorations.is_empty());
        harness.theme_frame(ScenePlaneKind::Normal, true);
        let high_contrast = harness.server.last_theme_decorations().unwrap();
        assert!(high_contrast.decorations.is_empty());
        assert_eq!(high_contrast.fuel_used, 0);

        harness.theme_frame(ScenePlaneKind::Exclusive, false);
        let locked = harness.server.last_theme_decorations().unwrap();
        assert!(locked.decorations.is_empty());
        assert_eq!(locked.fuel_used, 0);
    }

    /// One `seeddesk_theme_v1::emit_sdf_box` call: a top-level box at
    /// `(x, y, w, h)` with square corners, filled with opaque `rgb`, on
    /// `layer` (0 background, 1 window chrome, 2 ambient foreground).
    struct ModuleBox {
        rect: [f32; 4],
        rgb: [f32; 3],
        layer: i32,
    }

    // Wasm parameter signatures for host theme imports:
    // emit_sdf_box(i64 parent, f32 ×9, i32 layer) -> i64
    const EMIT_SDF_BOX_PARAMS: &[u8] = &[
        0x7e, 0x7d, 0x7d, 0x7d, 0x7d, 0x7d, 0x7d, 0x7d, 0x7d, 0x7d, 0x7f,
    ];
    // emit_material_pass(i64 parent, i64 shader, f32 ×8, i64 simulation, i32 layer) -> i64
    const EMIT_MATERIAL_PASS_PARAMS: &[u8] = &[
        0x7e, 0x7e, 0x7d, 0x7d, 0x7d, 0x7d, 0x7d, 0x7d, 0x7d, 0x7d, 0x7e, 0x7f,
    ];

    fn uleb(mut value: usize, out: &mut Vec<u8>) {
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }

    fn section(id: u8, contents: &[u8], out: &mut Vec<u8>) {
        out.push(id);
        uleb(contents.len(), out);
        out.extend_from_slice(contents);
    }

    fn push_f32s(out: &mut Vec<u8>, values: &[f32]) {
        for value in values {
            out.push(0x43);
            out.extend(value.to_le_bytes());
        }
    }

    /// Encodes a minimal WebAssembly module importing `imports` from
    /// `"seeddesk_theme_v1"` and exporting `tick() -> ()` (type index 1) with
    /// instruction sequence `body` (0 locals; trailing `end` added).
    fn wasm_tick_module(types: &[(&[u8], &[u8])], imports: &[(&[u8], u8)], body: &[u8]) -> Vec<u8> {
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        let mut type_sec = Vec::new();
        uleb(types.len(), &mut type_sec);
        for &(params, results) in types {
            type_sec.push(0x60);
            uleb(params.len(), &mut type_sec);
            type_sec.extend_from_slice(params);
            uleb(results.len(), &mut type_sec);
            type_sec.extend_from_slice(results);
        }
        section(1, &type_sec, &mut module);

        let mut import_sec = Vec::new();
        uleb(imports.len(), &mut import_sec);
        for &(name, ty) in imports {
            for part in [&b"seeddesk_theme_v1"[..], name] {
                uleb(part.len(), &mut import_sec);
                import_sec.extend_from_slice(part);
            }
            import_sec.extend([0x00, ty]);
        }
        section(2, &import_sec, &mut module);
        section(3, &[0x01, 0x01], &mut module);
        section(
            7,
            &[
                0x01,
                0x04,
                b't',
                b'i',
                b'c',
                b'k',
                0x00,
                imports.len() as u8,
            ],
            &mut module,
        );

        let mut code = vec![0x01];
        uleb(body.len() + 2, &mut code);
        code.push(0x00);
        code.extend_from_slice(body);
        code.push(0x0b);
        section(10, &code, &mut module);
        module
    }

    #[track_caller]
    fn padded_module(base: &[u8], extra_bytes: usize) -> Vec<u8> {
        assert!(
            extra_bytes >= 4,
            "padded_module custom section header requires at least 4 bytes"
        );
        let mut module = base.to_vec();
        let mut padding = vec![3];
        padding.extend_from_slice(b"pad");
        padding.resize(extra_bytes, 0);
        section(0, &padding, &mut module);
        module
    }

    fn boxes_module(boxes: &[ModuleBox]) -> Vec<u8> {
        let mut body = Vec::new();
        for item in boxes {
            body.extend([0x42, 0x00]);
            let [x, y, w, h] = item.rect;
            let [r, g, b] = item.rgb;
            push_f32s(&mut body, &[x, y, w, h, 0.0, r, g, b, 1.0]);
            body.extend([0x41, item.layer as u8, 0x10, 0x00, 0x1a]);
        }
        wasm_tick_module(
            &[(EMIT_SDF_BOX_PARAMS, &[0x7e]), (&[], &[])],
            &[(b"emit_sdf_box", 0)],
            &body,
        )
    }

    /// A theme module whose `tick` draws one background box at the origin,
    /// `1 + host_dt_ms()` pixels wide and one high.
    fn interval_module() -> Vec<u8> {
        let mut body = vec![0x42, 0x00];
        push_f32s(&mut body, &[0.0, 0.0, 1.0]);
        body.extend([0x10, 0x01, 0x92]); // call host_dt_ms; f32.add
        push_f32s(&mut body, &[1.0, 0.0, 1.0, 1.0, 1.0, 1.0]);
        body.extend([0x41, 0x00, 0x10, 0x00, 0x1a]);
        wasm_tick_module(
            // Type 2: host_dt_ms() -> f32 (0x7d)
            &[(EMIT_SDF_BOX_PARAMS, &[0x7e]), (&[], &[]), (&[], &[0x7d])],
            &[(b"emit_sdf_box", 0), (b"host_dt_ms", 2)],
            &body,
        )
    }

    /// A module drawing one 1×1 Background box at the origin every tick
    /// until its frame time reaches `stop_at_ms`, where it traps.
    fn module_trapping_at(stop_at_ms: f64) -> Vec<u8> {
        // call host_time_ms; f64.const stop_at_ms; f64.ge; if unreachable end
        let mut body = vec![0x10, 0x01, 0x44];
        body.extend(stop_at_ms.to_le_bytes());
        body.extend([0x66, 0x04, 0x40, 0x00, 0x0b, 0x42, 0x00]);
        push_f32s(&mut body, &[0.0, 0.0, 1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0]);
        body.extend([0x41, 0x00, 0x10, 0x00, 0x1a]);
        wasm_tick_module(
            // Type 2: host_time_ms() -> f64 (0x7c)
            &[(EMIT_SDF_BOX_PARAMS, &[0x7e]), (&[], &[]), (&[], &[0x7c])],
            &[(b"emit_sdf_box", 0), (b"host_time_ms", 2)],
            &body,
        )
    }

    /// Two-output-wide desktop tree with a screen-post pass adding red at alpha (and optional
    /// dialog anchor):
    /// granted screen input shows underlying content + red; blind draws red alone (invisible at
    /// alpha 0).
    fn screen_post_desktop(
        sequence: u64,
        theme: &str,
        dialog: Option<[f32; 4]>,
        alpha: f32,
    ) -> SceneDeltaBatch {
        screen_post_desktop_with(
            sequence,
            theme,
            dialog.map(|plate| (seeddesk_scene::DIALOG_CONTROL_ROLE, plate)),
            alpha,
        )
    }

    fn screen_post_desktop_with(
        sequence: u64,
        theme: &str,
        anchor: Option<(&str, [f32; 4])>,
        alpha: f32,
    ) -> SceneDeltaBatch {
        let mut uniforms = [0.0f32; 16];
        uniforms[0] = 0.5;
        uniforms[3] = alpha;
        let pass = SceneNode::new(
            NodeId(2),
            NodeKind::MaterialPass {
                bounds: RectF::new(0.0, 0.0, 64.0, 32.0),
                shader_id: derive_bundle_shader_id(theme, "glow"),
                uniforms,
                inputs: vec![MaterialInput::Backdrop],
                ping_pong_id: None,
                quality_cost: 1,
            },
        );
        let mut deltas = vec![SceneDelta::UpsertNode(pass)];
        let mut children = vec![2];
        if let Some((role, [x, y, w, h])) = anchor {
            deltas.push(SceneDelta::UpsertNode(SceneNode::new(
                NodeId(3),
                NodeKind::ControlAnchorNode {
                    control_id: "dialog:authentication:0".into(),
                    role: role.into(),
                    name: "Password prompt".into(),
                    bounds: RectF::new(x, y, w, h),
                    source: None,
                },
            )));
            children.push(3);
        }
        deltas.push(SceneDelta::UpsertNode(group_node(1, children)));
        deltas.push(SceneDelta::SetRoot(Some(NodeId(1))));
        scene_batch(1, sequence, deltas)
    }

    #[test]
    fn an_external_screen_overlay_goes_off_on_the_output_showing_a_seeddesk_dialog_or_card() {
        // Commit approval only gates the module, not overlays, and screen-read grants change
        // nothing here:
        // screen overlays disable over SeedDesk dialogs/cards regardless of approval or sighted
        // grant.
        for approved in [false, true] {
            for sighted in [false, true] {
                overlay_goes_off_over_a_dialog_or_card(WasmTrustContext::for_repository_theme(
                    false,
                    approved.then(|| ModuleDigest::new([7; 32])),
                    sighted,
                ));
            }
        }
    }

    #[track_caller]
    fn overlay_goes_off_over_a_dialog_or_card(trust: WasmTrustContext) {
        let mut harness = harness();
        harness.configure_output(2, SIZE, SIZE, 60_000);
        harness.viewport(2, f32::from(SIZE as u16), 100);
        // Both outputs must adopt the shared desktop before forwarding
        // empty refreshes. Otherwise output 2 would keep its empty scene.
        let desktop = screen_post_desktop(1, "veil", None, 1.0);
        for output in [1, 2] {
            assert_eq!(
                harness.frame(output, ScenePlaneKind::Normal, Some(&desktop)),
                FrameStatus::Rendered
            );
        }
        let plain = harness.pixel(1, 20, 20);
        let mut veil = prepared_external_screen_post("veil");
        veil.trust = trust;
        harness.server.stage_prepared_theme_bundle(veil);
        harness.theme_frame(ScenePlaneKind::Normal, false);
        let overlaid = harness.pixel(1, 20, 20);
        assert_ne!(overlaid, plain, "the overlay draws while nothing asks");
        assert!(!harness.renderer().accessibility().screen_effects_off);

        // A password prompt on the first display: the very frame showing it
        // draws without the overlay there.
        harness.theme_frame_with(
            ScenePlaneKind::Normal,
            false,
            Some(&screen_post_desktop(
                2,
                "veil",
                Some([2.0, 2.0, 10.0, 10.0]),
                1.0,
            )),
        );
        assert!(harness.renderer().accessibility().screen_effects_off);
        assert_eq!(harness.pixel(1, 20, 20), plain);
        // The other display keeps its effects but cannot see where the
        // answer is being given.
        harness.theme_frame_of(2, 3_000_000_000);
        assert!(glow_marks(&harness).1);
        assert_eq!(harness.pixel(2, 20, 20), overlaid);
        assert!(!harness.renderer().accessibility().screen_effects_off);

        harness.theme_frame_with(
            ScenePlaneKind::Normal,
            false,
            Some(&screen_post_desktop(3, "veil", None, 1.0)),
        );
        assert!(!harness.renderer().accessibility().screen_effects_off);
        assert_eq!(harness.pixel(1, 20, 20), overlaid);
        let mut card = surface_placement(
            51,
            0,
            [40.0, 2.0, 12.0, 12.0],
            CompositedSurfaceLayer::Window,
            false,
        );
        card.shows_host_card = true;
        harness.surfaces(2, ScenePlaneKind::Normal, false, vec![card.clone()]);
        harness.theme_frame_of(2, 3_016_666_667);
        assert_eq!(harness.pixel(2, 20, 20), plain);
        assert!(harness.renderer().accessibility().screen_effects_off);
        harness.host_card_shown = true;
        harness.present_at(ScenePlaneKind::Normal, NO_A11Y, None, [4.0, 5.0]);
        assert!(glow_marks(&harness).1);
        assert!(!harness.renderer().accessibility().screen_effects_off);
        harness.host_card_shown = false;

        card.shows_host_card = false;
        harness.surfaces(2, ScenePlaneKind::Normal, false, vec![card]);
        harness.theme_frame_of(2, 3_033_333_333);
        assert_eq!(harness.pixel(2, 20, 20), overlaid);
        assert!(!harness.renderer().accessibility().screen_effects_off);
    }

    /// A theme module whose `tick` draws the material `shader` over the whole
    /// output, in opaque green, on the background layer.
    #[track_caller]
    fn material_module(shader: ShaderId) -> Vec<u8> {
        let mut body = vec![0x42, 0x00, 0x42];
        let mut id = i64::try_from(shader.0).expect("a bundle's shader ids are positive");
        loop {
            let byte = (id & 0x7f) as u8;
            id >>= 7;
            if id == 0 && byte & 0x40 == 0 {
                body.push(byte);
                break;
            }
            body.push(byte | 0x80);
        }
        let size = SIZE as f32;
        push_f32s(&mut body, &[0.0, 0.0, size, size, 0.0, 1.0, 0.0, 1.0]);
        body.extend([0x42, 0x00, 0x41, 0x00, 0x10, 0x00, 0x1a]);
        wasm_tick_module(
            &[(EMIT_MATERIAL_PASS_PARAMS, &[0x7e]), (&[], &[])],
            &[(b"emit_material_pass", 0)],
            &body,
        )
    }

    /// A module may draw its bundle's screen-post material itself; over a
    /// SeedDesk dialog that goes off with the theme's own.
    #[test]
    fn an_external_modules_own_screen_overlay_goes_off_over_a_dialog_too() {
        let module = material_module(derive_bundle_shader_id("veil", "glow"));
        let mut harness = harness();
        harness.theme_frame_with(
            ScenePlaneKind::Normal,
            false,
            Some(&screen_post_desktop(1, "veil", None, 0.0)),
        );
        let plain = harness.pixel(1, 20, 20);
        let mut veil = prepared_with("veil", &module, vec![WasmDecorationLayer::Background], true);
        veil.trust = WasmTrustContext::for_repository_theme(
            false,
            ModuleDigest::parse(&bundle_file_sha256(&module)),
            false,
        );
        harness.server.stage_prepared_theme_bundle(veil);
        for _ in 0..2 {
            harness.theme_frame(ScenePlaneKind::Normal, false);
        }
        assert_eq!(
            harness
                .server
                .last_theme_decorations()
                .unwrap()
                .decorations
                .len(),
            1,
            "the module draws its material"
        );
        assert_ne!(harness.pixel(1, 20, 20)[1], plain[1]);
        harness.theme_frame_with(
            ScenePlaneKind::Normal,
            false,
            Some(&screen_post_desktop(
                2,
                "veil",
                Some([2.0, 2.0, 10.0, 10.0]),
                0.0,
            )),
        );
        assert_eq!(harness.pixel(1, 20, 20), plain);
        harness.theme_frame_with(
            ScenePlaneKind::Normal,
            false,
            Some(&screen_post_desktop(3, "veil", None, 0.0)),
        );
        assert_ne!(harness.pixel(1, 20, 20)[1], plain[1]);
    }

    fn glow_marks(harness: &RendererTestHarness) -> (bool, bool) {
        let glow = harness
            .server
            .theme_switcher
            .active_bundle()
            .unwrap()
            .materials[0]
            .shader_id;
        let shader = harness.renderer().material_shaders().get(glow).unwrap();
        (shader.screen_blind, shader.pointer_blind)
    }

    #[test]
    fn an_external_themes_materials_draw_blind_unless_it_may_see_the_screen() {
        for role in [
            BundleMaterialRole::ScreenPost,
            BundleMaterialRole::SurfaceMaterial,
            BundleMaterialRole::PingPongSim,
        ] {
            let screen_post = role == BundleMaterialRole::ScreenPost;
            for (trust, marks) in [
                (LEAST_TRUST, (screen_post, true)),
                (
                    WasmTrustContext::for_repository_theme(false, None, true),
                    (false, false),
                ),
                (
                    WasmTrustContext::for_repository_theme(true, None, false),
                    (false, false),
                ),
            ] {
                let mut harness = harness();
                harness.theme_frame(ScenePlaneKind::Normal, false);
                let mut bundle = prepared_external("veil", role);
                bundle.trust = trust;
                harness.server.stage_prepared_theme_bundle(bundle);
                harness.theme_frame(ScenePlaneKind::Normal, false);
                assert_eq!(glow_marks(&harness), marks, "{role:?} under {trust:?}");
            }
        }
    }

    /// Even a blind overlay could cover the keys of the On-screen Keyboard for
    /// repository themes; built-in themes keep running over the On-screen
    /// Keyboard and still pause on exclusive planes and administrator prompts.
    #[test]
    fn repository_themes_pause_over_the_onscreen_keyboard_while_built_in_keeps_running() {
        let keyboard = |sequence| {
            screen_post_desktop_with(
                sequence,
                "veil",
                Some((
                    seeddesk_scene::ONSCREEN_KEYBOARD_CONTROL_ROLE,
                    [2.0, 20.0, 28.0, 10.0],
                )),
                1.0,
            )
        };
        let auth = |sequence| {
            screen_post_desktop_with(
                sequence,
                "veil",
                Some((
                    seeddesk_scene::AUTHENTICATION_CONTROL_ROLE,
                    [0.0, 0.0, 32.0, 32.0],
                )),
                1.0,
            )
        };
        for trust in [
            LEAST_TRUST,
            WasmTrustContext::for_repository_theme(false, None, true),
            WasmTrustContext::for_repository_theme(true, None, false),
            WasmTrustContext::BuiltInTheme,
        ] {
            let is_repository = !matches!(trust, WasmTrustContext::BuiltInTheme);
            let mut harness = harness();
            harness.present_at(
                ScenePlaneKind::Normal,
                NO_A11Y,
                Some(&screen_post_desktop(1, "veil", None, 1.0)),
                [5.0, 6.0],
            );
            let mut veil = prepared_external_screen_post("veil");
            veil.trust = trust;
            harness.server.stage_prepared_theme_bundle(veil);
            harness.present_at(ScenePlaneKind::Normal, NO_A11Y, None, [5.0, 6.0]);
            let free = (trust == LEAST_TRUST, trust == LEAST_TRUST);
            assert_eq!(glow_marks(&harness), free, "{trust:?}");
            assert!(!harness.renderer().accessibility().screen_effects_off);

            harness.present_at(
                ScenePlaneKind::Normal,
                NO_A11Y,
                Some(&keyboard(2)),
                [5.0, 6.0],
            );
            assert_eq!(
                harness.renderer().accessibility().screen_effects_off,
                is_repository,
                "{trust:?}"
            );
            assert_eq!(
                glow_marks(&harness),
                (free.0, free.1 || is_repository),
                "{trust:?}"
            );

            // Gone: repository themes remain withheld until the pointer moves.
            harness.present_at(
                ScenePlaneKind::Normal,
                NO_A11Y,
                Some(&screen_post_desktop(3, "veil", None, 1.0)),
                [5.0, 6.0],
            );
            assert!(!harness.renderer().accessibility().screen_effects_off);
            assert_eq!(
                glow_marks(&harness),
                (free.0, free.1 || is_repository),
                "{trust:?}"
            );
            harness.present_at(ScenePlaneKind::Normal, NO_A11Y, None, [9.0, 6.0]);
            assert_eq!(glow_marks(&harness), free, "{trust:?}");

            // Administrator prompt suppresses every theme, built-in included.
            harness.present_at(ScenePlaneKind::Normal, NO_A11Y, Some(&auth(4)), [5.0, 6.0]);
            assert!(
                harness.renderer().accessibility().screen_effects_off,
                "{trust:?}"
            );
            assert_eq!(glow_marks(&harness), (free.0, true), "{trust:?}");
            harness.present_at(
                ScenePlaneKind::Normal,
                NO_A11Y,
                Some(&screen_post_desktop(5, "veil", None, 1.0)),
                [5.0, 6.0],
            );
            assert!(!harness.renderer().accessibility().screen_effects_off);
            assert_eq!(glow_marks(&harness), (free.0, true), "{trust:?}");
            harness.present_at(ScenePlaneKind::Normal, NO_A11Y, None, [9.0, 6.0]);
            assert_eq!(glow_marks(&harness), free, "{trust:?}");
        }
    }

    #[test]
    fn co_developed_overlays_yield_to_dialogs_and_cards_while_built_in_keeps_running() {
        overlay_goes_off_over_a_dialog_or_card(WasmTrustContext::for_repository_theme(
            true, None, false,
        ));

        // Built-in themes keep their overlay and pointer input over ordinary
        // dialogs and host cards, pausing only for exclusive planes and
        // administrator prompts.
        let mut harness = harness();
        harness.configure_output(2, SIZE, SIZE, 60_000);
        harness.viewport(2, f32::from(SIZE as u16), 100);
        let desktop = screen_post_desktop(1, "veil", None, 1.0);
        for output in [1, 2] {
            assert_eq!(
                harness.frame(output, ScenePlaneKind::Normal, Some(&desktop)),
                FrameStatus::Rendered
            );
        }
        let plain = harness.pixel(1, 20, 20);
        let mut veil = prepared_external_screen_post("veil");
        veil.trust = WasmTrustContext::BuiltInTheme;
        harness.server.stage_prepared_theme_bundle(veil);
        harness.theme_frame(ScenePlaneKind::Normal, false);
        let overlaid = harness.pixel(1, 20, 20);
        assert_ne!(overlaid, plain);

        // Ordinary dialog leaves the built-in overlay on.
        harness.theme_frame_with(
            ScenePlaneKind::Normal,
            false,
            Some(&screen_post_desktop(
                2,
                "veil",
                Some([2.0, 2.0, 10.0, 10.0]),
                1.0,
            )),
        );
        assert!(!harness.renderer().accessibility().screen_effects_off);
        assert_eq!(harness.pixel(1, 20, 20), overlaid);
        assert!(!glow_marks(&harness).1);

        // Host card on output 2 leaves the built-in overlay and pointer on.
        harness.theme_frame_with(
            ScenePlaneKind::Normal,
            false,
            Some(&screen_post_desktop(3, "veil", None, 1.0)),
        );
        let mut card = surface_placement(
            51,
            0,
            [40.0, 2.0, 12.0, 12.0],
            CompositedSurfaceLayer::Window,
            false,
        );
        card.shows_host_card = true;
        harness.surfaces(2, ScenePlaneKind::Normal, false, vec![card]);
        harness.host_card_shown = true;
        harness.theme_frame_of(2, 3_016_666_667);
        assert!(!harness.renderer().accessibility().screen_effects_off);
        assert_eq!(harness.pixel(2, 20, 20), overlaid);
        harness.present_at(ScenePlaneKind::Normal, NO_A11Y, None, [4.0, 5.0]);
        assert!(!glow_marks(&harness).1);
        harness.host_card_shown = false;

        // Administrator prompt still turns the built-in overlay off.
        harness.theme_frame_with(
            ScenePlaneKind::Normal,
            false,
            Some(&screen_post_desktop_with(
                4,
                "veil",
                Some((
                    seeddesk_scene::AUTHENTICATION_CONTROL_ROLE,
                    [0.0, 0.0, 32.0, 32.0],
                )),
                1.0,
            )),
        );
        assert!(harness.renderer().accessibility().screen_effects_off);
        assert_eq!(harness.pixel(1, 20, 20), plain);
        assert!(glow_marks(&harness).1);
    }

    #[test]
    fn a_dialog_pauses_library_effects_for_repository_themes_and_after_a_cached_frame() {
        // A status tip keeps the desktop's built-in sky under a repository
        // theme. The very same shader outside that layer must go away,
        // including on a cache hit.
        let stage_repo_theme = |harness: &mut RendererTestHarness| {
            let mut bundle = prepared_external_screen_post("veil");
            bundle.materials.clear();
            bundle.trust = WasmTrustContext::for_repository_theme(false, None, true);
            harness.server.stage_prepared_theme_bundle(bundle);
        };
        let mut sky_harness = harness();
        stage_repo_theme(&mut sky_harness);
        let mut sky = desktop_with_control(1, Some(seeddesk_scene::DIALOG_CONTROL_ROLE));
        let mut sky_uniforms = [0.0; 16];
        sky_uniforms[11] = 1.0;
        sky.deltas.extend([
            SceneDelta::UpsertNode(group_node(17, vec![3])),
            SceneDelta::UpsertNode(SceneNode::new(
                NodeId(18),
                NodeKind::MaterialPass {
                    bounds: RectF::new(0.0, 0.0, 32.0, 32.0),
                    shader_id: seeddesk_render::BuiltinEffect::Starfield.still_shader_id(),
                    uniforms: sky_uniforms,
                    inputs: vec![],
                    ping_pong_id: None,
                    quality_cost: 0,
                },
            )),
            SceneDelta::UpsertNode(group_node(2, vec![18])),
            SceneDelta::UpsertNode(group_node(1, vec![17, 2])),
        ]);
        sky_harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&sky));
        let visible = sky_harness.pixel(1, 4, 4);
        sky_harness.theme_frame_with(ScenePlaneKind::Normal, true, None);
        let hidden = sky_harness.pixel(1, 4, 4);
        assert_ne!(visible, hidden);
        sky_harness.theme_frame_with(ScenePlaneKind::Normal, false, None);
        assert_eq!(sky_harness.pixel(1, 4, 4), visible);
        for level in [QualityLevel::Low, QualityLevel::Minimal, QualityLevel::High] {
            sky_harness
                .server
                .outputs
                .get_mut(&1)
                .unwrap()
                .frame_clock
                .ladder_mut()
                .set_level(level);
            sky_harness.theme_frame_with(ScenePlaneKind::Normal, false, None);
            assert_eq!(sky_harness.pixel(1, 4, 4), visible, "{level:?}");
            sky_harness.theme_frame_with(ScenePlaneKind::Normal, true, None);
            assert_eq!(sky_harness.pixel(1, 4, 4), hidden);
        }
        let misplaced = scene_batch(
            1,
            2,
            vec![SceneDelta::UpsertNode(group_node(1, vec![2, 17]))],
        );
        for change in [Some(&misplaced), None] {
            sky_harness.theme_frame_with(ScenePlaneKind::Normal, false, change);
            assert_eq!(sky_harness.pixel(1, 4, 4), hidden);
        }

        let mut harness = harness();
        stage_repo_theme(&mut harness);
        let mut batch = desktop_with_control(1, Some(seeddesk_scene::DIALOG_CONTROL_ROLE));
        let mut uniforms = [0.0; 16];
        uniforms[0] = 0.5;
        uniforms[1] = 2.0;
        batch.deltas.extend([
            SceneDelta::UpsertNode(solid_box(4, [0.0, 0.0, 32.0, 32.0], [1.0; 4])),
            SceneDelta::UpsertNode(SceneNode::new(
                NodeId(5),
                NodeKind::MaterialPass {
                    bounds: RectF::new(0.0, 0.0, 32.0, 32.0),
                    shader_id: seeddesk_render::BuiltinEffect::Scanlines.still_shader_id(),
                    uniforms,
                    inputs: vec![MaterialInput::Backdrop],
                    ping_pong_id: None,
                    quality_cost: 0,
                },
            )),
            SceneDelta::UpsertNode(group_node(1, vec![4, 5, 3])),
            SceneDelta::SetVisible {
                node: NodeId(3),
                visible: false,
            },
        ]);
        harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&batch));
        let striped = harness.pixel(1, 4, 4);
        assert_ne!(striped, WHITE);
        for (sequence, visible) in [(2, true), (3, false), (4, true)] {
            let change = scene_batch(
                1,
                sequence,
                vec![SceneDelta::SetVisible {
                    node: NodeId(3),
                    visible,
                }],
            );
            for batch in [Some(&change), None] {
                harness.theme_frame_with(ScenePlaneKind::Normal, false, batch);
                assert_eq!(
                    harness.pixel(1, 4, 4),
                    if visible { WHITE } else { striped }
                );
            }
        }
    }

    #[test]
    fn decorations_made_for_another_output_size_are_never_drawn() {
        let mut harness = harness();
        harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&desktop_batch()));
        let module = boxes_module(&[ModuleBox {
            rect: [26.0, 26.0, 4.0, 4.0],
            rgb: [0.0, 0.0, 1.0],
            layer: 2,
        }]);
        harness.server.stage_prepared_theme_bundle(prepared_with(
            "ember",
            &module,
            ALL_LAYERS.to_vec(),
            false,
        ));
        harness.theme_frame(ScenePlaneKind::Normal, false);
        harness.theme_frame(ScenePlaneKind::Normal, false);
        assert_eq!(
            harness
                .server
                .last_theme_decorations()
                .unwrap()
                .decorations
                .len(),
            1
        );

        // The display changes size: what the module drew for the old size
        // is not drawn on the new one, and the next frame draws afresh.
        let small = 24u32;
        harness.configure_output(1, small, small, 120_000);
        harness.theme_frame(ScenePlaneKind::Normal, false);
        assert!(harness.server.last_theme_decorations().is_none());
        harness.theme_frame(ScenePlaneKind::Normal, false);
        let tick = harness.server.last_theme_decorations().unwrap();
        assert_eq!(
            tick.decorations.len(),
            0,
            "the box lies off the smaller output"
        );
        assert_eq!(tick.stats.stripped_offscreen, 1);
    }

    #[test]
    fn each_display_ticks_the_theme_module_on_its_own_refresh() {
        let mut harness = harness();
        harness.configure_output(2, SIZE, SIZE, 60_000);
        harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&desktop_batch()));
        harness.server.stage_prepared_theme_bundle(prepared_with(
            "clock",
            &interval_module(),
            vec![WasmDecorationLayer::Background],
            false,
        ));

        let fast = 8_333_333u64;
        let slow = 16_666_667u64;
        let start = 2_000_000_000u64;
        // The width the module drew for the frame before this one on
        // `output_id`, in milliseconds past one pixel.
        let mut interval_drawn = |output_id: u32, present_ns: u64| -> Option<f32> {
            harness.theme_frame_of(output_id, present_ns);
            harness
                .server
                .last_theme_decorations()
                .map(|tick| tick.decorations[0].node.kind.local_bounds().unwrap().width - 1.0)
        };
        // Interleaved 120 Hz and 60 Hz frames where a later slow frame follows an earlier fast one:
        // each display's module instance still observes its own refresh interval.
        assert_eq!(interval_drawn(1, start), None);
        assert_eq!(interval_drawn(2, start), None);
        assert_eq!(interval_drawn(1, start + fast), Some(0.0));
        let near = |drawn: Option<f32>, period: u64| {
            let drawn = drawn.unwrap();
            let expected = period as f32 / 1_000_000.0;
            assert!(
                (drawn - expected).abs() < 1e-3,
                "{drawn} ms, not {expected} ms"
            );
        };
        near(interval_drawn(1, start + 2 * fast), fast);
        assert_eq!(interval_drawn(2, start + slow), Some(0.0));
        near(interval_drawn(1, start + 3 * fast), fast);
        near(interval_drawn(2, start + 2 * slow), slow);
        near(interval_drawn(1, start + 4 * fast), fast);
    }

    #[test]
    fn a_module_trapping_on_one_display_leaves_no_decorations_on_any() {
        let mut harness = harness();
        harness.configure_output(2, SIZE, SIZE, 60_000);
        harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&desktop_batch()));
        harness.server.stage_prepared_theme_bundle(prepared_with(
            "brittle",
            &module_trapping_at(2_050.0),
            vec![WasmDecorationLayer::Background],
            false,
        ));

        let start = 2_000_000_000u64;
        let drawn =
            |harness: &mut RendererTestHarness, output_id: u32, present_ns: u64| -> Option<usize> {
                harness.theme_frame_of(output_id, present_ns);
                harness
                    .server
                    .last_theme_decorations()
                    .map(|tick| tick.decorations.len())
            };
        assert_eq!(drawn(&mut harness, 1, start), None);
        assert_eq!(drawn(&mut harness, 2, start), None);
        assert_eq!(drawn(&mut harness, 1, start + 8_333_333), Some(1));
        assert_eq!(drawn(&mut harness, 2, start + 16_666_667), Some(1));

        // This frame of display 1 asks for the tick that traps, and draws
        // the box made before it.
        let wake = harness
            .frame_wake
            .take()
            .expect("this broker takes a frame wake");
        drain_wake(&wake);
        assert_eq!(drawn(&mut harness, 1, start + 100_000_000), Some(1));
        // The trap wakes the broker, which damages every display, so even an
        // idle one draws again without the stopped module.
        harness.server.wait_for_theme_module();
        assert!(seeddesk_wait::ready(
            &wake,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now
        )
        .unwrap());
        // Display 2's instance never trapped, yet it draws nothing of the
        // stopped module, and neither does display 1 again.
        assert_eq!(drawn(&mut harness, 2, start + 100_000_000), None);
        assert_eq!(drawn(&mut harness, 1, start + 108_333_333), None);
        assert_eq!(drawn(&mut harness, 2, start + 116_666_667), None);
    }

    #[track_caller]
    fn drain_wake(wake: &OwnedFd) {
        use std::io::Read;
        let mut counter = std::fs::File::from(wake.try_clone().unwrap());
        // Nonblocking: an empty counter answers WouldBlock.
        let _ = counter.read(&mut [0u8; 8]);
        assert!(!seeddesk_wait::ready(
            wake,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now
        )
        .unwrap());
    }

    #[test]
    fn a_frame_drawing_decorations_of_a_module_that_traps_meanwhile_asks_for_the_frame_clearing_them(
    ) {
        for a11y in [NO_A11Y, [false, true, false]] {
            let mut harness = harness();
            // The tick each frame asks for finishes, and here traps, while
            // that frame is still drawing what the module made before.
            harness.server.theme_module_ticks_within_frame = true;
            let second_ns = (harness.seq + 2) * 8_333_333;
            harness.server.stage_prepared_theme_bundle(prepared_with(
                "brittle",
                &module_trapping_at(second_ns as f64 / 1_000_000.0),
                vec![WasmDecorationLayer::Background],
                false,
            ));
            let decorations = |harness: &RendererTestHarness| {
                harness
                    .server
                    .last_theme_decorations()
                    .map(|tick| tick.decorations.len())
            };
            harness.present(ScenePlaneKind::Normal, a11y, None);
            assert_eq!(decorations(&harness), None, "{a11y:?}");
            // This frame draws the first tick's box, and the module stops
            // before it is done: it asks for the frame that clears the box,
            // even under Reduce motion, where a running module asks for none.
            let (_, animating) = harness.present(ScenePlaneKind::Normal, a11y, None);
            assert_eq!(decorations(&harness), Some(1), "{a11y:?}");
            assert!(harness.server.theme_module.is_quarantined());
            assert!(animating, "{a11y:?}: the box would stay on the display");
            let (_, animating) = harness.present(ScenePlaneKind::Normal, a11y, None);
            assert_eq!(decorations(&harness), None, "{a11y:?}");
            assert!(!animating, "{a11y:?}");
        }
    }

    #[test]
    fn under_reduce_motion_a_running_module_asks_for_no_frames_and_a_trap_for_one_with_or_without_a_frame_wake(
    ) {
        let reduce_motion = [false, true, false];
        for (minor, wakes) in [
            (RENDERER_PROTOCOL_MINOR, true),
            (RENDERER_FRAME_WAKE_MINOR - 1, false),
        ] {
            let mut harness = RendererTestHarness::theme_with_minor(SIZE, minor);
            assert_eq!(harness.frame_wake.is_some(), wakes, "minor {minor}");
            // The tick each frame asks for finishes, and here traps, while
            // that frame is still drawing what the module made before.
            harness.server.theme_module_ticks_within_frame = true;
            let fourth_ns = (harness.seq + 4) * 8_333_333;
            harness.server.stage_prepared_theme_bundle(prepared_with(
                "brittle",
                &module_trapping_at(fourth_ns as f64 / 1_000_000.0),
                vec![WasmDecorationLayer::Background],
                false,
            ));
            let decorations = |harness: &RendererTestHarness| {
                harness
                    .server
                    .last_theme_decorations()
                    .map(|tick| tick.decorations.len())
            };
            harness.present(ScenePlaneKind::Normal, reduce_motion, None);
            assert_eq!(decorations(&harness), None, "minor {minor}");
            // Frames showing the running module's box ask for no more, so
            // an idle display does no work, whether or not the broker can be
            // woken.
            for _ in 0..2 {
                let (_, animating) = harness.present(ScenePlaneKind::Normal, reduce_motion, None);
                assert_eq!(decorations(&harness), Some(1), "minor {minor}");
                assert!(!harness.server.theme_module.is_quarantined());
                assert!(!animating, "minor {minor}: an endless redraw");
            }
            let (_, animating) = harness.present(ScenePlaneKind::Normal, reduce_motion, None);
            assert_eq!(decorations(&harness), Some(1), "minor {minor}");
            assert!(harness.server.theme_module.is_quarantined());
            assert!(
                animating,
                "minor {minor}: the box would stay on the display"
            );
            let (_, animating) = harness.present(ScenePlaneKind::Normal, reduce_motion, None);
            assert_eq!(decorations(&harness), None, "minor {minor}");
            assert!(!animating, "minor {minor}");
        }
    }

    #[test]
    fn the_boxes_module_builder_reproduces_the_hand_written_module() {
        let module = boxes_module(&[ModuleBox {
            rect: [0.0, 0.0, 20.0, 20.0],
            rgb: [1.0, 0.5, 0.0],
            layer: 0,
        }]);
        let mut expected = ONE_BOX_MODULE.to_vec();
        let radius = 2.0f32.to_le_bytes();
        let at = expected
            .windows(4)
            .position(|window| window == radius)
            .unwrap();
        expected[at..at + 4].copy_from_slice(&0.0f32.to_le_bytes());
        assert_eq!(module, expected);
    }

    fn desktop_batch() -> SceneDeltaBatch {
        scene_batch(
            1,
            1,
            vec![
                SceneDelta::UpsertNode(solid_box(2, [8.0, 8.0, 16.0, 16.0], [1.0, 1.0, 1.0, 1.0])),
                SceneDelta::UpsertNode(SceneNode::new(
                    NodeId(3),
                    NodeKind::GlyphRun {
                        bounds: RectF::new(10.0, 12.0, 12.0, 8.0),
                        origin: [10.0, 18.0],
                        color: ColorRgba([0.0, 0.0, 0.0, 1.0]),
                        font_id: 1,
                        font_size_px: 8.0,
                        glyphs: vec![PositionedGlyph {
                            glyph_id: 65,
                            x: 0.0,
                            y: 0.0,
                            advance: 6.0,
                        }],
                        shown_line: Some(ShownLine {
                            text: "OK".into(),
                            baseline: 18.0,
                            bounds: RectF::new(10.0, 12.0, 12.0, 8.0),
                            language: Some("en".into()),
                        }),
                    },
                )),
                SceneDelta::UpsertNode(group_node(1, vec![2, 3])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        )
    }

    const ALL_LAYERS: [WasmDecorationLayer; 3] = [
        WasmDecorationLayer::Background,
        WasmDecorationLayer::WindowChromeDecoration,
        WasmDecorationLayer::AmbientForeground,
    ];

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const WHITE: [u8; 4] = [255, 255, 255, 255];
    const BLACK: [u8; 4] = [0, 0, 0, 255];

    #[test]
    fn a_live_theme_module_draws_its_background_behind_the_desktop_and_its_foreground_above() {
        let mut harness = harness();
        harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&desktop_batch()));
        assert_eq!(harness.pixel(1, 2, 2), BLACK);
        assert_eq!(harness.pixel(1, 28, 28), BLACK);
        assert_eq!(harness.pixel(1, 16, 9), WHITE);

        let module = boxes_module(&[
            ModuleBox {
                rect: [0.0, 0.0, 32.0, 32.0],
                rgb: [1.0, 0.0, 0.0],
                layer: 0,
            },
            ModuleBox {
                rect: [26.0, 26.0, 4.0, 4.0],
                rgb: [0.0, 0.0, 1.0],
                layer: 2,
            },
        ]);
        harness.server.stage_prepared_theme_bundle(prepared_with(
            "ember",
            &module,
            ALL_LAYERS.to_vec(),
            false,
        ));
        harness.theme_frame(ScenePlaneKind::Normal, false);
        harness.theme_frame(ScenePlaneKind::Normal, false);
        let tick = harness.server.last_theme_decorations().unwrap();
        assert_eq!(tick.decorations.len(), 2, "{:?}", tick.stats);

        assert_eq!(
            harness.pixel(1, 2, 2),
            RED,
            "the background fills the desktop"
        );
        assert_eq!(
            harness.pixel(1, 28, 28),
            BLUE,
            "the foreground draws above it"
        );
        assert_eq!(
            harness.pixel(1, 16, 9),
            WHITE,
            "the window stays in front of the background"
        );
        let retained = harness
            .server
            .scene_tree(1, ScenePlaneKind::Normal)
            .unwrap();
        assert_eq!(retained.len(), 3);
        assert_eq!(retained.root(), Some(NodeId(1)));
    }

    #[test]
    fn a_decoration_over_a_live_window_or_overlay_is_stripped_on_the_real_frame_path() {
        let mut harness = harness();
        harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&desktop_batch()));
        harness.surfaces(
            1,
            ScenePlaneKind::Normal,
            false,
            vec![
                surface_placement(
                    41,
                    0,
                    [2.0, 2.0, 6.0, 6.0],
                    CompositedSurfaceLayer::Window,
                    false,
                ),
                surface_placement(
                    42,
                    0,
                    [26.0, 2.0, 4.0, 4.0],
                    CompositedSurfaceLayer::Overlay,
                    false,
                ),
                surface_placement(
                    43,
                    0,
                    [24.0, 24.0, 8.0, 8.0],
                    CompositedSurfaceLayer::BelowWindows,
                    false,
                ),
            ],
        );

        let module = boxes_module(&[
            ModuleBox {
                rect: [3.0, 3.0, 2.0, 2.0],
                rgb: [1.0, 0.0, 0.0],
                layer: 2,
            },
            ModuleBox {
                rect: [27.0, 3.0, 2.0, 2.0],
                rgb: [1.0, 0.0, 0.0],
                layer: 1,
            },
            ModuleBox {
                rect: [26.0, 26.0, 4.0, 4.0],
                rgb: [0.0, 0.0, 1.0],
                layer: 2,
            },
        ]);
        harness.server.stage_prepared_theme_bundle(prepared_with(
            "veil",
            &module,
            ALL_LAYERS.to_vec(),
            false,
        ));
        harness.theme_frame(ScenePlaneKind::Normal, false);
        harness.theme_frame(ScenePlaneKind::Normal, false);
        let tick = harness.server.last_theme_decorations().unwrap();
        assert_eq!(tick.stats.stripped_spoof_overlap, 2, "{:?}", tick.stats);
        assert_eq!(tick.decorations.len(), 1, "{:?}", tick.stats);
        assert_eq!(
            tick.decorations[0].node.kind.local_bounds(),
            Some(RectF::new(26.0, 26.0, 4.0, 4.0))
        );
        assert_ne!(harness.pixel(1, 4, 4), RED, "nothing drew over the window");
        assert_ne!(
            harness.pixel(1, 28, 4),
            RED,
            "nothing drew over the overlay"
        );
    }

    #[test]
    fn a_decoration_over_host_text_is_stripped_and_the_text_draws_untouched() {
        let mut harness = harness();
        harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&desktop_batch()));
        let baseline = harness.pixels_on(1);

        let module = boxes_module(&[
            ModuleBox {
                rect: [9.0, 11.0, 14.0, 10.0],
                rgb: [1.0, 0.0, 0.0],
                layer: 2,
            },
            ModuleBox {
                rect: [20.0, 18.0, 6.0, 6.0],
                rgb: [1.0, 0.0, 0.0],
                layer: 1,
            },
            ModuleBox {
                rect: [26.0, 2.0, 4.0, 4.0],
                rgb: [0.0, 0.0, 1.0],
                layer: 2,
            },
        ]);
        harness.server.stage_prepared_theme_bundle(prepared_with(
            "mask",
            &module,
            ALL_LAYERS.to_vec(),
            false,
        ));
        harness.theme_frame(ScenePlaneKind::Normal, false);
        harness.theme_frame(ScenePlaneKind::Normal, false);
        let tick = harness.server.last_theme_decorations().unwrap();
        assert_eq!(tick.decorations.len(), 1, "{:?}", tick.stats);
        assert_eq!(tick.stats.stripped_spoof_overlap, 2);

        assert_eq!(harness.pixel(1, 28, 4), BLUE);
        let themed = harness.pixels_on(1);
        for y in 0..SIZE {
            for x in 0..SIZE {
                let index = (y * SIZE + x) as usize;
                if (26..30).contains(&x) && (2..6).contains(&y) {
                    continue;
                }
                assert_eq!(themed[index], baseline[index], "pixel ({x}, {y})");
            }
        }
    }

    #[test]
    fn an_exclusive_plane_and_high_contrast_draw_no_decoration_at_all() {
        let mut harness = harness();
        let module = boxes_module(&[
            ModuleBox {
                rect: [0.0, 0.0, 32.0, 32.0],
                rgb: [1.0, 0.0, 0.0],
                layer: 0,
            },
            ModuleBox {
                rect: [26.0, 26.0, 4.0, 4.0],
                rgb: [0.0, 0.0, 1.0],
                layer: 2,
            },
        ]);
        harness.server.stage_prepared_theme_bundle(prepared_with(
            "ember",
            &module,
            ALL_LAYERS.to_vec(),
            false,
        ));

        let mut lock = desktop_batch();
        lock.scene_id = SceneId(2);
        harness.theme_frame_with(ScenePlaneKind::Exclusive, false, Some(&lock));
        assert_eq!(harness.server.active_theme_generation(), 1);
        assert!(harness
            .server
            .last_theme_decorations()
            .unwrap()
            .decorations
            .is_empty());
        let locked = harness.pixels_on(1);
        assert!(!locked.contains(&RED) && !locked.contains(&BLUE));
        assert_eq!(harness.pixel(1, 2, 2), BLACK);
        assert_eq!(harness.pixel(1, 16, 9), WHITE);

        harness.theme_frame_with(ScenePlaneKind::Normal, true, Some(&desktop_batch()));
        assert!(harness
            .server
            .last_theme_decorations()
            .is_none_or(|tick| tick.decorations.is_empty()));
        let high_contrast = harness.pixels_on(1);
        assert!(!high_contrast.contains(&RED) && !high_contrast.contains(&BLUE));

        harness.theme_frame(ScenePlaneKind::Normal, false);
        harness.theme_frame(ScenePlaneKind::Normal, false);
        assert_eq!(harness.pixel(1, 2, 2), RED);
        assert_eq!(harness.pixel(1, 28, 28), BLUE);

        harness.theme_frame(ScenePlaneKind::Exclusive, false);
        let locked_again = harness.pixels_on(1);
        assert!(!locked_again.contains(&RED) && !locked_again.contains(&BLUE));
    }

    #[test]
    fn decorations_vanish_the_frame_the_module_stops_emitting_them_under_a_viewport() {
        let mut harness = harness();
        harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&desktop_batch()));
        harness.viewport(1, 2.0, 100);
        let module = boxes_module(&[
            ModuleBox {
                rect: [0.0, 0.0, 32.0, 32.0],
                rgb: [1.0, 0.0, 0.0],
                layer: 0,
            },
            ModuleBox {
                rect: [26.0, 26.0, 4.0, 4.0],
                rgb: [0.0, 0.0, 1.0],
                layer: 2,
            },
        ]);
        harness.server.stage_prepared_theme_bundle(prepared_with(
            "ember",
            &module,
            ALL_LAYERS.to_vec(),
            false,
        ));
        harness.theme_frame(ScenePlaneKind::Normal, false);
        harness.theme_frame(ScenePlaneKind::Normal, false);
        assert_eq!(
            harness
                .server
                .last_theme_decorations()
                .unwrap()
                .decorations
                .len(),
            2
        );
        assert_eq!(harness.pixel(1, 1, 1), RED);
        assert_eq!(harness.pixel(1, 27, 27), BLUE);
        assert_eq!(harness.pixel(1, 25, 27), RED);
        assert_eq!(harness.pixel(1, 14, 9), WHITE);

        harness.theme_frame(ScenePlaneKind::Normal, true);
        assert!(harness
            .server
            .last_theme_decorations()
            .unwrap()
            .decorations
            .is_empty());
        let plain = harness.pixels_on(1);
        assert!(!plain.contains(&RED) && !plain.contains(&BLUE));
        assert_eq!(harness.pixel(1, 1, 1), BLACK);
        assert_eq!(harness.pixel(1, 14, 9), WHITE);
        let composed = &harness.server.composed_frames[&(1, ScenePlaneKind::Normal)];
        assert!(!composed.decorated);
        assert!(composed.tree.node(THEME_COMPOSITE_ROOT_ID).is_none());
    }

    #[test]
    fn a_decoration_reusing_a_desktop_node_id_is_refused_rather_than_replacing_it() {
        let mut tree = SceneTree::new(SceneId(1));
        let mut desktop = desktop_batch();
        desktop
            .deltas
            .retain(|delta| !matches!(delta, SceneDelta::SetRoot(_)));
        for delta in desktop.deltas {
            tree.apply_delta(delta).unwrap();
        }
        tree.set_root(Some(NodeId(1))).unwrap();
        let decoration = |id: u64| EmittedDecoration {
            layer: DecorationLayer::Background,
            parent_id: None,
            node: solid_box(id, [0.0, 0.0, 4.0, 4.0], [1.0, 0.0, 0.0, 1.0]),
        };

        assert_eq!(compose_theme_decorations(&tree, &[]), Ok(None));
        assert!(compose_theme_decorations(&tree, &[decoration(2)]).is_err());

        let id = seeddesk_render::sandbox::SANDBOX_NODE_ID_BASE;
        let composed = compose_theme_decorations(&tree, &[decoration(id)])
            .unwrap()
            .unwrap();
        assert_eq!(composed.root(), Some(THEME_COMPOSITE_ROOT_ID));
        assert!(matches!(
            &composed.node(THEME_COMPOSITE_ROOT_ID).unwrap().kind,
            NodeKind::Group { children, .. } if *children == [NodeId(id), NodeId(1)]
        ));
        assert_eq!(composed.node(NodeId(2)), tree.node(NodeId(2)));
        assert_eq!(tree.len(), 3);
        assert_eq!(tree.root(), Some(NodeId(1)));
    }

    const NO_A11Y: [bool; 3] = [false, false, false];
    const GREEN: [u8; 4] = [0, 255, 0, 255];

    struct BundleFolder(std::path::PathBuf);

    impl BundleFolder {
        #[track_caller]
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "seeddesk-renderer-theme-{}-{name}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(path.join("materials")).unwrap();
            Self(path)
        }

        #[track_caller]
        #[allow(clippy::disallowed_methods)] // atomic-write: exempt a fixture in the test's private folder, which nothing reads until the test stages it
        fn write(&self, relative: &str, bytes: &[u8]) {
            std::fs::write(self.0.join(relative), bytes).unwrap();
        }
    }

    impl Drop for BundleFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[track_caller]
    fn disk_bundle(name: &str) -> BundleFolder {
        let folder = BundleFolder::new(name);
        let wgsl = glow_wgsl();
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10" width="10" height="10"><path fill="#00ff00" d="M0 0 L10 0 L10 10 Z"/></svg>
"##;
        folder.write("materials/glow.wgsl", wgsl.as_bytes());
        folder.write("mark.svg", svg);
        let mut theme = Theme::original();
        theme.name = "neon".to_owned();
        theme.label = "Neon".to_owned();
        theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: vec![BundleAsset {
                id: "mark".to_owned(),
                kind: BundleAssetKind::Svg,
                path: "mark.svg".to_owned(),
                sha256: bundle_file_sha256(svg),
                max_bytes: 4096,
            }],
            materials: vec![glow_material(
                "materials/glow.wgsl",
                &wgsl,
                BundleMaterialRole::ScreenPost,
            )],
            wasm: None,
        });
        folder.write(
            ASSET_THEME_BUNDLE_MANIFEST_FILE,
            serde_json::to_string(&theme).unwrap().as_bytes(),
        );
        folder
    }

    fn material_batch(shader: seeddesk_scene::ShaderId) -> SceneDeltaBatch {
        let mut uniforms = [0.0; 16];
        uniforms[..4].copy_from_slice(&[0.0, 1.0, 0.0, 1.0]);
        scene_batch(
            1,
            1,
            vec![
                SceneDelta::UpsertNode(SceneNode::new(
                    NodeId(2),
                    NodeKind::MaterialPass {
                        bounds: RectF::new(0.0, 0.0, SIZE as f32, SIZE as f32),
                        shader_id: shader,
                        uniforms,
                        inputs: Vec::new(),
                        ping_pong_id: None,
                        quality_cost: 1,
                    },
                )),
                SceneDelta::UpsertNode(auto_group_node(1, vec![2])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        )
    }

    #[test]
    fn shipped_themes_prepare_off_the_drawing_thread_and_go_live_on_one_vblank() {
        for name in ["paper", "sci-fi", "conversation-pit"] {
            let mut harness = harness();
            assert_eq!(
                harness.present(ScenePlaneKind::Normal, NO_A11Y, None).0,
                FrameStatus::Rendered
            );
            assert_eq!(
                harness.present(ScenePlaneKind::Normal, NO_A11Y, None).0,
                FrameStatus::ReusedIdle
            );

            harness.stage_theme(name, None, ThemeBundleTrustMode::BuiltIn);
            harness.server.wait_for_theme_preparation();
            assert_eq!(harness.server.active_theme_name(), None);
            let shaders: Vec<_> = seeddesk_render::theme_bundle::SHIPPED_MATERIALS
                .iter()
                .filter(|material| material.theme == name)
                .map(|material| derive_bundle_shader_id(name, material.id))
                .collect();
            assert!(!shaders.is_empty(), "{name}");
            assert!(shaders
                .iter()
                .all(|id| !harness.renderer().material_shaders().contains(*id)));

            let (status, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
            assert_eq!(status, FrameStatus::Rendered, "{name}");
            assert!(
                !animating,
                "{name}: a static theme asks for no further vblank"
            );
            assert_eq!(harness.server.active_theme_name(), Some(name));
            assert_eq!(harness.server.active_theme_generation(), 1);
            assert!(shaders
                .iter()
                .all(|id| harness.renderer().material_shaders().contains(*id)));
            assert_eq!(
                harness.present(ScenePlaneKind::Normal, NO_A11Y, None).0,
                FrameStatus::ReusedIdle
            );
        }
    }

    #[test]
    fn built_in_screen_and_pointer_inputs_are_separate_from_overlay_permission() {
        let mut restricted = prepared_with(
            "veil",
            ONE_BOX_MODULE,
            vec![
                WasmDecorationLayer::Background,
                WasmDecorationLayer::AmbientForeground,
            ],
            true,
        )
        .theme;
        restrict_bundle(
            &mut restricted,
            ThemeBundlePermissions {
                run_module: true,
                read_screen: true,
                ..Default::default()
            },
        );
        let spec = restricted.bundle.unwrap();
        assert!(spec.materials.is_empty());
        assert_eq!(
            spec.wasm.unwrap().allowed_layers,
            [WasmDecorationLayer::Background]
        );

        let mut harness = harness();
        harness.theme_frame(ScenePlaneKind::Normal, false);
        for (read_screen, read_pointer) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            harness
                .server
                .stage_prepared_theme_bundle(prepare_theme_bundle(
                    "veil",
                    WasmTrustContext::BuiltInTheme,
                    None,
                    Vec::new(),
                    Some(BundleMaterialRole::ScreenPost),
                ));
            harness.server.requested_permissions = ThemeBundlePermissions {
                draw_overlay: true,
                read_screen,
                read_pointer,
                ..Default::default()
            };
            harness.theme_frame(ScenePlaneKind::Normal, false);
            assert_eq!(glow_marks(&harness), (!read_screen, !read_pointer));
        }
    }

    fn granted_vitrail(permissions: ThemeBundlePermissions) -> ThemeBundleTrustMode {
        let digest = bundle_file_sha256(shipped_manifest("vitrail").unwrap().as_bytes());
        ThemeBundleTrustMode::BuiltInGranted {
            manifest_sha256: ModuleDigest::parse(&digest).unwrap().bytes(),
            permissions,
        }
    }

    #[test]
    fn a_built_in_program_needs_matching_embedded_bytes_and_an_enabled_layer() {
        let mut harness = harness();
        harness.theme_frame(ScenePlaneKind::Normal, false);
        for (mode, pointer) in [
            (ThemeBundleTrustMode::BuiltIn, false),
            (
                granted_vitrail(ThemeBundlePermissions {
                    run_module: true,
                    ..Default::default()
                }),
                false,
            ),
            (
                granted_vitrail(ThemeBundlePermissions {
                    draw_overlay: true,
                    read_pointer: true,
                    ..Default::default()
                }),
                true,
            ),
        ] {
            harness.stage_theme("vitrail", None, mode);
            harness.server.wait_for_theme_preparation();
            let ready = harness.server.ready_theme.as_ref().unwrap();
            assert!(ready.theme.bundle.as_ref().unwrap().wasm.is_none());
            assert!(ready.module.is_none());
            harness.theme_frame(ScenePlaneKind::Normal, false);
            assert_eq!(harness.server.active_theme_name(), Some("vitrail"));
            assert!(!harness.server.theme_module.is_active());
            assert_eq!(glow_marks(&harness).1, !pointer);
        }
        harness.stage_theme(
            "vitrail",
            None,
            ThemeBundleTrustMode::BuiltInGranted {
                manifest_sha256: [0; 32],
                permissions: ThemeBundlePermissions {
                    run_module: true,
                    draw_overlay: true,
                    ..Default::default()
                },
            },
        );
        harness.server.wait_for_theme_preparation();
        harness.theme_frame(ScenePlaneKind::Normal, false);
        assert!(harness.server.active_theme_name().is_none());
    }

    #[test]
    fn vitrail_built_in_bundle_runs_its_3d_crystal_module_on_the_render_daemon() {
        let mut harness = RendererTestHarness::theme(640);
        assert_eq!(
            harness.present(ScenePlaneKind::Normal, NO_A11Y, None).0,
            FrameStatus::Rendered
        );
        harness.stage_theme(
            "vitrail",
            None,
            granted_vitrail(ThemeBundlePermissions {
                run_module: true,
                draw_overlay: true,
                ..Default::default()
            }),
        );
        harness.server.wait_for_theme_preparation();

        let (status, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert_eq!(status, FrameStatus::Rendered);
        assert!(animating, "vitrail's built-in WASM module requests vblanks");
        assert_eq!(harness.server.active_theme_name(), Some("vitrail"));
        harness.server.wait_for_theme_module();

        let (status, _) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert_eq!(status, FrameStatus::Rendered);
        let tick = harness
            .server
            .last_theme_decorations()
            .expect("vitrail's WASM module emitted its cathedral crystals");
        assert_eq!(
            tick.decorations.len(),
            21,
            "3 seals + 4 3D astrolabes + 11 3D crystals + 3 3D crown rosettes"
        );
        assert!(
            glow_marks(&harness).1,
            "running the program gives no pointer access"
        );
        harness.stage_theme("vitrail", None, ThemeBundleTrustMode::BuiltIn);
        harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert!(!harness.server.theme_module.is_active());
        assert!(harness.server.last_theme_decorations().is_none());
        harness.server.wait_for_theme_preparation();
        harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert!(!harness.server.theme_switcher.has_active_module());
    }

    #[test]
    fn composited_capture_renders_kintsugi_emblem_live_surfaces_viewport_and_strips_lut_and_exclusive(
    ) {
        let mut harness = RendererTestHarness::theme(160);
        assert_eq!(
            harness.present(ScenePlaneKind::Normal, NO_A11Y, None).0,
            FrameStatus::Rendered
        );
        harness.stage_theme("kintsugi", None, ThemeBundleTrustMode::BuiltIn);
        harness.server.wait_for_theme_preparation();
        assert_eq!(
            harness.present(ScenePlaneKind::Normal, NO_A11Y, None).0,
            FrameStatus::Rendered
        );
        assert_eq!(harness.server.active_theme_name(), Some("kintsugi"));

        // Offset + 200% HiDPI viewport on output 1 (160x160 physical = 80x80 logical at (100, 50)).
        harness.post(RendererMessage::SetOutputViewport {
            output_id: 1,
            origin_x: 100.0,
            origin_y: 50.0,
            scale_percent: 200,
        });
        // Output color transform swaps R<->B on live scanout; canonical capture must omit it.
        harness.post(RendererMessage::SetOutputColor {
            output_id: 1,
            linear_mode: false,
            matrix_3x3: [[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]],
            lut_ring_slice: None,
            opacity: 1.0,
        });
        // Exclusive plane yellow box must never appear in capture.
        let excl = single_node_batch(
            1 | (1u64 << 32),
            1,
            false,
            solid_box(90, [0.0, 0.0, 160.0, 160.0], [1.0, 1.0, 0.0, 1.0]),
        );
        assert_eq!(
            harness
                .present(ScenePlaneKind::Exclusive, NO_A11Y, Some(&excl))
                .0,
            FrameStatus::Rendered
        );

        // Live Wayland client surface (red in ARGB8888 = [0, 0, 255, 255] BGRA) placed at
        // logical (105..125, 55..75) -> output pixels (10..50, 10..50).
        let (sw, sh) = (20u32, 20u32);
        let shm_bytes = (sw * sh * 4) as usize;
        let mut shm = SealedMemfd::create("capture-client-red", shm_bytes, true).unwrap();
        for px in shm.as_mut_slice().as_chunks_mut::<4>().0 {
            *px = [0, 0, 255, 255]; // ARGB8888 little-endian red -> RGBA [255, 0, 0, 255]
        }
        let reg = harness.send(
            RendererMessage::RegisterClientBuffer {
                buffer_id: 401,
                surface_id: 501,
                backing: ClientBufferBacking::MemfdShm {
                    width: sw,
                    height: sh,
                    stride: sw * 4,
                    size_bytes: shm_bytes as u64,
                    fourcc: seeddesk_core::renderer_protocol::SHM_ARGB8888_FOURCC,
                },
                damage: None,
            },
            vec![shm.try_clone_fd().unwrap()],
        );
        assert!(matches!(
            reg,
            RendererMessage::ClientBufferStatus { ok: true, .. }
        ));
        harness.post(RendererMessage::SetFrameSurfaces {
            output_id: 1,
            plane: ScenePlaneKind::Normal,
            shell_above_clients: false,
            surfaces: vec![CompositedSurfacePlacement {
                surface_id: 501,
                buffer_id: 401,
                bounds: [105.0, 55.0, 20.0, 20.0],
                source_rect: [0.0; 4],
                clip: None,
                corner_radius: 0.0,
                opacity: 1.0,
                layer: CompositedSurfaceLayer::Window,
                above_shell: false,
                color_description_id: None,
                y_inverted: false,
                shows_host_card: false,
            }],
        });

        // Dedicated capture scene carrying Kintsugi's corner emblem in the lower right
        // (logical 130..170, 80..120 -> output pixels 60..140, 60..140) and a BackdropBlur over
        // the client surface's lower corner (logical 115..125, 65..75 -> pixels 30..50, 30..50).
        let emblem_id = seeddesk_render::theme_bundle::loader::derive_bundle_resource_id(
            "kintsugi",
            "kintsugi-crest",
        );
        let cap_batch = scene_batch(
            77,
            1,
            vec![
                SceneDelta::UpsertNode(SceneNode::new(
                    NodeId(20),
                    NodeKind::Image {
                        bounds: RectF::new(130.0, 80.0, 40.0, 40.0),
                        source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                        resource_id: emblem_id,
                        tint: ColorRgba([1.0, 1.0, 1.0, 1.0]),
                        sampling: seeddesk_scene::ImageSampling::Bilinear,
                    },
                )),
                SceneDelta::UpsertNode(SceneNode::new(
                    NodeId(21),
                    NodeKind::BackdropBlur {
                        bounds: RectF::new(115.0, 65.0, 10.0, 10.0),
                        corners: [CornerSpec::Square; 4],
                        blur_radius: 4.0,
                        tint: ColorRgba([0.0, 0.0, 1.0, 0.5]),
                    },
                )),
                SceneDelta::UpsertNode(group_node(1, vec![20, 21])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        );
        let cap_slice = harness.write_batch(&cap_batch);

        let stride = 160 * 4;
        let size = (stride * 160) as usize;
        let target = SealedMemfd::create("kintsugi-capture-out", size, true).unwrap();
        let reply = harness.send(
            RendererMessage::SubmitCapture {
                output_id: 1,
                width: 160,
                height: 160,
                ring_slice: cap_slice,
                background_rgba: [0.0, 0.0, 0.0, 1.0],
                output_stride: stride,
                output_size_bytes: size as u64,
                target_present_ns: 1_000_000_000,
                pointer_pos: [120.0, 70.0],
                reduce_motion: false,
                high_contrast: false,
                screen_effects_off: false,
                host_card_shown: false,
                composite_desktop: true,
            },
            vec![target.try_clone_fd().unwrap()],
        );
        assert!(matches!(
            reply,
            RendererMessage::CaptureReady { ok: true, .. }
        ));

        // 1. Live client window composited at viewport-mapped HiDPI coords (10..50, 10..50) in
        //    canonical SDR red (NOT swapped to blue by output LUT, NOT covered by Exclusive yellow).
        assert_eq!(
            pixel_at(&target, stride, 15, 15),
            [255, 0, 0, 255],
            "composited capture must include live client surface in canonical SDR without output LUT or Exclusive plane"
        );
        // 2. BackdropBlur over (30..50, 30..50) mixes blue tint over the red client window.
        let blurred = pixel_at(&target, stride, 40, 40);
        assert!(
            blurred[2] > 60,
            "composited capture keeps shell BackdropBlur when effects are on, got {blurred:?}"
        );
        // 3. Kintsugi crest emblem painted warm gold pixels inside (60..140, 60..140).
        let mut gold_pixels = 0usize;
        for y in 60..140 {
            for x in 60..140 {
                let px = pixel_at(&target, stride, x, y);
                if px[0] > 180 && px[1] > 120 && px[2] < 100 {
                    gold_pixels += 1;
                }
            }
        }
        assert!(
            gold_pixels > 200,
            "composited capture must render Kintsugi's kintsugi-crest SVG emblem (found {gold_pixels} gold pixels)"
        );

        // 4. With screen_effects_off: true, BackdropBlur is stripped while client surface remains.
        let target_off = SealedMemfd::create("kintsugi-capture-off", size, true).unwrap();
        let reply_off = harness.send(
            RendererMessage::SubmitCapture {
                output_id: 1,
                width: 160,
                height: 160,
                ring_slice: RingSlice::EMPTY,
                background_rgba: [0.0, 0.0, 0.0, 1.0],
                output_stride: stride,
                output_size_bytes: size as u64,
                target_present_ns: 1_000_000_000,
                pointer_pos: [120.0, 70.0],
                reduce_motion: false,
                high_contrast: false,
                screen_effects_off: true,
                host_card_shown: false,
                composite_desktop: true,
            },
            vec![target_off.try_clone_fd().unwrap()],
        );
        assert!(matches!(
            reply_off,
            RendererMessage::CaptureReady { ok: true, .. }
        ));
        assert_eq!(
            pixel_at(&target_off, stride, 40, 40),
            [255, 0, 0, 255],
            "screen_effects_off strips BackdropBlur while keeping live client surface"
        );
    }

    #[test]
    fn composited_capture_includes_sanitized_vitrail_decorations_and_suppresses_under_authentication(
    ) {
        let mut harness = RendererTestHarness::theme(640);
        assert_eq!(
            harness.present(ScenePlaneKind::Normal, NO_A11Y, None).0,
            FrameStatus::Rendered
        );
        harness.stage_theme(
            "vitrail",
            None,
            granted_vitrail(ThemeBundlePermissions {
                run_module: true,
                draw_overlay: true,
                ..Default::default()
            }),
        );
        harness.server.wait_for_theme_preparation();
        assert_eq!(
            harness.present(ScenePlaneKind::Normal, NO_A11Y, None).0,
            FrameStatus::Rendered
        );
        harness.server.wait_for_theme_module();
        assert_eq!(
            harness.present(ScenePlaneKind::Normal, NO_A11Y, None).0,
            FrameStatus::Rendered
        );

        let stride = 640 * 4;
        let size = (stride * 640) as usize;
        let empty_cap = scene_batch(
            77,
            1,
            vec![
                SceneDelta::UpsertNode(group_node(1, vec![])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        );
        let cap_slice = harness.write_batch(&empty_cap);

        let target = SealedMemfd::create("vitrail-capture", size, true).unwrap();
        let reply = harness.send(
            RendererMessage::SubmitCapture {
                output_id: 1,
                width: 640,
                height: 640,
                ring_slice: cap_slice,
                background_rgba: [0.0, 0.0, 0.0, 1.0],
                output_stride: stride,
                output_size_bytes: size as u64,
                target_present_ns: 2_000_000_000,
                pointer_pos: [0.0; 2],
                reduce_motion: false,
                high_contrast: false,
                screen_effects_off: false,
                host_card_shown: false,
                composite_desktop: true,
            },
            vec![target.try_clone_fd().unwrap()],
        );
        assert!(matches!(
            reply,
            RendererMessage::CaptureReady { ok: true, .. }
        ));
        let lit_normal = target
            .as_slice()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] != 0 || px[1] != 0 || px[2] != 0)
            .count();
        assert!(
            lit_normal > 0,
            "composited capture must render Vitrail's sanitized WASM decorations on the open desktop"
        );

        // When the live Normal tree marks an administrator authentication prompt (while the
        // capture scene itself omits credential anchors), composited capture must suppress the
        // theme module's decorations too.
        let auth_batch = scene_batch(
            1,
            99,
            vec![
                SceneDelta::Reset {
                    scene_id: SceneId(1),
                },
                SceneDelta::UpsertNode(SceneNode::new(
                    NodeId(50),
                    NodeKind::ControlAnchorNode {
                        control_id: "authentication:0:curtain".to_owned(),
                        role: seeddesk_scene::AUTHENTICATION_CONTROL_ROLE.to_owned(),
                        name: "Administrator prompt".to_owned(),
                        bounds: RectF::new(0.0, 0.0, 640.0, 640.0),
                        source: None,
                    },
                )),
                SceneDelta::UpsertNode(group_node(1, vec![50])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        );
        assert_eq!(
            harness
                .present(ScenePlaneKind::Normal, NO_A11Y, Some(&auth_batch))
                .0,
            FrameStatus::Rendered
        );
        let target_auth = SealedMemfd::create("vitrail-capture-auth", size, true).unwrap();
        let reply_auth = harness.send(
            RendererMessage::SubmitCapture {
                output_id: 1,
                width: 640,
                height: 640,
                ring_slice: RingSlice::EMPTY,
                background_rgba: [0.0, 0.0, 0.0, 1.0],
                output_stride: stride,
                output_size_bytes: size as u64,
                target_present_ns: 2_000_000_000,
                pointer_pos: [0.0; 2],
                reduce_motion: false,
                high_contrast: false,
                screen_effects_off: false,
                host_card_shown: false,
                composite_desktop: true,
            },
            vec![target_auth.try_clone_fd().unwrap()],
        );
        assert!(matches!(
            reply_auth,
            RendererMessage::CaptureReady { ok: true, .. }
        ));
        let lit_auth = target_auth
            .as_slice()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] != 0 || px[1] != 0 || px[2] != 0)
            .count();
        assert_eq!(
            lit_auth, 0,
            "composited capture must suppress theme module decorations while an administrator prompt is active"
        );
    }

    #[test]
    fn an_asset_repository_bundle_on_disk_goes_live_and_draws_its_material() {
        let folder = disk_bundle("live");
        let reference = "repository:demo:neon";
        let glow = derive_bundle_shader_id(reference, "glow");
        let mut harness = harness();
        harness.present(ScenePlaneKind::Normal, NO_A11Y, Some(&material_batch(glow)));
        assert_eq!(harness.pixel(1, 5, 5), BLACK);
        assert_eq!(
            harness.present(ScenePlaneKind::Normal, NO_A11Y, None).0,
            FrameStatus::ReusedIdle
        );

        harness.stage_theme(
            reference,
            Some(&folder.0),
            folder.granted(
                ThemeRepositoryAuthority::External {
                    module_sha256: None,
                },
                ThemeBundlePermissions {
                    draw_overlay: true,
                    ..Default::default()
                },
            ),
        );
        harness.server.wait_for_theme_preparation();
        let (status, _) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert_eq!(status, FrameStatus::Rendered);
        assert_eq!(harness.server.active_theme_name(), Some(reference));
        let receipt = harness.server.last_theme_switch().unwrap();
        assert_eq!(receipt.materials_installed, 1);
        assert!(!receipt.has_sandbox);
        assert!(harness
            .renderer()
            .material_shaders()
            .contains(derive_bundle_shader_id(reference, "glow")));
        assert!(!harness
            .renderer()
            .material_shaders()
            .contains(derive_bundle_shader_id("neon", "glow")));
        assert_eq!(harness.pixel(1, 5, 5), GREEN);
        assert_eq!(harness.pixel(1, 30, 30), GREEN);
    }

    fn repository_job(
        seq: u64,
        name: &str,
        folder: &BundleFolder,
        child: TestChild,
    ) -> ThemePrepareJob {
        ThemePrepareJob {
            seq,
            theme_name: name.to_owned(),
            bundle_dir: Some(folder.0.to_string_lossy().into_owned()),
            trust_mode: ThemeBundleTrustMode::AssetRepoExternal,
            vulkan: None,
            child,
        }
    }

    fn preparation_worker() -> ThemePrepareWorker {
        let compile = ShaderCompileWorker::new(shader_compile_worker_config(None)).unwrap();
        ThemePrepareWorker::spawn(compile).unwrap()
    }

    #[track_caller]
    fn child_started(events: &mpsc::Receiver<ChildEvent>) -> u32 {
        match events.recv().unwrap() {
            ChildEvent::Started { pid } => pid,
            other => panic!("expected a child to start, got {other:?}"),
        }
    }

    const KILLED: Option<i32> = Some(libc::SIGKILL);

    #[test]
    fn a_request_never_ends_its_own_preparation_child() {
        let folder = disk_bundle("own-child");
        let worker = preparation_worker();
        let events = worker.report_child_ends();
        worker.supersede(1);
        worker
            .submit(repository_job(
                1,
                "repository:demo:neon",
                &folder,
                TestChild::Serve,
            ))
            .unwrap();
        let pid = child_started(&events);
        assert_eq!(
            events.recv().unwrap(),
            ChildEvent::Ended {
                pid,
                signal: None,
                code: Some(0)
            }
        );
        let outcome = worker.outcomes.recv().unwrap();
        assert_eq!(outcome.seq, 1);
        outcome.result.unwrap();
    }

    #[test]
    fn a_newer_request_kills_the_older_ones_child_which_answers_nothing() {
        let (first, second) = (disk_bundle("first-of-two"), disk_bundle("second-of-two"));
        let worker = preparation_worker();
        let events = worker.report_child_ends();
        worker.supersede(1);
        worker
            .submit(repository_job(
                1,
                "repository:demo:first",
                &first,
                TestChild::Block,
            ))
            .unwrap();
        let blocked = child_started(&events);
        worker.supersede(2);
        worker
            .submit(repository_job(
                2,
                "repository:demo:second",
                &second,
                TestChild::Serve,
            ))
            .unwrap();
        assert_eq!(
            events.recv().unwrap(),
            ChildEvent::Ended {
                pid: blocked,
                signal: KILLED,
                code: None
            }
        );
        let served = child_started(&events);
        assert_eq!(
            events.recv().unwrap(),
            ChildEvent::Ended {
                pid: served,
                signal: None,
                code: Some(0)
            }
        );
        let outcome = worker.outcomes.recv().unwrap();
        assert_eq!(outcome.seq, 2);
        outcome.result.unwrap();
    }

    #[test]
    fn dropping_the_worker_kills_and_reaps_its_running_child() {
        let folder = disk_bundle("stopped");
        let worker = preparation_worker();
        let events = worker.report_child_ends();
        worker.supersede(1);
        worker
            .submit(repository_job(
                1,
                "repository:demo:neon",
                &folder,
                TestChild::Block,
            ))
            .unwrap();
        let pid = child_started(&events);
        drop(worker);
        assert_eq!(
            events.recv().unwrap(),
            ChildEvent::Ended {
                pid,
                signal: KILLED,
                code: None
            }
        );
    }

    #[test]
    fn a_newer_repository_theme_ends_the_preparation_of_the_one_before() {
        let (first, second) = (disk_bundle("staged-first"), disk_bundle("staged-second"));
        let (older, newer) = ("repository:demo:older", "repository:demo:newer");
        let mut harness = harness();
        let events = harness.server.theme_worker.report_child_ends();
        harness
            .server
            .theme_test_children
            .insert(older.to_owned(), TestChild::Block);
        harness.stage_theme(
            older,
            Some(&first.0),
            ThemeBundleTrustMode::AssetRepoExternal,
        );
        let blocked = child_started(&events);
        harness.stage_theme(
            newer,
            Some(&second.0),
            ThemeBundleTrustMode::AssetRepoExternal,
        );
        harness.server.wait_for_theme_preparation();
        assert_eq!(
            harness
                .server
                .ready_theme
                .as_ref()
                .map(|prepared| prepared.theme.name.as_str()),
            Some(newer)
        );
        assert!(!harness.server.pending_theme_clear);
        assert_eq!(
            events.recv().unwrap(),
            ChildEvent::Ended {
                pid: blocked,
                signal: KILLED,
                code: None
            }
        );
        assert!(harness.server.theme_worker.outcomes.try_recv().is_err());
    }

    #[track_caller]
    fn disk_bundle_with_module(
        name: &str,
        module: &[u8],
        origin: WasmOriginPolicy,
    ) -> BundleFolder {
        let folder = disk_bundle(name);
        let manifest = folder.0.join(ASSET_THEME_BUNDLE_MANIFEST_FILE);
        let mut theme = Theme::parse(&std::fs::read_to_string(manifest).unwrap()).unwrap();
        theme.bundle.as_mut().unwrap().wasm = Some(BundleWasmModule {
            path: "module.wasm".to_owned(),
            sha256: bundle_file_sha256(module),
            max_fuel_per_frame: 500_000,
            max_memory_bytes: 65_536,
            origin,
            allowed_layers: vec![WasmDecorationLayer::Background],
        });
        folder.write("module.wasm", module);
        folder.write(
            ASSET_THEME_BUNDLE_MANIFEST_FILE,
            serde_json::to_string(&theme).unwrap().as_bytes(),
        );
        folder
    }

    fn built_from_source() -> WasmOriginPolicy {
        WasmOriginPolicy::HermeticSourceBuild {
            source_manifest: "module/Cargo.toml".to_owned(),
            toolchain_pin: "1.95.0".to_owned(),
            source_sha256: "0".repeat(64),
        }
    }

    impl BundleFolder {
        #[track_caller]
        fn granted(
            &self,
            authority: ThemeRepositoryAuthority,
            permissions: ThemeBundlePermissions,
        ) -> ThemeBundleTrustMode {
            let bytes = std::fs::read(self.0.join(ASSET_THEME_BUNDLE_MANIFEST_FILE)).unwrap();
            let digest = ModuleDigest::parse(&bundle_file_sha256(&bytes)).unwrap();
            ThemeBundleTrustMode::AssetRepoGranted {
                request_sha256: [1; 32],
                manifest_sha256: digest.bytes(),
                authority,
                permissions,
            }
        }

        fn external(&self, module: &[u8], inputs: bool) -> ThemeBundleTrustMode {
            let digest = ModuleDigest::parse(&bundle_file_sha256(module)).unwrap();
            self.granted(
                ThemeRepositoryAuthority::External {
                    module_sha256: Some(digest.bytes()),
                },
                ThemeBundlePermissions {
                    run_module: true,
                    draw_overlay: true,
                    read_screen: inputs,
                    read_pointer: inputs,
                },
            )
        }

        fn co_dev(&self) -> ThemeBundleTrustMode {
            self.granted(
                ThemeRepositoryAuthority::CoDev,
                ThemeBundlePermissions {
                    run_module: true,
                    draw_overlay: true,
                    read_screen: true,
                    read_pointer: true,
                },
            )
        }
    }

    #[test]
    fn a_repository_classification_alone_never_loads_a_program_or_screen_pass() {
        let folder = disk_bundle_with_module("legacy", ONE_BOX_MODULE, built_from_source());
        let digest = ModuleDigest::parse(&bundle_file_sha256(ONE_BOX_MODULE))
            .unwrap()
            .bytes();
        std::fs::remove_file(folder.0.join("module.wasm")).unwrap();
        let mut harness = harness();
        harness.theme_frame(ScenePlaneKind::Normal, false);
        for mode in [
            ThemeBundleTrustMode::AssetRepoCoDevApproved,
            ThemeBundleTrustMode::AssetRepoExternal,
            ThemeBundleTrustMode::AssetRepoExternalApproved {
                module_sha256: digest,
            },
            ThemeBundleTrustMode::AssetRepoExternalSighted {
                module_sha256: Some(digest),
            },
            folder.granted(
                ThemeRepositoryAuthority::CoDev,
                ThemeBundlePermissions::default(),
            ),
        ] {
            harness.stage_theme("repository:demo:neon", Some(&folder.0), mode);
            harness.server.wait_for_theme_preparation();
            let ready = harness.server.ready_theme.as_ref().unwrap();
            assert!(ready.module.is_none());
            assert!(ready.materials.is_empty());
            assert_eq!(ready.assets.len(), 1);
            harness.theme_frame(ScenePlaneKind::Normal, false);
            assert_eq!(
                harness.server.active_permissions,
                ThemeBundlePermissions::default()
            );
        }
    }

    #[test]
    fn repository_materials_and_programs_have_separate_input_and_overlay_grants() {
        let folder =
            disk_bundle_with_module("separate-inputs", ONE_BOX_MODULE, built_from_source());
        let digest = ModuleDigest::parse(&bundle_file_sha256(ONE_BOX_MODULE))
            .unwrap()
            .bytes();
        let reference = "repository:demo:neon";
        let mut harness = harness();
        harness.theme_frame(ScenePlaneKind::Normal, false);
        for authority in [
            ThemeRepositoryAuthority::CoDev,
            ThemeRepositoryAuthority::External {
                module_sha256: Some(digest),
            },
        ] {
            for (read_screen, read_pointer, draw_overlay, run_module) in [
                (true, false, true, true),
                (false, true, true, true),
                (true, true, false, true),
                (false, false, true, false),
            ] {
                let permissions = ThemeBundlePermissions {
                    read_screen,
                    read_pointer,
                    draw_overlay,
                    run_module,
                };
                harness.stage_theme(
                    reference,
                    Some(&folder.0),
                    folder.granted(authority, permissions),
                );
                harness.server.wait_for_theme_preparation();
                let at = [7.0, 9.0];
                harness.present_at(ScenePlaneKind::Normal, NO_A11Y, None, at);
                let active = harness.server.theme_switcher.active_bundle().unwrap();
                assert_eq!(active.materials.len(), usize::from(draw_overlay));
                if draw_overlay {
                    assert_eq!(glow_marks(&harness), (!read_screen, !read_pointer));
                }
                assert_eq!(active.module.is_some(), run_module);
                if run_module {
                    harness.server.wait_for_theme_module();
                    let input = harness.server.theme_module.latest(1).unwrap().input;
                    assert_eq!(input.pointer_pos, if read_pointer { at } else { [0.0; 2] });
                } else {
                    assert!(!harness.server.theme_module.is_active());
                    assert!(harness.server.last_theme_decorations().is_none());
                }
            }
        }
    }

    #[test]
    fn revoking_a_program_free_screen_pass_drops_cached_pixels_before_preparation() {
        let folder = disk_bundle("overlay-withdrawal");
        let reference = "repository:demo:neon";
        let mut harness = harness();
        let glow = derive_bundle_shader_id(reference, "glow");
        harness.present(ScenePlaneKind::Normal, NO_A11Y, Some(&material_batch(glow)));
        let plain = harness.pixel(1, 5, 5);
        let mode = folder.granted(
            ThemeRepositoryAuthority::External {
                module_sha256: None,
            },
            ThemeBundlePermissions {
                draw_overlay: true,
                ..Default::default()
            },
        );
        harness.stage_theme(reference, Some(&folder.0), mode);
        harness.server.wait_for_theme_preparation();
        harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert_eq!(harness.pixel(1, 5, 5), GREEN);
        assert_ne!(plain, GREEN);
        assert_eq!(
            harness.server.theme_switcher.active_bundle().unwrap().trust,
            LEAST_TRUST
        );
        let hold = Arc::clone(&harness.server.theme_worker.hold);
        let held = hold.lock().unwrap();
        harness.stage_theme(
            reference,
            Some(&folder.0),
            ThemeBundleTrustMode::AssetRepoExternal,
        );
        harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert!(harness.server.theme_preparation_pending());
        assert_eq!(harness.pixel(1, 5, 5), plain);
        assert!(!harness.renderer().material_shaders().contains(glow));
        drop(held);
        harness.server.wait_for_theme_preparation();
        harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert_eq!(harness.pixel(1, 5, 5), plain);
    }

    #[test]
    fn a_changed_module_under_an_approved_commit_does_not_run() {
        let reference = "repository:demo:neon";
        let mut other = ONE_BOX_MODULE.to_vec();
        section(0, b"\x03pad", &mut other);
        let declared = disk_bundle_with_module("changed", &other, built_from_source());
        let swapped = disk_bundle_with_module("swapped", ONE_BOX_MODULE, built_from_source());
        swapped.write("module.wasm", &other);
        for folder in [declared, swapped] {
            let mut harness = harness();
            harness.theme_frame(ScenePlaneKind::Normal, false);
            harness.stage_theme(
                reference,
                Some(&folder.0),
                folder.external(ONE_BOX_MODULE, false),
            );
            harness.server.wait_for_theme_preparation();
            harness.theme_frame(ScenePlaneKind::Normal, false);
            assert_eq!(harness.server.active_theme_name(), None);
            assert!(!harness.server.theme_switcher.has_active_module());
        }
    }

    #[test]
    fn a_co_developed_bundle_made_external_stops_at_once_and_leaves_when_refused() {
        let reference = "repository:demo:neon";
        let large = padded_module(ONE_BOX_MODULE, 1024 * 1024 + 1024);
        for (module, approved) in [(ONE_BOX_MODULE, false), (&large[..], true)] {
            let folder = disk_bundle_with_module("made-external", module, built_from_source());
            let mode = if approved {
                folder.external(module, false)
            } else {
                ThemeBundleTrustMode::AssetRepoExternal
            };
            let mut harness = harness();
            harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&desktop_batch()));
            let plain = harness.pixel(1, 4, 4);
            harness.stage_theme(reference, Some(&folder.0), folder.co_dev());
            harness.server.wait_for_theme_preparation();
            for _ in 0..2 {
                harness.theme_frame(ScenePlaneKind::Normal, false);
            }
            assert_ne!(harness.pixel(1, 4, 4), plain);
            assert!(matches!(
                harness.server.theme_switcher.active_bundle().unwrap().trust,
                WasmTrustContext::CoDevRepository { .. }
            ));
            assert_eq!(glow_marks(&harness), (false, false));
            let hold = Arc::clone(&harness.server.theme_worker.hold);
            let held = hold.lock().unwrap();
            harness.stage_theme(reference, Some(&folder.0), mode);
            harness.theme_frame(ScenePlaneKind::Normal, false);
            assert!(harness.server.theme_preparation_pending());
            assert_eq!(harness.pixel(1, 4, 4), plain, "{mode:?}");
            assert!(!harness.server.theme_switcher.has_active_module());
            assert!(harness.server.active_theme_name().is_none());
            assert!(harness.renderer().material_shaders().is_empty());
            drop(held);
            harness.server.wait_for_theme_preparation();
            harness.theme_frame(ScenePlaneKind::Normal, false);
            assert_eq!(
                harness.server.active_theme_name(),
                (!approved).then_some(reference)
            );
            assert!(!harness.server.theme_switcher.has_active_module());
            assert!(harness.renderer().material_shaders().is_empty());
        }
    }

    #[test]
    fn a_failed_restage_cannot_keep_a_previously_granted_program() {
        let reference = "repository:demo:neon";
        for co_dev in [true, false] {
            for another_commit in [true, false] {
                let folder =
                    disk_bundle_with_module("same-trust", ONE_BOX_MODULE, built_from_source());
                let next =
                    disk_bundle_with_module("same-trust-next", ONE_BOX_MODULE, built_from_source());
                let mode = if co_dev {
                    folder.co_dev()
                } else {
                    folder.external(ONE_BOX_MODULE, false)
                };
                let mut harness = harness();
                harness.theme_frame(ScenePlaneKind::Normal, false);
                harness.stage_theme(reference, Some(&folder.0), mode);
                harness.server.wait_for_theme_preparation();
                harness.theme_frame(ScenePlaneKind::Normal, false);
                assert!(harness.server.theme_switcher.has_active_module());
                let replacement = if another_commit { &next } else { &folder };
                let mut bytes =
                    std::fs::read(replacement.0.join(ASSET_THEME_BUNDLE_MANIFEST_FILE)).unwrap();
                bytes.push(b' ');
                replacement.write(ASSET_THEME_BUNDLE_MANIFEST_FILE, &bytes);
                harness.stage_theme(reference, Some(&replacement.0), mode);
                harness.server.wait_for_theme_preparation();
                harness.theme_frame(ScenePlaneKind::Normal, false);
                assert!(harness.server.active_theme_name().is_none());
                assert!(!harness.server.theme_switcher.has_active_module());
            }
        }
    }

    #[test]
    fn an_approval_moved_to_another_commit_with_the_same_module_stops_the_earlier_bundle() {
        let reference = "repository:demo:neon";
        let next = BundleFolder::new("another-commit");
        next.write(ASSET_THEME_BUNDLE_MANIFEST_FILE, b"{ not a theme");
        let folder = disk_bundle_with_module("one-commit", ONE_BOX_MODULE, built_from_source());
        let mode = folder.external(ONE_BOX_MODULE, false);
        let mut harness = harness();
        harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&desktop_batch()));
        let plain = harness.pixel(1, 4, 4);
        harness.stage_theme(reference, Some(&folder.0), mode);
        harness.server.wait_for_theme_preparation();
        for _ in 0..2 {
            harness.theme_frame(ScenePlaneKind::Normal, false);
        }
        assert_ne!(harness.pixel(1, 4, 4), plain);

        let hold = Arc::clone(&harness.server.theme_worker.hold);
        let held = hold.lock().unwrap();
        harness.stage_theme(reference, Some(&next.0), mode);
        harness.theme_frame(ScenePlaneKind::Normal, false);
        assert!(harness.server.theme_preparation_pending());
        assert!(!harness.server.theme_switcher.has_active_module());
        assert_eq!(harness.pixel(1, 4, 4), plain);
        drop(held);
        harness.server.wait_for_theme_preparation();
        harness.theme_frame(ScenePlaneKind::Normal, false);
        assert_eq!(harness.server.active_theme_name(), None);

        let moved = disk_bundle_with_module("third-commit", ONE_BOX_MODULE, built_from_source());
        harness.stage_theme(reference, Some(&moved.0), mode);
        harness.server.wait_for_theme_preparation();
        harness.theme_frame(ScenePlaneKind::Normal, false);
        assert!(harness.server.theme_switcher.has_active_module());
    }

    #[test]
    fn every_granted_module_stops_while_another_theme_is_prepared() {
        let reference = "repository:demo:neon";
        let folder = disk_bundle_with_module("leaving", ONE_BOX_MODULE, built_from_source());
        let other = disk_bundle_with_module("arriving", ONE_BOX_MODULE, built_from_source());
        for mode in [folder.co_dev(), folder.external(ONE_BOX_MODULE, false)] {
            let mut harness = harness();
            harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&desktop_batch()));
            let plain = harness.pixel(1, 4, 4);
            harness.stage_theme(reference, Some(&folder.0), mode);
            harness.server.wait_for_theme_preparation();
            for _ in 0..2 {
                harness.theme_frame(ScenePlaneKind::Normal, false);
            }
            let drawn = harness.pixel(1, 4, 4);
            assert_ne!(drawn, plain);

            let hold = Arc::clone(&harness.server.theme_worker.hold);
            let held = hold.lock().unwrap();
            harness.stage_theme("repository:demo:dusk", Some(&other.0), mode);
            for _ in 0..3 {
                harness.theme_frame(ScenePlaneKind::Normal, false);
                assert!(harness.server.theme_preparation_pending());
                assert!(harness.server.active_theme_name().is_none());
                assert_eq!(harness.pixel(1, 4, 4), plain, "{mode:?}");
            }
            assert!(!harness.server.theme_switcher.has_active_module());
            assert!(harness.renderer().material_shaders().is_empty());
            drop(held);
            harness.server.wait_for_theme_preparation();
            harness.theme_frame(ScenePlaneKind::Normal, false);
            assert_eq!(
                harness.server.active_theme_name(),
                Some("repository:demo:dusk")
            );
            assert!(
                harness.server.theme_switcher.has_active_module(),
                "{mode:?}"
            );
        }
    }

    fn desktop_with_control(sequence: u64, role: Option<&str>) -> SceneDeltaBatch {
        let mut children = Vec::new();
        let mut deltas = Vec::new();
        if let Some(role) = role {
            children.push(3);
            deltas.push(SceneDelta::UpsertNode(SceneNode::new(
                NodeId(3),
                NodeKind::ControlAnchorNode {
                    control_id: "shown".into(),
                    role: role.into(),
                    name: "Shown".into(),
                    bounds: RectF::new(2.0, 2.0, 10.0, 10.0),
                    source: None,
                },
            )));
        }
        deltas.push(SceneDelta::UpsertNode(group_node(1, children)));
        deltas.push(SceneDelta::SetRoot(Some(NodeId(1))));
        scene_batch(1, sequence, deltas)
    }

    #[test]
    fn modules_of_every_trust_lose_the_pointer_while_it_may_tell_what_is_typed() {
        let precompiled = WasmOriginPolicy::PrecompiledWithApproval {
            artifact_sha256: bundle_file_sha256(ONE_BOX_MODULE),
            source_url: "https://example.invalid/module.wasm".to_owned(),
        };
        let folder = disk_bundle_with_module("pointer", ONE_BOX_MODULE, precompiled);
        for (mode, sighted) in [
            (folder.external(ONE_BOX_MODULE, false), false),
            (folder.external(ONE_BOX_MODULE, true), true),
            (folder.co_dev(), true),
        ] {
            let mut harness = harness();
            let mut sequence = 0;
            harness.theme_frame_with(
                ScenePlaneKind::Normal,
                false,
                Some(&desktop_with_control(1, None)),
            );
            sequence += 1;
            harness.stage_theme("repository:demo:neon", Some(&folder.0), mode);
            harness.server.wait_for_theme_preparation();
            let seen = |harness: &mut RendererTestHarness,
                        batch: Option<&SceneDeltaBatch>,
                        at: [f32; 2]| {
                harness.present_at(ScenePlaneKind::Normal, NO_A11Y, batch, at);
                harness.server.wait_for_theme_module();
                let input = harness.server.theme_module.latest(1).unwrap().input;
                assert_eq!(input.pointer_vel, [0.0, 0.0]);
                input.pointer_pos
            };
            let free = |at: [f32; 2]| if sighted { at } else { [0.0, 0.0] };
            assert_eq!(seen(&mut harness, None, [5.0, 6.0]), free([5.0, 6.0]));
            for role in [
                seeddesk_scene::ONSCREEN_KEYBOARD_CONTROL_ROLE,
                seeddesk_scene::DIALOG_CONTROL_ROLE,
            ] {
                sequence += 1;
                let shown = desktop_with_control(sequence, Some(role));
                let before = harness
                    .server
                    .theme_module
                    .latest(1)
                    .unwrap()
                    .input
                    .frame_seq;
                for (batch, at) in [
                    (Some(&shown), [5.0, 6.0]),
                    (None, [7.0, 8.0]),
                    (None, [90.0, 9.0]),
                ] {
                    let (_, animates) =
                        harness.present_at(ScenePlaneKind::Normal, NO_A11Y, batch, at);
                    harness.server.wait_for_theme_module();
                    assert!(!animates, "{role}");
                    assert!(harness.server.last_theme_decorations().is_none());
                    assert_eq!(
                        harness
                            .server
                            .theme_module
                            .latest(1)
                            .unwrap()
                            .input
                            .frame_seq,
                        before,
                        "{role}"
                    );
                    assert_eq!(harness.pixel(1, 4, 4), BLACK, "{role}");
                }
                sequence += 1;
                let hidden = desktop_with_control(sequence, None);
                for batch in [Some(&hidden), None] {
                    let at = [90.0, 9.0];
                    assert_eq!(seen(&mut harness, batch, at), [0.0; 2], "{role}");
                }
                assert_eq!(
                    seen(&mut harness, None, [5.0, 6.0]),
                    free([5.0, 6.0]),
                    "{role}"
                );
            }
            harness.host_card_shown = true;
            assert_eq!(seen(&mut harness, None, [5.0, 7.0]), [0.0; 2]);
            harness.host_card_shown = false;
            assert_eq!(seen(&mut harness, None, [5.0, 7.0]), [0.0; 2]);
            assert_eq!(seen(&mut harness, None, [5.0, 6.0]), free([5.0, 6.0]));
            harness.present_at(ScenePlaneKind::Exclusive, NO_A11Y, None, [4.0, 4.0]);
            assert_eq!(seen(&mut harness, None, [4.0, 4.0]), [0.0; 2]);
            assert_eq!(seen(&mut harness, None, [4.0, 5.0]), free([4.0, 5.0]));
        }

        // A built-in theme module with pointer input keeps running and reading
        // the pointer over dialogs, the On-screen Keyboard and host cards, and
        // still pauses and loses the pointer on authentication prompts and
        // ScenePlane::Exclusive.
        let mut harness = harness();
        let mut sequence = 1;
        harness.theme_frame_with(
            ScenePlaneKind::Normal,
            false,
            Some(&desktop_with_control(sequence, None)),
        );
        let built_in = prepared_with(
            "vitrail",
            ONE_BOX_MODULE,
            vec![WasmDecorationLayer::Background],
            false,
        );
        harness.server.stage_prepared_theme_bundle(built_in);
        let seen =
            |harness: &mut RendererTestHarness, batch: Option<&SceneDeltaBatch>, at: [f32; 2]| {
                harness.present_at(ScenePlaneKind::Normal, NO_A11Y, batch, at);
                harness.server.wait_for_theme_module();
                harness
                    .server
                    .theme_module
                    .latest(1)
                    .unwrap()
                    .input
                    .pointer_pos
            };
        assert_eq!(seen(&mut harness, None, [5.0, 6.0]), [5.0, 6.0]);
        for role in [
            seeddesk_scene::ONSCREEN_KEYBOARD_CONTROL_ROLE,
            seeddesk_scene::DIALOG_CONTROL_ROLE,
        ] {
            sequence += 1;
            let shown = desktop_with_control(sequence, Some(role));
            assert_eq!(
                seen(&mut harness, Some(&shown), [11.0, 12.0]),
                [11.0, 12.0],
                "{role}"
            );
            sequence += 1;
            let hidden = desktop_with_control(sequence, None);
            assert_eq!(
                seen(&mut harness, Some(&hidden), [13.0, 14.0]),
                [13.0, 14.0],
                "{role}"
            );
        }
        harness.host_card_shown = true;
        assert_eq!(seen(&mut harness, None, [15.0, 16.0]), [15.0, 16.0]);
        harness.host_card_shown = false;
        // Authentication prompts pause even built-in modules and withhold the pointer.
        sequence += 1;
        let auth =
            desktop_with_control(sequence, Some(seeddesk_scene::AUTHENTICATION_CONTROL_ROLE));
        let before_auth = harness
            .server
            .theme_module
            .latest(1)
            .unwrap()
            .input
            .frame_seq;
        harness.present_at(ScenePlaneKind::Normal, NO_A11Y, Some(&auth), [17.0, 18.0]);
        harness.server.wait_for_theme_module();
        assert_eq!(
            harness
                .server
                .theme_module
                .latest(1)
                .unwrap()
                .input
                .frame_seq,
            before_auth
        );
        sequence += 1;
        let cleared = desktop_with_control(sequence, None);
        assert_eq!(seen(&mut harness, Some(&cleared), [17.0, 18.0]), [0.0; 2]);
        assert_eq!(seen(&mut harness, None, [19.0, 20.0]), [19.0, 20.0]);
        // Exclusive plane pauses built-in modules and withholds the pointer until it moves.
        harness.present_at(ScenePlaneKind::Exclusive, NO_A11Y, None, [4.0, 4.0]);
        assert_eq!(seen(&mut harness, None, [4.0, 4.0]), [0.0; 2]);
        assert_eq!(seen(&mut harness, None, [4.0, 5.0]), [4.0, 5.0]);
    }

    #[test]
    fn a_module_counts_its_own_ticks() {
        let mut harness = harness();
        harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&desktop_batch()));
        harness.server.stage_prepared_theme_bundle(prepared_with(
            "ember",
            ONE_BOX_MODULE,
            vec![WasmDecorationLayer::Background],
            false,
        ));
        for tick in 0..3 {
            for nonce in 0..5 {
                harness.send(RendererMessage::Ping { nonce }, Vec::new());
            }
            harness.theme_frame(ScenePlaneKind::Normal, false);
            harness.server.wait_for_theme_module();
            let finished = harness.server.theme_module.latest(1).unwrap();
            assert_eq!(finished.input.frame_seq, tick);
        }
    }

    #[test]
    fn an_approved_external_module_runs_and_an_unapproved_one_is_refused() {
        let reference = "repository:demo:neon";
        let precompiled = WasmOriginPolicy::PrecompiledWithApproval {
            artifact_sha256: bundle_file_sha256(ONE_BOX_MODULE),
            source_url: "https://example.invalid/module.wasm".to_owned(),
        };
        for (name, origin) in [
            ("approved-hermetic", built_from_source()),
            ("approved-precompiled", precompiled),
        ] {
            let folder = disk_bundle_with_module(name, ONE_BOX_MODULE, origin);
            let mut harness = harness();
            harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&desktop_batch()));

            harness.stage_theme(
                reference,
                Some(&folder.0),
                ThemeBundleTrustMode::AssetRepoExternal,
            );
            harness.server.wait_for_theme_preparation();
            harness.theme_frame(ScenePlaneKind::Normal, false);
            assert_eq!(
                harness.server.active_theme_name(),
                Some(reference),
                "{name}"
            );
            assert!(!harness.server.theme_switcher.has_active_module());
            assert!(harness.renderer().material_shaders().is_empty(), "{name}");

            harness.stage_theme(
                reference,
                Some(&folder.0),
                folder.external(ONE_BOX_MODULE, false),
            );
            harness.server.wait_for_theme_preparation();
            harness.theme_frame(ScenePlaneKind::Normal, false);
            assert_eq!(harness.server.active_theme_name(), Some(reference));
            assert!(harness.server.last_theme_switch().unwrap().has_sandbox);
            harness.theme_frame(ScenePlaneKind::Normal, false);
            assert_eq!(
                harness
                    .server
                    .last_theme_decorations()
                    .expect("its module runs")
                    .decorations
                    .len(),
                1,
                "{name}"
            );
        }
    }

    #[test]
    fn an_approved_external_theme_is_held_to_the_strict_budgets() {
        let module = padded_module(ONE_BOX_MODULE, 1024 * 1024 + 1024);
        let folder = disk_bundle_with_module("strict-module", &module, built_from_source());
        for (mode, live) in [
            (folder.external(&module, false), false),
            (folder.co_dev(), true),
        ] {
            let mut harness = harness();
            harness.theme_frame(ScenePlaneKind::Normal, false);
            harness.stage_theme("repository:demo:neon", Some(&folder.0), mode);
            harness.server.wait_for_theme_preparation();
            harness.theme_frame(ScenePlaneKind::Normal, false);
            assert_eq!(
                harness.server.active_theme_name().is_some(),
                live,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn withdrawing_an_approval_takes_the_modules_decorations_off_every_display() {
        let reference = "repository:demo:neon";
        let approved = disk_bundle_with_module("withdrawn", ONE_BOX_MODULE, built_from_source());
        let refused = BundleFolder::new("withdrawn-next");
        refused.write(ASSET_THEME_BUNDLE_MANIFEST_FILE, b"{ not a theme");
        for (next, mode) in [
            (&approved, ThemeBundleTrustMode::AssetRepoExternal),
            (&refused, refused.external(b"another module", false)),
        ] {
            let mut harness = harness();
            harness.configure_output(2, SIZE, SIZE, 60_000);
            harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&desktop_batch()));
            harness.theme_frame_of(2, 3_000_000_000);
            let corner =
                |harness: &RendererTestHarness| [harness.pixel(1, 4, 4), harness.pixel(2, 4, 4)];
            let plain = corner(&harness);

            harness.stage_theme(
                reference,
                Some(&approved.0),
                approved.external(ONE_BOX_MODULE, false),
            );
            harness.server.wait_for_theme_preparation();
            for refresh in 1..3 {
                harness.theme_frame(ScenePlaneKind::Normal, false);
                harness.theme_frame_of(2, 3_000_000_000 + refresh * 16_666_667);
            }
            let decorated = corner(&harness);
            assert_ne!(decorated[0], plain[0], "{mode:?}: the first display");
            assert_ne!(decorated[1], plain[1], "{mode:?}: the second display");

            let hold = Arc::clone(&harness.server.theme_worker.hold);
            let held = hold.lock().unwrap();
            harness.stage_theme(reference, Some(&next.0), mode);
            harness.theme_frame(ScenePlaneKind::Normal, false);
            harness.theme_frame_of(2, 3_050_000_001);
            assert!(harness.server.theme_preparation_pending());
            assert_eq!(corner(&harness), plain, "{mode:?}: while it prepares");
            assert!(!harness.server.theme_switcher.has_active_module());
            assert!(harness.server.last_theme_decorations().is_none());
            drop(held);

            harness.server.wait_for_theme_preparation();
            harness.theme_frame(ScenePlaneKind::Normal, false);
            harness.theme_frame_of(2, 3_066_666_668);
            assert_eq!(corner(&harness), plain, "{mode:?}: once settled");
            let static_only = mode == ThemeBundleTrustMode::AssetRepoExternal;
            assert_eq!(
                harness.server.active_theme_name(),
                static_only.then_some(reference),
                "{mode:?}"
            );
            assert!(!harness.server.theme_switcher.has_active_module());
            assert!(harness.renderer().material_shaders().is_empty());

            harness.stage_theme(
                reference,
                Some(&approved.0),
                approved.external(ONE_BOX_MODULE, false),
            );
            harness.server.wait_for_theme_preparation();
            for refresh in 0..2 {
                harness.theme_frame(ScenePlaneKind::Normal, false);
                harness.theme_frame_of(2, 3_100_000_000 + refresh * 16_666_667);
            }
            assert_eq!(corner(&harness), decorated, "{mode:?}: approved again");
        }
    }

    #[test]
    fn a_restage_refused_on_its_vblank_leaves_no_bundle_of_a_withdrawn_module() {
        let reference = "repository:demo:neon";
        let folder = disk_bundle_with_module("vblank", ONE_BOX_MODULE, built_from_source());
        let mut harness = harness();
        harness.theme_frame(ScenePlaneKind::Normal, false);
        harness.stage_theme(
            reference,
            Some(&folder.0),
            folder.external(ONE_BOX_MODULE, false),
        );
        harness.server.wait_for_theme_preparation();
        harness.theme_frame(ScenePlaneKind::Normal, false);
        assert!(harness.server.theme_switcher.has_active_module());

        harness.stage_theme(reference, Some(&folder.0), folder.co_dev());
        harness.server.wait_for_theme_preparation();
        harness.server.ready_theme.as_mut().unwrap().materials[0].shader_id =
            seeddesk_render::effects::BuiltinEffect::Scanlines.shader_id();
        harness.theme_frame(ScenePlaneKind::Normal, false);
        assert_eq!(harness.server.active_theme_name(), None);
        assert!(harness.server.last_theme_decorations().is_none());
        assert!(harness.renderer().material_shaders().is_empty());
    }

    #[test]
    fn original_clears_the_active_bundle_and_a_stale_preparation_never_goes_live() {
        let mut harness = harness();
        harness.stage_theme("sci-fi", None, ThemeBundleTrustMode::BuiltIn);
        harness.server.wait_for_theme_preparation();
        harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert_eq!(harness.server.active_theme_name(), Some("sci-fi"));
        let shaders: Vec<_> = seeddesk_render::theme_bundle::SHIPPED_MATERIALS
            .iter()
            .filter(|material| material.theme == "sci-fi")
            .map(|material| derive_bundle_shader_id("sci-fi", material.id))
            .collect();
        assert_eq!(
            harness.present(ScenePlaneKind::Normal, NO_A11Y, None).0,
            FrameStatus::ReusedIdle
        );

        harness.stage_theme("original", None, ThemeBundleTrustMode::Clear);
        assert!(!harness.server.theme_preparation_pending());
        let (status, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert_eq!(status, FrameStatus::Rendered);
        assert!(!animating);
        assert_eq!(harness.server.active_theme_name(), None);
        assert_eq!(harness.server.active_theme_generation(), 2);
        assert!(shaders
            .iter()
            .all(|id| !harness.renderer().material_shaders().contains(*id)));
        assert!(harness.server.last_theme_decorations().is_none());

        let hold = Arc::clone(&harness.server.theme_worker.hold);
        let held = hold.lock().unwrap();
        harness.stage_theme("paper", None, ThemeBundleTrustMode::BuiltIn);
        assert!(harness.server.theme_preparation_pending());
        harness.stage_theme("original", None, ThemeBundleTrustMode::Clear);
        assert!(!harness.server.theme_preparation_pending());
        drop(held);
        for _ in 0..3 {
            let (_, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
            assert!(!animating);
        }
        harness.stage_theme("conversation-pit", None, ThemeBundleTrustMode::BuiltIn);
        harness.server.wait_for_theme_preparation();
        harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert_eq!(harness.server.active_theme_name(), Some("conversation-pit"));
        assert_eq!(harness.server.active_theme_generation(), 3);
    }

    #[test]
    fn a_pending_preparation_wakes_the_broker_once_instead_of_animating() {
        let mut harness = harness();
        let wake = harness
            .frame_wake
            .take()
            .expect("the broker takes the wake");
        harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        let readable_now = |fd: &OwnedFd| {
            seeddesk_wait::ready(fd, seeddesk_wait::Interest::Readable, &seeddesk_wait::Now)
                .unwrap()
        };
        let hold = Arc::clone(&harness.server.theme_worker.hold);
        let held = hold.lock().unwrap();
        harness.stage_theme("sci-fi", None, ThemeBundleTrustMode::BuiltIn);
        for _ in 0..2 {
            let (_, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
            assert!(!animating, "woken for, not presented every refresh");
            assert!(!harness.last_theme_settled);
            assert_eq!(harness.server.active_theme_name(), None);
        }
        assert!(!readable_now(&wake), "nothing prepared yet");
        drop(held);
        assert!(seeddesk_wait::ready(
            &wake,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Forever
        )
        .unwrap());
        let (_, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert!(!animating);
        assert!(
            harness.last_theme_settled,
            "the woken frame commits and draws it"
        );
        assert_eq!(harness.server.active_theme_name(), Some("sci-fi"));
    }

    #[test]
    fn a_pending_preparation_asks_for_vblanks_until_it_is_live_and_a_refused_one_stops() {
        let mut harness =
            RendererTestHarness::theme_with_minor(SIZE, RENDERER_FRAME_WAKE_MINOR - 1);
        assert!(harness.frame_wake.is_none());
        harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        let hold = Arc::clone(&harness.server.theme_worker.hold);

        let held = hold.lock().unwrap();
        harness.stage_theme("paper", None, ThemeBundleTrustMode::BuiltIn);
        harness.stage_theme("sci-fi", None, ThemeBundleTrustMode::BuiltIn);
        for _ in 0..2 {
            let (_, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
            assert!(
                animating,
                "an idle display keeps presenting until the theme is live"
            );
            assert!(
                !harness.last_theme_settled,
                "theme_settled must stay false while background preparation is pending"
            );
            assert_eq!(harness.server.active_theme_name(), None);
        }
        drop(held);
        harness.server.wait_for_theme_preparation();
        harness.present(ScenePlaneKind::Exclusive, NO_A11Y, None);
        assert!(
            !harness.last_theme_settled,
            "Exclusive frames must not report theme_settled=true"
        );
        let (_, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert!(!animating);
        assert!(
            harness.last_theme_settled,
            "Normal frame after commit and draw must report theme_settled=true"
        );
        assert_eq!(harness.server.active_theme_name(), Some("sci-fi"));
        assert_eq!(harness.server.active_theme_generation(), 1);

        let folder = BundleFolder::new("malformed");
        folder.write(ASSET_THEME_BUNDLE_MANIFEST_FILE, b"{ not a theme");
        harness.stage_theme(
            "sci-fi",
            Some(&folder.0),
            ThemeBundleTrustMode::AssetRepoExternal,
        );
        harness.server.wait_for_theme_preparation();
        let (_, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert!(!animating);
        assert_eq!(harness.server.active_theme_name(), Some("sci-fi"));
        assert_eq!(harness.server.active_theme_generation(), 1);

        harness.stage_theme(
            "repository:demo:broken",
            Some(&folder.0),
            ThemeBundleTrustMode::AssetRepoExternal,
        );
        harness.server.wait_for_theme_preparation();
        for _ in 0..3 {
            let (status, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
            assert_ne!(status, FrameStatus::Rejected);
            assert!(!animating);
        }
        assert_eq!(harness.server.active_theme_name(), None);
        assert_eq!(harness.server.active_theme_generation(), 2);
        assert!(harness.renderer().material_shaders().is_empty());

        harness.stage_theme(
            "repository:demo:missing",
            Some(std::path::Path::new("/nonexistent/seeddesk/theme/bundle")),
            ThemeBundleTrustMode::AssetRepoCoDevApproved,
        );
        harness.server.wait_for_theme_preparation();
        let (_, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert!(!animating);
        assert!(harness.last_theme_settled);
        assert_eq!(harness.server.active_theme_name(), None);
    }

    #[test]
    fn a_failed_switch_to_another_theme_stops_the_previous_themes_module_and_materials() {
        let aurora_glow = derive_bundle_shader_id("aurora", "glow");
        for refused_on_vblank in [false, true] {
            let mut harness = harness();
            harness
                .server
                .stage_prepared_theme_bundle(prepared("aurora"));
            let (_, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
            assert!(animating, "the module runs");
            assert!(harness.renderer().material_shaders().contains(aurora_glow));

            if refused_on_vblank {
                let mut borealis = prepared("borealis");
                borealis.materials[0].shader_id =
                    seeddesk_render::effects::BuiltinEffect::Scanlines.shader_id();
                harness.server.stage_prepared_theme_bundle(borealis);
            } else {
                let folder = BundleFolder::new("refused-switch");
                folder.write(ASSET_THEME_BUNDLE_MANIFEST_FILE, b"{ not a theme");
                harness.stage_theme(
                    "repository:demo:broken",
                    Some(&folder.0),
                    ThemeBundleTrustMode::AssetRepoExternal,
                );
                harness.server.wait_for_theme_preparation();
            }
            let (status, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
            assert_eq!(status, FrameStatus::Rendered, "{refused_on_vblank}");
            assert!(!animating, "{refused_on_vblank}: no module runs any more");
            assert_eq!(harness.server.active_theme_name(), None);
            assert!(!harness.server.theme_switcher.has_active_module());
            assert!(harness.server.last_theme_decorations().is_none());
            assert!(harness.renderer().material_shaders().is_empty());
            assert_eq!(
                harness.present(ScenePlaneKind::Normal, NO_A11Y, None),
                (FrameStatus::ReusedIdle, false),
                "{refused_on_vblank}"
            );
        }
    }

    #[test]
    fn a_stopped_preparation_thread_fails_its_request_once_and_stops_asking_for_vblanks() {
        for minor in [RENDERER_FRAME_WAKE_MINOR - 1, RENDERER_PROTOCOL_MINOR] {
            stopped_preparation(minor);
        }
    }

    fn stopped_preparation(minor: u16) {
        let mut harness = RendererTestHarness::theme_with_minor(SIZE, minor);
        harness
            .server
            .stage_prepared_theme_bundle(prepared("aurora"));
        harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert_eq!(harness.server.active_theme_name(), Some("aurora"));

        let (worker, jobs, outcomes) = ThemePrepareWorker::detached();
        harness.server.theme_worker = worker;
        harness.stage_theme("paper", None, ThemeBundleTrustMode::BuiltIn);
        assert_eq!(jobs.try_recv().unwrap().theme_name, "paper");
        assert!(harness.server.theme_preparation_pending());
        let (_, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert_eq!(animating, minor < RENDERER_FRAME_WAKE_MINOR);
        assert!(harness.server.theme_preparation_pending());
        assert!(!harness.server.theme_module.is_active());
        assert!(harness.renderer().material_shaders().is_empty());

        drop(outcomes);
        let (_, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert!(!animating);
        assert!(!harness.server.theme_preparation_pending());
        assert_eq!(harness.server.active_theme_name(), None);
        assert!(harness.renderer().material_shaders().is_empty());
        for _ in 0..2 {
            assert_eq!(
                harness.present(ScenePlaneKind::Normal, NO_A11Y, None),
                (FrameStatus::ReusedIdle, false)
            );
        }
    }

    #[test]
    fn a_shipped_svg_emblem_draws_through_an_image_node_once_its_theme_is_live() {
        let mut harness = harness();
        let seal = seeddesk_render::theme_bundle::derive_bundle_resource_id("paper", "paper-seal");
        let batch = single_node_batch(
            1,
            1,
            false,
            SceneNode::new(
                NodeId(1),
                NodeKind::Image {
                    bounds: RectF::new(0.0, 0.0, SIZE as f32, SIZE as f32),
                    source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                    resource_id: seal,
                    tint: ColorRgba::WHITE,
                    sampling: seeddesk_scene::ImageSampling::ExactBox,
                },
            ),
        );
        harness.present(ScenePlaneKind::Normal, NO_A11Y, Some(&batch));
        assert_eq!(
            harness.pixel(1, 16, 16),
            BLACK,
            "nothing before Paper is live"
        );

        harness.stage_theme("paper", None, ThemeBundleTrustMode::BuiltIn);
        harness.server.wait_for_theme_preparation();
        let (status, _) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert_eq!(status, FrameStatus::Rendered);
        let ink = [0x2b, 0x21, 0x18, 0xff];
        let centre = harness.pixel(1, 16, 16);
        assert!(
            centre.iter().zip(ink).all(|(c, e)| c.abs_diff(e) <= 2),
            "{centre:?}"
        );
        assert_eq!(harness.pixel(1, 16, 6), BLACK);

        harness.stage_theme("original", None, ThemeBundleTrustMode::Clear);
        harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert_eq!(harness.pixel(1, 16, 16), BLACK, "gone with Paper");
    }

    #[test]
    fn a_shipped_material_reading_neither_clock_nor_pointer_lets_the_desktop_go_idle() {
        let mut harness = harness();
        harness.stage_theme("paper", None, ThemeBundleTrustMode::BuiltIn);
        harness.server.wait_for_theme_preparation();
        harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert_eq!(harness.server.active_theme_name(), Some("paper"));

        let fiber = derive_bundle_shader_id("paper", "paper-rag-fiber");
        let uniforms = seeddesk_render::theme_bundle::SHIPPED_MATERIALS
            .iter()
            .find(|material| material.id == "paper-rag-fiber")
            .unwrap()
            .uniforms;
        let mut batch = material_batch(fiber);
        if let SceneDelta::UpsertNode(node) = &mut batch.deltas[0] {
            if let NodeKind::MaterialPass { uniforms: u, .. } = &mut node.kind {
                *u = uniforms;
            }
        }
        let (status, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, Some(&batch));
        assert_eq!(status, FrameStatus::Rendered);
        assert!(!animating, "the paper material asks for no further vblank");
        let drawn = harness.pixels_on(1);

        assert_eq!(
            harness.present(ScenePlaneKind::Normal, NO_A11Y, None),
            (FrameStatus::ReusedIdle, false),
            "the same frame again is the idle frame"
        );
        assert_eq!(
            harness.present_at(ScenePlaneKind::Normal, NO_A11Y, None, [20.0, 12.0]),
            (FrameStatus::ReusedIdle, false),
            "the pointer moving over it does not redraw it"
        );
        assert_eq!(harness.pixels_on(1), drawn);

        harness.stage_theme("sci-fi", None, ThemeBundleTrustMode::BuiltIn);
        harness.server.wait_for_theme_preparation();
        let grid = derive_bundle_shader_id("sci-fi", "scifi-holo-grid");
        let mut batch = material_batch(grid);
        batch.sequence = 2;
        let (_, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, Some(&batch));
        assert!(animating, "a material reading the clock asks for vblanks");
        assert_eq!(
            harness.present(ScenePlaneKind::Normal, NO_A11Y, None).0,
            FrameStatus::Rendered
        );
    }

    #[test]
    fn a_running_theme_module_asks_for_vblanks_only_where_it_may_draw() {
        let mut harness = harness();
        harness
            .server
            .stage_prepared_theme_bundle(prepared("aurora"));
        let (_, animating) = harness.present(ScenePlaneKind::Normal, NO_A11Y, None);
        assert!(harness.server.last_theme_switch().unwrap().has_sandbox);
        assert!(animating);
        assert!(harness.present(ScenePlaneKind::Normal, NO_A11Y, None).1);

        for a11y in [
            [true, false, false],
            [false, true, false],
            [false, false, true],
        ] {
            let (_, animating) = harness.present(ScenePlaneKind::Normal, a11y, None);
            assert!(!animating, "{a11y:?}");
        }
        assert!(!harness.present(ScenePlaneKind::Exclusive, NO_A11Y, None).1);
        assert!(harness.present(ScenePlaneKind::Normal, NO_A11Y, None).1);

        harness.stage_theme("original", None, ThemeBundleTrustMode::Clear);
        assert!(!harness.present(ScenePlaneKind::Normal, NO_A11Y, None).1);
        assert!(!harness.present(ScenePlaneKind::Normal, NO_A11Y, None).1);
        assert_eq!(harness.server.active_theme_name(), None);
    }

    #[test]
    fn decorations_stay_in_output_pixels_on_a_scaled_offset_viewport() {
        let mut harness = harness();
        harness.theme_frame_with(ScenePlaneKind::Normal, false, Some(&desktop_batch()));
        harness.viewport(1, 2.0, 150);
        let module = boxes_module(&[
            ModuleBox {
                rect: [0.0, 0.0, 32.0, 32.0],
                rgb: [1.0, 0.0, 0.0],
                layer: 0,
            },
            ModuleBox {
                rect: [0.0, 26.0, 4.0, 4.0],
                rgb: [0.0, 0.0, 1.0],
                layer: 2,
            },
            ModuleBox {
                rect: [26.0, 26.0, 4.0, 4.0],
                rgb: [0.0, 1.0, 0.0],
                layer: 2,
            },
        ]);
        harness.server.stage_prepared_theme_bundle(prepared_with(
            "ember",
            &module,
            ALL_LAYERS.to_vec(),
            false,
        ));
        harness.theme_frame(ScenePlaneKind::Normal, false);
        harness.theme_frame(ScenePlaneKind::Normal, false);
        let tick = harness.server.last_theme_decorations().unwrap();
        assert_eq!(tick.decorations.len(), 2, "{:?}", tick.stats);

        let composed = &harness.server.composed_frames[&(1, ScenePlaneKind::Normal)].tree;
        assert_eq!(composed.root(), Some(THEME_COMPOSITE_ROOT_ID));
        assert!(matches!(
            &composed.node(THEME_COMPOSITE_ROOT_ID).unwrap().kind,
            NodeKind::Group { children, transform, .. }
                if children.len() == 3
                    && children[1] == VIEWPORT_ROOT_ID
                    && *transform == Transform3D::IDENTITY
        ));
        assert!(matches!(
            &composed.node(VIEWPORT_ROOT_ID).unwrap().kind,
            NodeKind::Group { children, .. } if *children == [NodeId(1)]
        ));

        assert_eq!(harness.pixel(1, 1, 27), BLUE);
        assert_eq!(harness.pixel(1, 3, 29), BLUE);
        assert_eq!(harness.pixel(1, 5, 5), RED);
        assert_eq!(harness.pixel(1, 10, 13), WHITE);
        assert!(!harness.pixels_on(1).contains(&GREEN));
    }

    #[test]
    fn only_a_shipped_theme_s_refusal_is_logged_plain() {
        let error = anyhow::anyhow!("error: …\n1 │ fn f() // MARKER \"x\"")
            .context("the shader is not valid WGSL");
        let plain = format!("{error:#}");
        let labelled = seeddesk_core::outside_text::repository_value(&plain, plain.len());
        let plain_modes = [
            ThemeBundleTrustMode::Clear,
            ThemeBundleTrustMode::BuiltIn,
            ThemeBundleTrustMode::BuiltInGranted {
                manifest_sha256: [1; 32],
                permissions: ThemeBundlePermissions::default(),
            },
        ];
        for mode in plain_modes {
            assert_eq!(theme_refusal_text(mode, &error), plain, "{mode:?}");
        }
        let labelled_modes = [
            ThemeBundleTrustMode::AssetRepoExternal,
            ThemeBundleTrustMode::AssetRepoExternalApproved {
                module_sha256: [1; 32],
            },
            ThemeBundleTrustMode::AssetRepoExternalSighted {
                module_sha256: None,
            },
            ThemeBundleTrustMode::AssetRepoExternalSighted {
                module_sha256: Some([2; 32]),
            },
            ThemeBundleTrustMode::AssetRepoCoDevApproved,
            ThemeBundleTrustMode::AssetRepoGranted {
                request_sha256: [1; 32],
                manifest_sha256: [2; 32],
                authority: ThemeRepositoryAuthority::CoDev,
                permissions: ThemeBundlePermissions::default(),
            },
            ThemeBundleTrustMode::AssetRepoGranted {
                request_sha256: [1; 32],
                manifest_sha256: [2; 32],
                authority: ThemeRepositoryAuthority::External {
                    module_sha256: None,
                },
                permissions: ThemeBundlePermissions::default(),
            },
            ThemeBundleTrustMode::AssetRepoGranted {
                request_sha256: [1; 32],
                manifest_sha256: [2; 32],
                authority: ThemeRepositoryAuthority::External {
                    module_sha256: Some([3; 32]),
                },
                permissions: ThemeBundlePermissions::default(),
            },
        ];
        for mode in labelled_modes {
            assert_eq!(theme_refusal_text(mode, &error), labelled, "{mode:?}");
        }
    }

    #[test]
    fn a_refused_repository_theme_s_record_quotes_it_only_labelled() {
        struct Buf(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Buf {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let logs = Arc::new(std::sync::Mutex::new(Vec::new()));
        let writer = Arc::clone(&logs);
        let subscriber = tracing_subscriber::fmt()
            .json()
            .without_time()
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || Buf(Arc::clone(&writer)))
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let folder = BundleFolder::new("refused-label");
        folder.write(
            ASSET_THEME_BUNDLE_MANIFEST_FILE,
            br#"{"MARKER-OUTSIDE": 1}"#,
        );
        let mut harness = harness();

        let take_refusal_records = |logs: &std::sync::Mutex<Vec<u8>>| -> Vec<serde_json::Value> {
            let raw = std::mem::take(&mut *logs.lock().unwrap());
            String::from_utf8(raw)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .filter(|record| {
                    record["fields"]["message"] == "the theme bundle could not be prepared"
                })
                .collect()
        };

        let modes = [
            ThemeBundleTrustMode::AssetRepoExternal,
            folder.granted(
                ThemeRepositoryAuthority::External {
                    module_sha256: None,
                },
                ThemeBundlePermissions::default(),
            ),
            folder.granted(
                ThemeRepositoryAuthority::CoDev,
                ThemeBundlePermissions::default(),
            ),
        ];
        for mode in modes {
            logs.lock().unwrap().clear();
            harness.stage_theme("repository:demo:neon", Some(&folder.0), mode);
            harness.server.wait_for_theme_preparation();
            let mut records = take_refusal_records(&logs);
            assert_eq!(records.len(), 1, "{mode:?}: {records:?}");
            let mut record = records.pop().unwrap();
            let error_text = record["fields"]["error"].as_str().unwrap().to_owned();
            let parsed: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str(&error_text)
                    .unwrap_or_else(|e| panic!("{mode:?}: {error_text:?}: {e}"));
            let mut keys: Vec<&str> = parsed.keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(keys, ["bytes", "repository_text"], "{mode:?}: {parsed:?}");
            let text = parsed["repository_text"].as_str().unwrap();
            assert!(
                text.contains("MARKER-OUTSIDE"),
                "{mode:?}: expected marker in {text:?}"
            );
            assert_eq!(
                parsed["bytes"].as_u64(),
                Some(text.len() as u64),
                "{mode:?}: {parsed:?}"
            );
            record["fields"].as_object_mut().unwrap().remove("error");
            let rest = serde_json::to_string(&record).unwrap();
            assert!(
                !rest.contains("MARKER-OUTSIDE"),
                "{mode:?}: marker leaked outside fields.error: {rest}"
            );
        }

        logs.lock().unwrap().clear();
        harness.stage_theme("no-such-theme", None, ThemeBundleTrustMode::BuiltIn);
        harness.server.wait_for_theme_preparation();
        let records = take_refusal_records(&logs);
        assert_eq!(records.len(), 1, "{records:?}");
        assert_eq!(
            records[0]["fields"]["error"].as_str(),
            Some("unknown built-in theme")
        );
    }
}

#[cfg(test)]
mod multi_output_tests {
    pub(super) mod shown_slot;

    use seeddesk_core::renderer_protocol::{
        RENDERER_FRAME_WAKE_MINOR, RENDERER_PROTOCOL_MAJOR, RENDERER_PROTOCOL_MINOR,
        SHM_ABGR8888_FOURCC,
    };
    use seeddesk_scene::{encode_batch, CornerSpec, RectF};

    use super::test_support::*;
    use super::*;

    type Harness = RendererTestHarness;

    #[test]
    fn a_forced_tier_that_cannot_start_fails_the_hello_instead_of_stepping_down() {
        for tier in RenderTier::LADDER {
            let (_broker, daemon) = SeqpacketEndpoint::socketpair().unwrap();
            let mut server = RendererServer::new(
                RendererServerConfig {
                    forced_tier: Some(tier),
                    build_id: Some("forced-tier-test".to_owned()),
                    pipeline_preparation: PipelinePreparation::OnFirstUse,
                    ..RendererServerConfig::default()
                },
                None,
            )
            .unwrap();
            server.make_tier_unavailable(tier);
            let error = server
                .handle_message(
                    &daemon,
                    1,
                    RendererMessage::RendererHello {
                        protocol_major: RENDERER_PROTOCOL_MAJOR,
                        protocol_minor: RENDERER_PROTOCOL_MINOR,
                        preferred_transport: TransportKind::MemfdShm,
                        allow_software_vulkan: true,
                        color_managed: false,
                    },
                    Vec::new(),
                )
                .expect_err("a forced tier that cannot start fails the daemon's start");
            assert!(
                format!("{error:#}").contains(&format!("forced render tier {tier:?} cannot start")),
                "{tier:?}: {error:#}"
            );
            assert!(server.renderer.is_none(), "{tier:?}");
        }
        let harness = Harness::new(RenderTier::Cpu, &[(1, 16, 8)]);
        assert_eq!(
            harness.server.renderer.as_ref().unwrap().active_tier(),
            RenderTier::Cpu
        );
    }

    fn solid(id: u64, x: f32, color: [f32; 4]) -> SceneNode {
        solid_box(id, [x, 0.0, 8.0, 8.0], color)
    }

    fn root(children: Vec<u64>) -> SceneNode {
        group_node(1, children)
    }

    #[test]
    fn a_frame_waiting_for_a_pipeline_wakes_the_broker_once_instead_of_animating() {
        use seeddesk_render::effects::BuiltinEffect;

        let vignette = SceneNode::new(
            NodeId(4),
            NodeKind::MaterialPass {
                bounds: RectF::new(0.0, 0.0, 16.0, 8.0),
                shader_id: BuiltinEffect::Vignette.shader_id(),
                uniforms: [
                    0.6, 0.1, 0.4, 0.0, 0.2, 0.0, 0.4, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
                ],
                inputs: Vec::new(),
                ping_pong_id: None,
                quality_cost: 0,
            },
        );
        let batch = scene_batch(
            1,
            1,
            vec![
                SceneDelta::Reset {
                    scene_id: SceneId(1),
                },
                SceneDelta::UpsertNode(solid(2, 0.0, RED)),
                SceneDelta::UpsertNode(vignette),
                SceneDelta::UpsertNode(root(vec![2, 4])),
                SceneDelta::SetRoot(Some(NodeId(1))),
                SceneDelta::Commit { sequence: 1 },
            ],
        );
        let background = [0.0, 0.0, 0.0, 1.0];
        let answer = |reply: RendererMessage| match reply {
            RendererMessage::FrameReady {
                status,
                has_active_animations,
                ..
            } => (status, has_active_animations),
            other => panic!("expected FrameReady, got {other:?}"),
        };
        for (minor, wakes) in [
            (RENDERER_PROTOCOL_MINOR, true),
            (RENDERER_FRAME_WAKE_MINOR - 1, false),
        ] {
            let (release, held) = mpsc::channel::<()>();
            let held = std::sync::Mutex::new(held);
            let config = RendererServerConfig {
                pipeline_preparation: PipelinePreparation::BackgroundWithHook(Arc::new(
                    move || {
                        let _ = held.lock().unwrap().recv();
                    },
                )),
                ..test_server_config(RenderTier::Vulkan, "frame-wake-test")
            };
            let mut harness = Harness::with_config_minor(config, &[(1, 16, 8, 144_000)], minor);
            assert_eq!(harness.frame_wake.is_some(), wakes, "minor {minor}");
            let first =
                answer(harness.submit_frame(1, ScenePlaneKind::Normal, Some(&batch), background));
            assert!(harness.renderer().pipelines_pending(), "minor {minor}");
            assert_eq!(
                first,
                (FrameStatus::Rendered, !wakes),
                "minor {minor}: animating only without a wake"
            );
            let Some(wake) = harness.frame_wake.take() else {
                drop(release);
                continue;
            };
            assert!(
                !seeddesk_wait::ready(
                    &wake,
                    seeddesk_wait::Interest::Readable,
                    &seeddesk_wait::Now
                )
                .unwrap(),
                "nothing is built yet"
            );
            release.send(()).unwrap();
            assert!(seeddesk_wait::ready(
                &wake,
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Forever
            )
            .unwrap());
            let woken = answer(harness.submit_frame(1, ScenePlaneKind::Normal, None, background));
            assert_eq!(
                woken,
                (FrameStatus::Rendered, false),
                "drawn with the effect"
            );
            let idle = answer(harness.submit_frame(1, ScenePlaneKind::Normal, None, background));
            assert_eq!(idle, (FrameStatus::ReusedIdle, false), "and then idle");
        }
    }

    const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
    const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
    const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
    const YELLOW: [f32; 4] = [1.0, 1.0, 0.0, 1.0];

    fn desktop_stream() -> [SceneDeltaBatch; 3] {
        [
            scene_batch(
                1,
                1,
                vec![
                    SceneDelta::Reset {
                        scene_id: SceneId(1),
                    },
                    SceneDelta::UpsertNode(solid(2, 0.0, RED)),
                    SceneDelta::UpsertNode(solid(3, 8.0, GREEN)),
                    SceneDelta::UpsertNode(root(vec![2, 3])),
                    SceneDelta::SetRoot(Some(NodeId(1))),
                    SceneDelta::Commit { sequence: 1 },
                ],
            ),
            scene_batch(
                1,
                2,
                vec![
                    SceneDelta::UpsertNode(solid(3, 8.0, BLUE)),
                    SceneDelta::UpsertNode(root(vec![3])),
                    SceneDelta::RemoveNode(NodeId(2)),
                    SceneDelta::Commit { sequence: 2 },
                ],
            ),
            scene_batch(
                1,
                3,
                vec![
                    SceneDelta::UpsertNode(solid(4, 16.0, YELLOW)),
                    SceneDelta::UpsertNode(root(vec![3, 4])),
                    SceneDelta::Commit { sequence: 3 },
                ],
            ),
        ]
    }

    #[track_caller]
    fn assert_latest_desktop(harness: &Harness, output_id: u32) {
        assert_eq!(
            harness.pixel(output_id, 4, 4),
            [0, 0, 0, 255],
            "output {output_id}"
        );
        assert_eq!(
            harness.pixel(output_id, 12, 4),
            [0, 0, 255, 255],
            "output {output_id}"
        );
        assert_eq!(
            harness.pixel(output_id, 20, 4),
            [255, 255, 0, 255],
            "output {output_id}"
        );
    }

    #[test]
    fn outputs_sharing_the_desktop_scene_apply_its_stream_once_and_skip_repeated_batches() {
        let mut harness =
            Harness::new(RenderTier::Cpu, &[(80, 48, 32), (81, 64, 40), (82, 32, 24)]);
        let [reset, second, third] = desktop_stream();

        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, Some(&reset)),
            FrameStatus::Rendered
        );
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, Some(&second)),
            FrameStatus::Rendered
        );
        assert_eq!(
            harness.frame(82, ScenePlaneKind::Normal, Some(&second)),
            FrameStatus::Rendered
        );
        assert_eq!(
            harness.frame(82, ScenePlaneKind::Normal, Some(&third)),
            FrameStatus::Rendered
        );
        assert_latest_desktop(&harness, 82);

        assert_eq!(
            harness.frame(81, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        assert_eq!(
            harness.frame(81, ScenePlaneKind::Normal, Some(&third)),
            FrameStatus::Rendered
        );
        assert_latest_desktop(&harness, 81);
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        assert_latest_desktop(&harness, 80);
        assert_eq!(
            harness.frame(81, ScenePlaneKind::Normal, Some(&second)),
            FrameStatus::ReusedIdle
        );
        assert_latest_desktop(&harness, 81);

        assert_eq!(harness.server.retained_scene_count(), 1);
        let shared = harness
            .server
            .scene_tree(80, ScenePlaneKind::Normal)
            .unwrap();
        for output in [81, 82] {
            assert!(std::ptr::eq(
                shared,
                harness
                    .server
                    .scene_tree(output, ScenePlaneKind::Normal)
                    .unwrap()
            ));
        }
        assert!(shared.nodes().contains_key(&NodeId(4)));
        assert!(!shared.nodes().contains_key(&NodeId(2)));

        for round in 0..3 {
            for output in [80, 81, 82] {
                assert_eq!(
                    harness.frame(output, ScenePlaneKind::Normal, None),
                    FrameStatus::ReusedIdle,
                    "round {round} output {output}"
                );
            }
        }

        let restarted = scene_batch(
            1,
            1,
            vec![
                SceneDelta::Reset {
                    scene_id: SceneId(1),
                },
                SceneDelta::UpsertNode(solid(2, 0.0, GREEN)),
                SceneDelta::UpsertNode(root(vec![2])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        );
        assert_eq!(
            harness.frame(82, ScenePlaneKind::Normal, Some(&restarted)),
            FrameStatus::Rendered
        );
        assert_eq!(harness.pixel(82, 4, 4), [0, 255, 0, 255]);
        assert_eq!(harness.pixel(82, 12, 4), [0, 0, 0, 255]);
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        assert_eq!(harness.pixel(80, 4, 4), [0, 255, 0, 255]);
    }

    #[test]
    fn the_exclusive_plane_keeps_its_own_tree_and_idle_frame_beside_the_shared_desktop() {
        let mut harness = Harness::new(RenderTier::Cpu, &[(80, 48, 32), (81, 64, 40)]);
        let [reset, second, third] = desktop_stream();
        harness.frame(80, ScenePlaneKind::Normal, Some(&reset));
        harness.frame(80, ScenePlaneKind::Normal, Some(&second));
        harness.frame(80, ScenePlaneKind::Normal, Some(&third));
        harness.frame(81, ScenePlaneKind::Normal, Some(&third));

        let lock = scene_batch(
            1,
            1,
            vec![
                SceneDelta::Reset {
                    scene_id: SceneId(1),
                },
                SceneDelta::UpsertNode(solid(2, 0.0, RED)),
                SceneDelta::UpsertNode(root(vec![2])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        );
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Exclusive, Some(&lock)),
            FrameStatus::Rendered
        );
        assert_eq!(harness.pixel(80, 4, 4), [255, 0, 0, 255]);
        assert_eq!(harness.pixel(80, 12, 4), [0, 0, 0, 255]);
        assert_eq!(harness.server.retained_scene_count(), 2);
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Exclusive, None),
            FrameStatus::ReusedIdle
        );
        assert_eq!(harness.pixel(80, 4, 4), [255, 0, 0, 255]);

        assert_eq!(
            harness.frame(81, ScenePlaneKind::Normal, None),
            FrameStatus::ReusedIdle
        );
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::ReusedIdle
        );
        assert_latest_desktop(&harness, 80);
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Exclusive, None),
            FrameStatus::Rendered
        );
        assert_eq!(harness.pixel(80, 4, 4), [255, 0, 0, 255]);
        assert_eq!(harness.pixel(80, 20, 4), [0, 0, 0, 255]);
        let desktop = harness
            .server
            .scene_tree(80, ScenePlaneKind::Normal)
            .unwrap();
        assert!(desktop.nodes().contains_key(&NodeId(4)));
    }

    /// A shared-memory buffer wider than any texture of the device is refused
    /// before it is mapped, and the daemon goes on drawing.
    #[test]
    fn a_shared_memory_buffer_over_the_device_limit_is_refused() {
        let mut harness = Harness::new(RenderTier::Vulkan, &[(80, 64, 48)]);
        let width = harness
            .renderer()
            .shared_vulkan_device()
            .unwrap()
            .limits()
            .max_texture_dimension_2d
            + 1;
        let memfd = SealedMemfd::create("wide-client-buffer", width as usize * 4, true).unwrap();
        let reply = harness.register_shm_buffer(
            9,
            900,
            shm_backing(SHM_ABGR8888_FOURCC, [width, 1], width * 4),
            &memfd,
        );
        assert!(
            matches!(
                reply,
                RendererMessage::ClientBufferStatus {
                    buffer_id: 9,
                    ok: false,
                    ..
                }
            ),
            "{reply:?}"
        );
        harness.register_buffer(10, 901, 4, [0, 255, 0, 255]);
    }

    fn close(actual: [u8; 4], expected: [u8; 4]) -> bool {
        actual
            .iter()
            .zip(expected)
            .all(|(a, e)| (i16::from(*a) - i16::from(e)).abs() <= 1)
    }

    #[track_caller]
    fn viewports_slice_one_shared_desktop(tier: RenderTier) {
        let mut harness = Harness::new(tier, &[(80, 100, 40), (81, 100, 40), (82, 200, 80)]);
        harness.viewport(80, 0.0, 100);
        harness.viewport(81, 100.0, 100);
        harness.viewport(82, 200.0, 200);
        assert_eq!(harness.server.output_viewport(82), Some((200.0, 0.0, 200)));
        let desktop = scene_batch(
            1,
            1,
            vec![
                SceneDelta::Reset {
                    scene_id: SceneId(1),
                },
                SceneDelta::UpsertNode(solid_box(2, [0.0, 0.0, 100.0, 50.0], RED)),
                SceneDelta::UpsertNode(solid_box(3, [100.0, 0.0, 100.0, 50.0], GREEN)),
                SceneDelta::UpsertNode(solid_box(4, [200.0, 0.0, 100.0, 50.0], BLUE)),
                SceneDelta::UpsertNode(solid_box(5, [290.0, 0.0, 10.0, 10.0], YELLOW)),
                SceneDelta::UpsertNode(root(vec![2, 3, 4, 5])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        );
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, Some(&desktop)),
            FrameStatus::Rendered
        );
        for output in [81, 82] {
            assert_eq!(
                harness.frame(output, ScenePlaneKind::Normal, Some(&desktop)),
                FrameStatus::Rendered
            );
        }
        for (output, x, y, expected) in [
            (80, 0, 0, RED),
            (80, 99, 39, RED),
            (81, 0, 0, GREEN),
            (81, 99, 39, GREEN),
            (82, 2, 2, BLUE),
            (82, 175, 5, BLUE),
            (82, 177, 17, BLUE),
            (82, 182, 2, YELLOW),
            (82, 197, 17, YELLOW),
            (82, 197, 22, BLUE),
            (82, 2, 77, BLUE),
        ] {
            assert_eq!(
                harness.pixel(output, x, y),
                expected.map(|c| (c * 255.0) as u8),
                "output {output} ({x}, {y})"
            );
        }
        let shared = harness
            .server
            .scene_tree(81, ScenePlaneKind::Normal)
            .unwrap();
        assert_eq!(shared.root(), Some(NodeId(1)));
        assert!(shared.node(VIEWPORT_ROOT_ID).is_none());

        let allocations = harness.renderer().texture_allocations();
        for round in 0..2 {
            for output in [80, 81, 82] {
                assert_eq!(
                    harness.frame(output, ScenePlaneKind::Normal, None),
                    FrameStatus::ReusedIdle,
                    "round {round} output {output}"
                );
            }
        }
        assert_eq!(harness.renderer().texture_allocations(), allocations);

        harness.viewport(81, 50.0, 100);
        assert_eq!(
            harness.frame(81, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        assert_eq!(harness.pixel(81, 0, 0), [255, 0, 0, 255]);
        assert_eq!(harness.pixel(81, 47, 0), [255, 0, 0, 255]);
        assert_eq!(harness.pixel(81, 52, 0), [0, 255, 0, 255]);
        for output in [80, 82] {
            assert_eq!(
                harness.frame(output, ScenePlaneKind::Normal, None),
                FrameStatus::ReusedIdle,
                "output {output}"
            );
        }
        let recolor = scene_batch(
            1,
            2,
            vec![SceneDelta::UpsertNode(solid_box(
                4,
                [200.0, 0.0, 100.0, 50.0],
                GREEN,
            ))],
        );
        assert_eq!(
            harness.frame(82, ScenePlaneKind::Normal, Some(&recolor)),
            FrameStatus::Rendered
        );
        assert_eq!(harness.pixel(82, 2, 2), [0, 255, 0, 255]);
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::ReusedIdle
        );
    }

    #[test]
    fn viewports_slice_one_shared_desktop_on_the_cpu_tier() {
        viewports_slice_one_shared_desktop(RenderTier::Cpu);
    }

    #[test]
    fn viewports_slice_one_shared_desktop_on_vulkan() {
        viewports_slice_one_shared_desktop(RenderTier::Vulkan);
    }

    #[track_caller]
    fn raster_images_composite_premultiplied_and_release(tier: RenderTier) {
        let mut harness = Harness::new(tier, &[(80, 16, 16), (81, 16, 16)]);
        let reply = harness.register_raster(77, [4, 4], &[64, 0, 0, 128].repeat(16), true);
        assert_eq!(
            reply,
            RendererMessage::RasterImageStatus {
                resource_id: 77,
                ok: true,
                error: None
            }
        );
        let image = |sequence: u64| {
            scene_batch(
                1,
                sequence,
                vec![
                    SceneDelta::Reset {
                        scene_id: SceneId(1),
                    },
                    SceneDelta::UpsertNode(SceneNode::new(
                        NodeId(2),
                        NodeKind::Image {
                            bounds: RectF::new(4.0, 4.0, 4.0, 4.0),
                            source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                            resource_id: ResourceId(77),
                            tint: ColorRgba::WHITE,
                            sampling: seeddesk_scene::ImageSampling::ExactBox,
                        },
                    )),
                    SceneDelta::UpsertNode(root(vec![2])),
                    SceneDelta::SetRoot(Some(NodeId(1))),
                ],
            )
        };
        let white = [1.0, 1.0, 1.0, 1.0];
        let black = [0.0, 0.0, 0.0, 1.0];
        harness.frame_on(80, ScenePlaneKind::Normal, Some(&image(1)), white);
        harness.frame_on(81, ScenePlaneKind::Normal, Some(&image(1)), black);
        let over_white = harness.pixel(80, 5, 5);
        assert!(close(over_white, [191, 127, 127, 255]), "{over_white:?}");
        let over_black = harness.pixel(81, 5, 5);
        assert!(close(over_black, [64, 0, 0, 255]), "{over_black:?}");
        assert_eq!(harness.pixel(80, 0, 0), [255, 255, 255, 255]);
        assert_eq!(
            harness.frame_on(81, ScenePlaneKind::Normal, None, black),
            FrameStatus::ReusedIdle
        );

        let unsealed = SealedMemfd::create("raster-unsealed", 64, false).unwrap();
        for (msg, fds) in [
            (
                RendererMessage::RegisterRasterImage {
                    resource_id: 78,
                    width: 4,
                    height: 4,
                    size_bytes: 64,
                    premultiplied: true,
                },
                Vec::new(),
            ),
            (
                RendererMessage::RegisterRasterImage {
                    resource_id: 78,
                    width: 4,
                    height: 4,
                    size_bytes: 64,
                    premultiplied: true,
                },
                vec![unsealed.try_clone_fd().unwrap()],
            ),
            (
                RendererMessage::RegisterRasterImage {
                    resource_id: 78,
                    width: 8,
                    height: 8,
                    size_bytes: 256,
                    premultiplied: true,
                },
                vec![unsealed.try_clone_fd().unwrap()],
            ),
        ] {
            let reply = harness.send(msg, fds);
            assert!(
                matches!(
                    reply,
                    RendererMessage::RasterImageStatus {
                        resource_id: 78,
                        ok: false,
                        error: Some(_)
                    }
                ),
                "{reply:?}"
            );
        }
        assert_eq!(harness.server.raster_image_count(), 1);

        harness.post(RendererMessage::ReleaseRasterImage { resource_id: 77 });
        assert_eq!(harness.server.raster_image_count(), 0);
        assert!(harness
            .renderer()
            .atlas()
            .peek_image(ResourceId(77))
            .is_none());
        assert_eq!(
            harness.frame_on(81, ScenePlaneKind::Normal, None, black),
            FrameStatus::Rendered
        );
        assert_eq!(harness.pixel(81, 5, 5), [0, 0, 0, 255]);
    }

    #[test]
    fn raster_images_composite_premultiplied_and_release_on_the_cpu_tier() {
        raster_images_composite_premultiplied_and_release(RenderTier::Cpu);
    }

    #[test]
    fn raster_images_composite_premultiplied_and_release_on_vulkan() {
        raster_images_composite_premultiplied_and_release(RenderTier::Vulkan);
    }

    #[test]
    fn a_loaded_test_machine_never_moves_the_quality_level() {
        let mut harness = Harness::new(RenderTier::Cpu, &[(80, 16, 16)]);
        let [reset, _, _] = desktop_stream();
        let black = [0.0, 0.0, 0.0, 1.0];
        let white = [1.0, 1.0, 1.0, 1.0];
        assert_eq!(
            harness.frame_on(80, ScenePlaneKind::Normal, Some(&reset), black),
            FrameStatus::Rendered
        );
        let level = harness.renderer().quality_ladder().level();
        harness
            .server
            .outputs
            .get_mut(&80)
            .unwrap()
            .frame_clock
            .ladder_mut()
            .set_target_frame_budget_us(Some(1));
        let steps = seeddesk_render::QualityLadder::DEFAULT_STEP_DOWN_FRAMES * 3;
        for index in 0..steps {
            let background = if index.is_multiple_of(2) {
                white
            } else {
                black
            };
            assert_eq!(
                harness.frame_on(80, ScenePlaneKind::Normal, None, background),
                FrameStatus::Rendered,
                "frame {index}"
            );
        }
        assert_eq!(harness.renderer().quality_ladder().level(), level);
        assert_eq!(harness.server.outputs[&80].frame_clock.level(), level);
        let last = if steps.is_multiple_of(2) {
            black
        } else {
            white
        };
        assert_eq!(
            harness.frame_on(80, ScenePlaneKind::Normal, None, last),
            FrameStatus::ReusedIdle
        );
    }

    #[test]
    fn an_outputs_completed_gpu_time_rides_on_its_next_answer() {
        let (mut harness, script) = daemon_harness(&[(80, 16, 16, 144_000), (81, 16, 16, 60_000)]);
        let [reset, _, _] = desktop_stream();
        for output in [80, 81] {
            script.push(1_000);
            harness.frame_on(output, ScenePlaneKind::Normal, Some(&reset), [0.0; 4]);
        }
        let (done, _write) = std::io::pipe().unwrap();
        let clock = &mut harness.server.outputs.get_mut(&80).unwrap().frame_clock;
        clock.defer_gpu_frame(
            PendingGpuFrame {
                start_ns: 1_000_000,
                cpu_us: 900,
                submitted_ns: 2_000_000,
                done: done.into(),
            },
            frame_timing::fence_state,
            2_000_000,
        );
        clock.resolve_pending(
            |_| frame_timing::FenceState::Signaled { at_ns: 5_000_000 },
            6_000_000,
        );
        let reported = |harness: &mut Harness, output| match harness.submit_frame(
            output,
            ScenePlaneKind::Normal,
            None,
            [0.0; 4],
        ) {
            RendererMessage::FrameReady { timings, .. } => timings.completed_gpu,
            other => panic!("expected FrameReady, got {other:?}"),
        };
        assert_eq!(reported(&mut harness, 81), None);
        let completed = reported(&mut harness, 80).expect("the finished frame is reported");
        assert_eq!(
            (completed.frames, completed.total_us, completed.max_us),
            (1, 3_000, 3_000)
        );
        assert_eq!(reported(&mut harness, 80), None);
    }

    #[track_caller]
    fn daemon_harness(outputs: &[(u32, u32, u32, u32)]) -> (Harness, ScriptedFrameTimes) {
        let script = ScriptedFrameTimes::new();
        let config = RendererServerConfig {
            forced_tier: Some(RenderTier::Cpu),
            build_id: Some("ladder-test".to_owned()),
            scripted_frame_times: Some(script.clone()),
            ..RendererServerConfig::for_daemon()
        };
        assert!(config.adapt_quality_to_frame_time);
        (Harness::with_config(config, outputs), script)
    }

    #[track_caller]
    fn timed_frame(
        harness: &mut Harness,
        script: &ScriptedFrameTimes,
        output_id: u32,
        index: usize,
        duration_us: u64,
    ) -> QualityLevel {
        script.push(duration_us);
        let shade = if index.is_multiple_of(2) { 1.0 } else { 0.0 };
        assert_eq!(
            harness.frame_on(
                output_id,
                ScenePlaneKind::Normal,
                None,
                [shade, shade, shade, 1.0]
            ),
            FrameStatus::Rendered
        );
        assert!(script.is_empty(), "the drawn frame took its duration");
        harness.server.outputs[&output_id].frame_clock.level()
    }

    #[test]
    fn the_daemon_steps_each_display_down_by_its_own_refresh() {
        let (mut harness, script) = daemon_harness(&[(80, 16, 16, 144_000), (81, 16, 16, 60_000)]);
        let [reset, _, _] = desktop_stream();
        for output in [80, 81] {
            harness.frame_on(output, ScenePlaneKind::Normal, Some(&reset), [0.0; 4]);
        }
        for index in 0..seeddesk_render::QualityLadder::DEFAULT_STEP_DOWN_FRAMES as usize {
            timed_frame(&mut harness, &script, 80, index, 8_000);
            assert_eq!(
                harness.renderer().quality_ladder().level(),
                QualityLevel::High
            );
            assert_eq!(
                timed_frame(&mut harness, &script, 81, index, 8_000),
                QualityLevel::High,
                "60 Hz has headroom for 8 ms"
            );
        }
        assert_eq!(
            harness.server.outputs[&80].frame_clock.level(),
            QualityLevel::Medium
        );
        assert_eq!(
            harness.server.outputs[&81].frame_clock.level(),
            QualityLevel::High
        );
        timed_frame(&mut harness, &script, 80, 7, 4_000);
        assert_eq!(
            harness.renderer().quality_ladder().level(),
            QualityLevel::Medium
        );
        timed_frame(&mut harness, &script, 81, 7, 4_000);
        assert_eq!(
            harness.renderer().quality_ladder().level(),
            QualityLevel::High
        );
    }

    #[test]
    fn the_daemon_holds_the_level_of_a_display_whose_refresh_is_unknown() {
        let (mut harness, script) = daemon_harness(&[(80, 16, 16, 0)]);
        let [reset, _, _] = desktop_stream();
        harness.frame_on(80, ScenePlaneKind::Normal, Some(&reset), [0.0; 4]);
        for index in 0..10 {
            assert_eq!(
                timed_frame(&mut harness, &script, 80, index, 20_000),
                QualityLevel::High
            );
        }
        assert_eq!(
            harness.server.outputs[&80]
                .frame_clock
                .ladder()
                .target_frame_budget_us(),
            None
        );
        harness.configure_output(80, 16, 16, 144_000);
        for index in 0..seeddesk_render::QualityLadder::DEFAULT_STEP_DOWN_FRAMES as usize {
            timed_frame(&mut harness, &script, 80, index, 20_000);
        }
        assert_eq!(
            harness.server.outputs[&80].frame_clock.level(),
            QualityLevel::Medium
        );
    }

    #[test]
    fn the_raster_image_limit_refuses_new_images_but_replaces_registered_ones() {
        let mut harness = Harness::new(RenderTier::Cpu, &[]);
        for id in 1..=MAX_RASTER_IMAGES as u64 {
            let reply = harness.register_raster(id, [1, 1], &[0, 0, 0, 255], false);
            assert!(
                matches!(reply, RendererMessage::RasterImageStatus { ok: true, .. }),
                "{reply:?}"
            );
        }
        let refused = harness.register_raster(5000, [1, 1], &[0, 0, 0, 255], false);
        assert!(
            matches!(
                refused,
                RendererMessage::RasterImageStatus { ok: false, .. }
            ),
            "{refused:?}"
        );
        let replaced = harness.register_raster(7, [1, 1], &[255, 0, 0, 255], false);
        assert!(
            matches!(
                replaced,
                RendererMessage::RasterImageStatus { ok: true, .. }
            ),
            "{replaced:?}"
        );
        assert_eq!(harness.server.raster_image_count(), MAX_RASTER_IMAGES);
    }

    const GRAY: [f32; 4] = [0.25, 0.25, 0.25, 1.0];

    fn placement(
        surface_id: u64,
        buffer_id: u64,
        bounds: [f32; 4],
        layer: CompositedSurfaceLayer,
        above_shell: bool,
    ) -> CompositedSurfacePlacement {
        surface_placement(surface_id, buffer_id, bounds, layer, above_shell)
    }

    fn layered_desktop() -> SceneDeltaBatch {
        scene_batch(
            1,
            1,
            vec![
                SceneDelta::Reset {
                    scene_id: SceneId(1),
                },
                SceneDelta::UpsertNode(solid_box(100, [0.0, 0.0, 64.0, 40.0], GRAY)),
                SceneDelta::UpsertNode(group_node(3, vec![100])),
                SceneDelta::UpsertNode(solid_box(101, [60.0, 36.0, 2.0, 2.0], GRAY)),
                SceneDelta::UpsertNode(group_node(4, vec![101])),
                SceneDelta::UpsertNode(solid_box(102, [16.0, 8.0, 8.0, 8.0], [1.0, 1.0, 1.0, 0.5])),
                SceneDelta::UpsertNode(group_node(6, vec![102])),
                SceneDelta::UpsertNode(solid_box(103, [20.0, 20.0, 8.0, 8.0], BLUE)),
                SceneDelta::UpsertNode(group_node(5, vec![103])),
                SceneDelta::UpsertNode(solid_box(104, [0.0, 36.0, 2.0, 2.0], GRAY)),
                SceneDelta::UpsertNode(group_node(9, vec![104])),
                SceneDelta::UpsertNode(root(vec![3, 4, 6, 5, 9])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        )
    }

    #[test]
    fn a_private_frame_drops_retained_shell_decorations_without_a_new_desktop_delta() {
        use seeddesk_core::renderer_protocol::DESKTOP_DECORATION_TAG;
        let mut harness = Harness::new(RenderTier::Cpu, &[(1, 64, 40)]);
        let tag = u64::from(DESKTOP_DECORATION_TAG) << 56;
        let desktop = scene_batch(
            1,
            1,
            vec![
                SceneDelta::Reset {
                    scene_id: SceneId(1),
                },
                SceneDelta::UpsertNode(solid_box(100, [0.0, 0.0, 64.0, 40.0], BLUE)),
                SceneDelta::UpsertNode(group_node(3, vec![100])),
                SceneDelta::UpsertNode(solid_box(tag, [0.0, 0.0, 8.0, 8.0], GRAY)),
                SceneDelta::UpsertNode(group_node(6, vec![tag])),
                SceneDelta::UpsertNode(solid_box(tag + 1, [8.0, 0.0, 8.0, 8.0], GRAY)),
                SceneDelta::UpsertNode(solid_box(101, [16.0, 0.0, 8.0, 8.0], GRAY)),
                SceneDelta::UpsertNode(group_node(5, vec![tag + 1, 101])),
                SceneDelta::UpsertNode(solid_box(102, [24.0, 0.0, 8.0, 8.0], GRAY)),
                SceneDelta::UpsertNode(group_node(11, vec![102])),
                SceneDelta::UpsertNode(solid_box(103, [40.0, 0.0, 8.0, 8.0], GRAY)),
                SceneDelta::UpsertNode(group_node(10, vec![103])),
                SceneDelta::UpsertNode(root(vec![3, 6, 5, 10, 11])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        );
        harness.present(ScenePlaneKind::Normal, [false; 3], Some(&desktop));
        let base = harness.pixel(1, 36, 4);
        let control = harness.pixel(1, 20, 4);
        assert_ne!(base, control);
        // Without a repository theme (Original / built-in), a host card keeps
        // the desktop's own decorations visible.
        harness.host_card_shown = true;
        harness.present(ScenePlaneKind::Normal, [false; 3], None);
        for x in [4, 12, 20, 28, 44] {
            assert_eq!(harness.pixel(1, x, 4), control, "built-in x={x}");
        }
        harness.host_card_shown = false;

        // With a repository theme active, a host card immediately hides the
        // tagged decorations without waiting for a new desktop delta.
        let mut repo = super::theme_switch_tests::prepared_external_screen_post("veil");
        repo.materials.clear();
        repo.trust = WasmTrustContext::for_repository_theme(false, None, true);
        harness.server.stage_prepared_theme_bundle(repo);
        harness.present(ScenePlaneKind::Normal, [false; 3], None);
        for private in [false, true, true, false] {
            harness.host_card_shown = private;
            harness.present(ScenePlaneKind::Normal, [false; 3], None);
            assert_eq!(harness.pixel(1, 20, 4), control);
            for x in [4, 12, 28, 44] {
                assert_eq!(
                    harness.pixel(1, x, 4),
                    if private { base } else { control },
                    "x={x}, private={private}"
                );
            }
        }
    }

    #[test]
    fn live_surfaces_stack_between_desktop_layers_and_never_reach_the_exclusive_plane() {
        let mut harness = Harness::new(RenderTier::Cpu, &[(80, 64, 40), (81, 64, 40)]);
        harness.register_buffer(9000, 900, 16, [0, 255, 0, 255]);
        harness.register_buffer(9010, 901, 8, [255, 0, 0, 255]);
        harness.register_buffer(9030, 903, 16, [255, 255, 255, 255]);
        let desktop = layered_desktop();
        harness.frame(80, ScenePlaneKind::Normal, Some(&desktop));
        harness.frame(81, ScenePlaneKind::Normal, Some(&desktop));

        let mut clipped = placement(
            903,
            9030,
            [40.0, 0.0, 16.0, 16.0],
            CompositedSurfaceLayer::Window,
            false,
        );
        clipped.clip = Some([40.0, 0.0, 8.0, 8.0]);
        clipped.corner_radius = 2.0;
        clipped.opacity = 0.5;
        let stack = vec![
            placement(
                900,
                9000,
                [8.0, 8.0, 16.0, 16.0],
                CompositedSurfaceLayer::Window,
                false,
            ),
            clipped,
            placement(
                901,
                9010,
                [20.0, 20.0, 8.0, 8.0],
                CompositedSurfaceLayer::Overlay,
                true,
            ),
        ];
        harness.surfaces(80, ScenePlaneKind::Normal, true, stack.clone());
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        assert_eq!(harness.pixel(80, 12, 12), [0, 255, 0, 255]);
        let under_shell = harness.pixel(80, 20, 12);
        assert!(close(under_shell, [128, 255, 128, 255]), "{under_shell:?}");
        assert_eq!(harness.pixel(80, 24, 24), [0, 0, 255, 255]);
        assert_eq!(harness.pixel(80, 27, 27), [0, 0, 255, 255]);
        let inside = harness.pixel(80, 44, 4);
        assert!(close(inside, [159, 159, 159, 255]), "{inside:?}");
        assert!(close(harness.pixel(80, 52, 4), [64, 64, 64, 255]));
        assert!(close(harness.pixel(80, 44, 12), [64, 64, 64, 255]));
        assert!(close(harness.pixel(81, 12, 12), [64, 64, 64, 255]));
        let retained = harness
            .server
            .scene_tree(80, ScenePlaneKind::Normal)
            .unwrap();
        assert!(!retained
            .nodes()
            .values()
            .any(|node| matches!(node.kind, NodeKind::ExternalSurface { .. })));
        let composed = &harness.server.composed_frames[&(80, ScenePlaneKind::Normal)].tree;
        for surface in [900, 901, 903] {
            assert!(composed.nodes().values().any(|node| matches!(
                node.kind,
                NodeKind::ExternalSurface { surface_id, .. } if surface_id == SurfaceId(surface)
            )));
        }

        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::ReusedIdle
        );
        assert_eq!(
            harness.frame(81, ScenePlaneKind::Normal, None),
            FrameStatus::ReusedIdle
        );

        harness.surfaces(80, ScenePlaneKind::Normal, false, stack.clone());
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        let under_shell = harness.pixel(80, 20, 12);
        assert!(close(under_shell, [128, 255, 128, 255]), "{under_shell:?}");
        assert_eq!(harness.pixel(80, 22, 22), [255, 0, 0, 255]);
        assert_eq!(
            harness.frame(81, ScenePlaneKind::Normal, None),
            FrameStatus::ReusedIdle
        );

        harness.surfaces(80, ScenePlaneKind::Exclusive, true, stack);
        assert!(harness
            .server
            .frame_surfaces(80, ScenePlaneKind::Exclusive)
            .is_none());
        let lock = single_node_batch(9, 1, false, solid(2, 0.0, RED));
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Exclusive, Some(&lock)),
            FrameStatus::Rendered
        );
        assert_eq!(harness.pixel(80, 4, 4), [255, 0, 0, 255]);
        for (x, y) in [(12, 12), (20, 12), (24, 24), (44, 4)] {
            assert_eq!(harness.pixel(80, x, y), [0, 0, 0, 255], "({x}, {y})");
        }
        assert!(!harness
            .server
            .composed_frames
            .contains_key(&(80, ScenePlaneKind::Exclusive)));

        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::ReusedIdle
        );
        assert_eq!(harness.pixel(80, 12, 12), [0, 255, 0, 255]);
        harness.surfaces(80, ScenePlaneKind::Normal, true, Vec::new());
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        assert!(close(harness.pixel(80, 12, 12), [64, 64, 64, 255]));
        assert_eq!(harness.pixel(80, 24, 24), [0, 0, 255, 255]);
    }

    fn every_shell_layer() -> SceneDeltaBatch {
        let column = |id: u64, x: f32, color: [f32; 4]| solid_box(id, [x, 0.0, 8.0, 40.0], color);
        let blur = SceneNode::new(
            NodeId(106),
            NodeKind::BackdropBlur {
                bounds: RectF::new(84.0, 0.0, 12.0, 16.0),
                corners: [CornerSpec::Square; 4],
                blur_radius: 4.0,
                tint: ColorRgba::TRANSPARENT,
            },
        );
        scene_batch(
            1,
            1,
            vec![
                SceneDelta::Reset {
                    scene_id: SceneId(1),
                },
                SceneDelta::UpsertNode(solid_box(100, [0.0, 0.0, 96.0, 40.0], GRAY)),
                SceneDelta::UpsertNode(group_node(3, vec![100])),
                SceneDelta::UpsertNode(group_node(4, Vec::new())),
                SceneDelta::UpsertNode(column(101, 8.0, [1.0, 1.0, 1.0, 0.5])),
                SceneDelta::UpsertNode(group_node(6, vec![101])),
                SceneDelta::UpsertNode(column(102, 24.0, BLUE)),
                SceneDelta::UpsertNode(blur),
                SceneDelta::UpsertNode(group_node(5, vec![102, 106])),
                SceneDelta::UpsertNode(column(107, 32.0, [0.0, 0.5, 1.0, 1.0])),
                SceneDelta::UpsertNode(group_node(8, vec![107])),
                SceneDelta::UpsertNode(column(103, 40.0, YELLOW)),
                SceneDelta::UpsertNode(group_node(9, vec![103])),
                SceneDelta::UpsertNode(column(104, 56.0, [1.0, 0.0, 1.0, 1.0])),
                SceneDelta::UpsertNode(group_node(10, vec![104])),
                SceneDelta::UpsertNode(column(105, 72.0, [1.0, 1.0, 1.0, 1.0])),
                SceneDelta::UpsertNode(group_node(14, vec![105])),
                SceneDelta::UpsertNode(root(vec![3, 4, 6, 5, 8, 9, 10, 14])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        )
    }

    /// The broker's stacking (`frame_elements`) on both desktop planes:
    /// windows, top panels and lower popups beneath every shell layer;
    /// overlays, frontmost popups and the drag icon over the shell's chrome,
    /// controls and title bars yet beneath the foreground on the chrome plane,
    /// and beneath the shell (with the drag icon still frontmost among them)
    /// on the modal plane.
    #[test]
    fn live_surfaces_follow_the_brokers_stacking_on_the_chrome_and_modal_planes() {
        const WINDOW: [u8; 4] = [0, 255, 0, 255];
        const TOP_PANEL: [u8; 4] = [255, 0, 0, 255];
        const LOWER_POPUP: [u8; 4] = [0, 255, 255, 255];
        const OVERLAY: [u8; 4] = [255, 128, 0, 255];
        const FRONT_POPUP: [u8; 4] = [128, 0, 255, 255];
        const DRAG_ICON: [u8; 4] = [128, 128, 0, 255];
        const SHELL_BLUE: [u8; 4] = [0, 0, 255, 255];
        const TEXT: [u8; 4] = [0, 128, 255, 255];
        const CONTROLS: [u8; 4] = [255, 255, 0, 255];
        const TITLE_BARS: [u8; 4] = [255, 0, 255, 255];
        const FOREGROUND: [u8; 4] = [255, 255, 255, 255];
        let near = |actual: [u8; 4], expected: [u8; 4]| {
            actual
                .iter()
                .zip(expected)
                .all(|(a, e)| (i16::from(*a) - i16::from(e)).abs() <= 2)
        };
        let mut harness = Harness::new(RenderTier::Cpu, &[(80, 96, 40)]);
        for (index, color) in [
            WINDOW,
            TOP_PANEL,
            LOWER_POPUP,
            OVERLAY,
            FRONT_POPUP,
            DRAG_ICON,
        ]
        .into_iter()
        .enumerate()
        {
            let index = index as u64;
            harness.register_buffer(9000 + index, 900 + index, 8, color);
        }
        harness.frame(80, ScenePlaneKind::Normal, Some(&every_shell_layer()));
        let row = |index: u64, y: f32, x: f32, width: f32, layer, above_shell| {
            placement(
                900 + index,
                9000 + index,
                [x, y, width, 8.0],
                layer,
                above_shell,
            )
        };
        let stack = vec![
            row(0, 0.0, 0.0, 96.0, CompositedSurfaceLayer::Window, false),
            row(2, 16.0, 0.0, 96.0, CompositedSurfaceLayer::Popup, false),
            row(1, 8.0, 0.0, 96.0, CompositedSurfaceLayer::TopPanel, false),
            row(5, 32.0, 36.0, 60.0, CompositedSurfaceLayer::DragIcon, true),
            row(3, 24.0, 0.0, 96.0, CompositedSurfaceLayer::Overlay, true),
            row(4, 32.0, 0.0, 56.0, CompositedSurfaceLayer::Popup, true),
        ];

        harness.surfaces(80, ScenePlaneKind::Normal, false, stack.clone());
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        for (y, client) in [(4, WINDOW), (12, TOP_PANEL), (20, LOWER_POPUP)] {
            assert_eq!(harness.pixel(80, 2, y), client, "y {y}");
            let tinted = harness.pixel(80, 12, y);
            let expected = client.map(|c| ((u16::from(c) + 255).div_ceil(2)) as u8);
            assert!(near(tinted, expected), "y {y}: {tinted:?}");
            for (x, shell) in [
                (28, SHELL_BLUE),
                (36, TEXT),
                (44, CONTROLS),
                (60, TITLE_BARS),
                (76, FOREGROUND),
            ] {
                assert_eq!(harness.pixel(80, x, y), shell, "({x}, {y})");
            }
        }
        let blurred = harness.pixel(80, 90, 7);
        assert!(
            blurred[0] > 16 && blurred[1] > 16 && blurred[1] < 250,
            "{blurred:?}"
        );
        for (x, y, client) in [
            (28, 28, OVERLAY),
            (36, 28, OVERLAY),
            (44, 28, OVERLAY),
            (60, 28, OVERLAY),
            (28, 36, FRONT_POPUP),
            (44, 36, DRAG_ICON),
            (60, 36, DRAG_ICON),
        ] {
            assert_eq!(harness.pixel(80, x, y), client, "({x}, {y})");
        }
        for y in [28, 36] {
            assert_eq!(harness.pixel(80, 76, y), FOREGROUND, "y {y}");
        }

        // On the modal plane the shell covers the overlays, frontmost popups
        // and drag icon too; only the foreground stands over it, while the
        // drag icon still stands in front of the frontmost popup.
        harness.surfaces(80, ScenePlaneKind::Normal, true, stack);
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        for (x, y, expected) in [
            (2, 4, WINDOW),
            (28, 4, SHELL_BLUE),
            (2, 28, OVERLAY),
            (28, 28, SHELL_BLUE),
            (44, 28, CONTROLS),
            (60, 28, TITLE_BARS),
            (2, 36, FRONT_POPUP),
            (28, 36, SHELL_BLUE),
            (44, 36, CONTROLS),
            (50, 36, DRAG_ICON),
            (60, 36, TITLE_BARS),
            (76, 36, FOREGROUND),
        ] {
            assert_eq!(harness.pixel(80, x, y), expected, "({x}, {y})");
        }
    }

    #[test]
    fn live_surfaces_stack_among_the_particle_layers_in_the_brokers_order() {
        const DESKTOP_PARTICLES: u32 = 10;
        const BELOW_WINDOWS: u32 = 20;
        const WINDOWS: u32 = 30;
        const MODAL_OVERLAYS: u32 = 35;
        const MODAL_DRAG_ICON: u32 = 38;
        const WINDOW_PARTICLES: u32 = 40;
        const CHROME: u32 = 50;
        const TITLE_BARS: u32 = 60;
        const CHROME_OVERLAYS: u32 = 70;
        const FRONT_PARTICLES: u32 = 80;
        const DRAG_ICON: u32 = 90;
        const FOREGROUND: u32 = 100;
        let columns: [(u64, u64, [f32; 4], u32); 6] = [
            (15, 101, [1.0, 0.0, 0.0, 1.0], DESKTOP_PARTICLES),
            (16, 102, [0.0, 1.0, 0.0, 1.0], WINDOW_PARTICLES),
            (5, 103, [0.0, 0.0, 1.0, 1.0], CHROME),
            (10, 104, [1.0, 0.0, 1.0, 1.0], TITLE_BARS),
            (12, 105, [1.0, 1.0, 0.0, 1.0], FRONT_PARTICLES),
            (14, 106, [1.0, 1.0, 1.0, 1.0], FOREGROUND),
        ];
        let mut deltas = vec![
            SceneDelta::Reset {
                scene_id: SceneId(1),
            },
            SceneDelta::UpsertNode(solid_box(100, [0.0, 0.0, 64.0, 56.0], GRAY)),
            SceneDelta::UpsertNode(group_node(3, vec![100])),
            SceneDelta::UpsertNode(group_node(4, Vec::new())),
            SceneDelta::UpsertNode(group_node(6, Vec::new())),
        ];
        for (index, (group_id, leaf, color, _)) in columns.iter().enumerate() {
            let x = index as f32 * 8.0;
            deltas.push(SceneDelta::UpsertNode(solid_box(
                *leaf,
                [x, 0.0, 8.0, 56.0],
                *color,
            )));
            deltas.push(SceneDelta::UpsertNode(group_node(*group_id, vec![*leaf])));
        }
        deltas.push(SceneDelta::UpsertNode(root(vec![
            3, 15, 4, 6, 16, 5, 10, 12, 14,
        ])));
        deltas.push(SceneDelta::SetRoot(Some(NodeId(1))));
        let desktop = scene_batch(1, 1, deltas);

        let rows: [(CompositedSurfaceLayer, bool, [u8; 4], u32, u32); 7] = [
            (
                CompositedSurfaceLayer::BelowWindows,
                false,
                [0, 255, 255, 255],
                BELOW_WINDOWS,
                BELOW_WINDOWS,
            ),
            (
                CompositedSurfaceLayer::Window,
                false,
                [128, 0, 0, 255],
                WINDOWS,
                WINDOWS,
            ),
            (
                CompositedSurfaceLayer::TopPanel,
                false,
                [0, 128, 0, 255],
                WINDOWS,
                WINDOWS,
            ),
            (
                CompositedSurfaceLayer::Popup,
                false,
                [0, 0, 128, 255],
                WINDOWS,
                WINDOWS,
            ),
            (
                CompositedSurfaceLayer::Overlay,
                true,
                [255, 128, 0, 255],
                CHROME_OVERLAYS,
                MODAL_OVERLAYS,
            ),
            (
                CompositedSurfaceLayer::Popup,
                true,
                [128, 0, 255, 255],
                CHROME_OVERLAYS,
                MODAL_OVERLAYS,
            ),
            (
                CompositedSurfaceLayer::DragIcon,
                true,
                [128, 128, 0, 255],
                DRAG_ICON,
                MODAL_DRAG_ICON,
            ),
        ];
        let mut harness = Harness::new(RenderTier::Cpu, &[(80, 64, 56)]);
        harness.frame(80, ScenePlaneKind::Normal, Some(&desktop));
        let mut stack = Vec::new();
        for (index, (layer, above_shell, color, _, _)) in rows.iter().enumerate() {
            let index = index as u64;
            harness.register_buffer(9000 + index, 900 + index, 8, *color);
            stack.push(placement(
                900 + index,
                9000 + index,
                [0.0, index as f32 * 8.0, 64.0, 8.0],
                *layer,
                *above_shell,
            ));
        }
        stack.reverse();
        let to_u8 = |color: [f32; 4]| color.map(|c| (c * 255.0).round() as u8);

        for shell_above_clients in [false, true] {
            harness.surfaces(
                80,
                ScenePlaneKind::Normal,
                shell_above_clients,
                stack.clone(),
            );
            assert_eq!(
                harness.frame(80, ScenePlaneKind::Normal, None),
                FrameStatus::Rendered
            );
            for (row, (layer, _, row_color, chrome_rank, modal_rank)) in rows.iter().enumerate() {
                let row_rank = if shell_above_clients {
                    *modal_rank
                } else {
                    *chrome_rank
                };
                let y = row as u32 * 8 + 4;
                assert_eq!(harness.pixel(80, 56, y), *row_color, "{layer:?} row");
                for (column, (group_id, _, column_color, column_rank)) in columns.iter().enumerate()
                {
                    let expected = if row_rank > *column_rank {
                        *row_color
                    } else {
                        to_u8(*column_color)
                    };
                    assert_eq!(
                        harness.pixel(80, column as u32 * 8 + 4, y),
                        expected,
                        "{layer:?} row against group {group_id}, \
                         shell_above_clients {shell_above_clients}"
                    );
                }
            }
        }
    }

    #[test]
    fn live_surfaces_wrap_a_scene_without_desktop_layers_and_follow_the_viewport() {
        let mut harness = Harness::new(RenderTier::Cpu, &[(80, 48, 32)]);
        harness.register_buffer(9000, 900, 8, [255, 255, 255, 255]);
        harness.register_buffer(9010, 901, 8, [255, 0, 255, 255]);
        let [reset, _, _] = desktop_stream();
        harness.frame(80, ScenePlaneKind::Normal, Some(&reset));
        harness.surfaces(
            80,
            ScenePlaneKind::Normal,
            false,
            vec![
                placement(
                    900,
                    9000,
                    [4.0, 0.0, 8.0, 8.0],
                    CompositedSurfaceLayer::Window,
                    false,
                ),
                placement(
                    901,
                    9010,
                    [12.0, 0.0, 8.0, 8.0],
                    CompositedSurfaceLayer::Popup,
                    true,
                ),
            ],
        );
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        assert_eq!(harness.pixel(80, 6, 2), [255, 0, 0, 255]);
        assert_eq!(harness.pixel(80, 10, 2), [0, 255, 0, 255]);
        assert_eq!(harness.pixel(80, 14, 2), [255, 0, 255, 255]);
        assert_eq!(harness.pixel(80, 18, 2), [255, 0, 255, 255]);

        harness.viewport(80, 8.0, 200);
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        assert_eq!(harness.pixel(80, 4, 4), [0, 255, 0, 255]);
        assert_eq!(harness.pixel(80, 9, 15), [255, 0, 255, 255]);
        assert_eq!(harness.pixel(80, 23, 15), [255, 0, 255, 255]);
        assert_eq!(harness.pixel(80, 26, 4), [0, 0, 0, 255]);
        assert_eq!(harness.pixel(80, 9, 18), [0, 0, 0, 255]);
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::ReusedIdle
        );
    }

    #[test]
    fn the_pointer_reaches_the_frame_in_the_outputs_viewport_pixels() {
        let viewport = OutputViewport {
            origin_x: 3440.0,
            origin_y: 0.0,
            scale_percent: 200,
            explicit: true,
        };
        assert_eq!(
            viewport.pointer_in_output([3500.0, 20.0], [10.0, -4.0]),
            ([120.0, 40.0], [20.0, -8.0])
        );
        assert_eq!(
            OutputViewport::unset(200).pointer_in_output([3500.0, 20.0], [10.0, -4.0]),
            ([3500.0, 20.0], [10.0, -4.0])
        );

        let mut harness = Harness::new(RenderTier::Cpu, &[(80, 48, 32)]);
        let [reset, _, _] = desktop_stream();
        harness.frame(80, ScenePlaneKind::Normal, Some(&reset));
        harness.viewport(80, 3440.0, 200);
        let reply = harness.submit(
            FrameRequest::new(80)
                .at(2_000_000_000)
                .pointer([3450.0, 12.0], [6.0, 2.0]),
        );
        assert!(
            matches!(
                reply,
                RendererMessage::FrameReady {
                    status: FrameStatus::Rendered,
                    ..
                }
            ),
            "{reply:?}"
        );
        assert_eq!(
            harness
                .renderer()
                .last_pointer(output_target_key(80, ScenePlaneKind::Normal)),
            Some([20.0, 24.0])
        );
    }

    #[test]
    fn a_desktop_at_its_node_limit_still_composes_every_live_surface() {
        let limit = SceneBudget::default().max_nodes;
        let mut tree = SceneTree::with_budget(SceneId(1), composed_scene_budget());
        let leaves = limit - 2;
        for id in 0..leaves as u64 {
            tree.upsert_node(solid_box(100 + id, [0.0, 0.0, 1.0, 1.0], GRAY))
                .unwrap();
        }
        tree.upsert_node(group_node(3, (100..100 + leaves as u64).collect()))
            .unwrap();
        tree.upsert_node(root(vec![3])).unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();
        assert_eq!(tree.len(), limit);

        let mut over = SceneTree::with_budget(SceneId(1), composed_scene_budget());
        apply_producer_batch(&mut over, layered_desktop()).unwrap();
        let mut grown = tree.clone();
        let refused = apply_producer_batch(
            &mut grown,
            scene_batch(
                1,
                2,
                vec![SceneDelta::UpsertNode(solid_box(
                    99,
                    [0.0, 0.0, 1.0, 1.0],
                    GRAY,
                ))],
            ),
        );
        assert!(
            matches!(
                refused,
                Err(SceneError::BudgetExceeded {
                    resource: "max_nodes",
                    ..
                })
            ),
            "{refused:?}"
        );
        assert_eq!(grown, tree, "a refused batch changes nothing");

        let mut clipped = placement(
            900,
            9000,
            [0.0, 0.0, 8.0, 8.0],
            CompositedSurfaceLayer::Window,
            false,
        );
        clipped.clip = Some([0.0, 0.0, 4.0, 4.0]);
        let surfaces = FrameSurfaces {
            shell_above_clients: false,
            surfaces: vec![clipped; MAX_FRAME_SURFACES],
            revision: 1,
        };
        let mut composed = tree.clone();
        splice_frame_surfaces(&mut composed, &surfaces).unwrap();
        apply_viewport_camera(&mut composed, Transform3D::scale(2.0, 2.0, 1.0)).unwrap();
        assert_eq!(composed.len(), limit + 2 * MAX_FRAME_SURFACES + 1);
    }

    #[test]
    fn a_frame_whose_live_surfaces_cannot_be_spliced_is_rejected() {
        let mut harness = Harness::new(RenderTier::Cpu, &[(80, 64, 40)]);
        harness.register_buffer(9000, 900, 16, [0, 255, 0, 255]);
        let mut desktop = layered_desktop();
        desktop.deltas.insert(
            1,
            SceneDelta::UpsertNode(solid_box(SURFACE_NODE_ID_BASE, [0.0, 0.0, 1.0, 1.0], GRAY)),
        );
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, Some(&desktop)),
            FrameStatus::Rendered
        );
        let window = placement(
            900,
            9000,
            [8.0, 8.0, 16.0, 16.0],
            CompositedSurfaceLayer::Window,
            false,
        );
        harness.surfaces(80, ScenePlaneKind::Normal, true, vec![window.clone()]);
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rejected
        );
        assert!(!harness
            .server
            .composed_frames
            .contains_key(&(80, ScenePlaneKind::Normal)));

        harness.frame(80, ScenePlaneKind::Normal, Some(&layered_desktop()));
        assert_eq!(harness.pixel(80, 12, 12), [0, 255, 0, 255]);
    }

    #[test]
    fn unlocking_frees_the_lock_screens_working_target_on_vulkan() {
        let mut harness = Harness::new(RenderTier::Vulkan, &[(80, 48, 32)]);
        let [reset, _, _] = desktop_stream();
        harness.frame(80, ScenePlaneKind::Normal, Some(&reset));
        let unlocked = harness.renderer().working_target_count();
        let targets = harness.renderer().render_target_count();
        let lock = single_node_batch(9, 1, false, solid(2, 0.0, RED));
        harness.frame(80, ScenePlaneKind::Exclusive, Some(&lock));
        assert_eq!(harness.renderer().working_target_count(), unlocked + 1);
        assert_eq!(harness.renderer().render_target_count(), targets + 1);
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::ReusedIdle
        );
        assert_eq!(harness.renderer().working_target_count(), unlocked);
        assert_eq!(harness.renderer().render_target_count(), targets);
        assert_eq!(harness.pixel(80, 12, 4), [0, 255, 0, 255]);
    }

    #[test]
    fn pipelined_apply_scene_deltas_preserve_order_across_outputs_and_reject_gaps() {
        let mut harness = Harness::new(RenderTier::Cpu, &[(80, 32, 16), (81, 32, 16)]);
        let [reset, rev2, rev3] = desktop_stream();

        let send_delta = |harness: &mut Harness,
                          plane: ScenePlaneKind,
                          batch: &SceneDeltaBatch,
                          expected_prev: Option<u64>| {
            let ring_slice = harness.write_batch(batch);
            harness.post(RendererMessage::ApplySceneDelta {
                plane,
                for_capture: false,
                ring_slice,
                expected_prev_sequence: expected_prev,
            });
        };

        send_delta(&mut harness, ScenePlaneKind::Normal, &reset, None);
        send_delta(&mut harness, ScenePlaneKind::Normal, &rev2, Some(1));
        send_delta(&mut harness, ScenePlaneKind::Normal, &rev3, Some(2));
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        assert_eq!(
            harness.frame(81, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        assert_eq!(harness.pixel(80, 12, 4), [0, 0, 255, 255]);
        assert_eq!(harness.pixel(81, 12, 4), [0, 0, 255, 255]);

        let rev5 = scene_batch(1, 5, vec![SceneDelta::UpsertNode(solid(3, 8.0, RED))]);
        send_delta(&mut harness, ScenePlaneKind::Normal, &rev5, Some(3));
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        assert_eq!(harness.pixel(80, 12, 4), [255, 0, 0, 255]);

        let rev7_gap = scene_batch(1, 7, vec![SceneDelta::UpsertNode(solid(3, 8.0, GREEN))]);
        send_delta(&mut harness, ScenePlaneKind::Normal, &rev7_gap, Some(6));
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rejected
        );

        let reset8 = scene_batch(
            1,
            8,
            vec![
                SceneDelta::Reset {
                    scene_id: SceneId(1),
                },
                SceneDelta::UpsertNode(solid(2, 8.0, GREEN)),
                SceneDelta::UpsertNode(root(vec![2])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        );
        send_delta(&mut harness, ScenePlaneKind::Normal, &reset8, None);
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        assert_eq!(harness.pixel(80, 12, 4), [0, 255, 0, 255]);
    }

    fn shm_picture(x: u32, y: u32) -> [u8; 4] {
        [
            10 + 20 * x as u8,
            200 - 30 * y as u8,
            5 + 7 * x as u8 + 60 * y as u8,
            255,
        ]
    }

    #[track_caller]
    fn shm_bytes(fourcc: u32, size: [u32; 2], stride: u32) -> Vec<u8> {
        use seeddesk_core::renderer_protocol::{
            SHM_ARGB8888_FOURCC, SHM_XBGR8888_FOURCC, SHM_XRGB8888_FOURCC,
        };
        let mut bytes = vec![0u8; (stride * size[1]) as usize];
        for y in 0..size[1] {
            for x in 0..size[0] {
                let [r, g, b, a] = shm_picture(x, y);
                let a = match fourcc {
                    SHM_XRGB8888_FOURCC | SHM_XBGR8888_FOURCC => 0,
                    _ => a,
                };
                let pixel = match fourcc {
                    SHM_ARGB8888_FOURCC | SHM_XRGB8888_FOURCC => [b, g, r, a],
                    _ => [r, g, b, a],
                };
                let at = (y * stride + x * 4) as usize;
                bytes[at..at + 4].copy_from_slice(&pixel);
            }
        }
        bytes
    }

    fn shows_surfaces(surfaces: &[u64], size: [u32; 2]) -> SceneDeltaBatch {
        let mut deltas: Vec<SceneDelta> = surfaces
            .iter()
            .enumerate()
            .map(|(index, &surface_id)| {
                SceneDelta::UpsertNode(external_surface(
                    10 + index as u64,
                    surface_id,
                    0,
                    [
                        (index as u32 * size[0]) as f32,
                        0.0,
                        size[0] as f32,
                        size[1] as f32,
                    ],
                    [0.0, 0.0, size[0] as f32, size[1] as f32],
                    None,
                ))
            })
            .collect();
        deltas.push(SceneDelta::UpsertNode(auto_group_node(
            1,
            (0..surfaces.len() as u64).map(|i| 10 + i).collect(),
        )));
        deltas.push(SceneDelta::SetRoot(Some(NodeId(1))));
        scene_batch(1, 1, deltas)
    }

    #[test]
    fn shared_memory_pixels_are_the_same_on_every_tier_and_upload_path() {
        use seeddesk_core::renderer_protocol::{
            SHM_ARGB8888_FOURCC, SHM_XBGR8888_FOURCC, SHM_XRGB8888_FOURCC,
        };
        const SIZE: [u32; 2] = [7, 4];
        let formats = [
            SHM_ARGB8888_FOURCC,
            SHM_XRGB8888_FOURCC,
            SHM_ABGR8888_FOURCC,
            SHM_XBGR8888_FOURCC,
        ];
        let strides = [SIZE[0] * 4, SIZE[0] * 4 + 20, SIZE[0] * 4 + 6];
        let outputs = [(80, SIZE[0] * 4, SIZE[1])];
        for (name, tier, imports) in [
            ("processor", RenderTier::Cpu, false),
            ("OpenGL ES", RenderTier::Gles3, false),
            ("Vulkan, staged", RenderTier::Vulkan, false),
            ("Vulkan, imported", RenderTier::Vulkan, true),
        ] {
            let mut harness = if imports {
                Harness::importing(&outputs, RENDERER_PROTOCOL_MINOR)
            } else {
                Harness::new(tier, &outputs)
            };
            assert_eq!(harness.renderer().active_tier(), tier);
            for (round, stride) in strides.into_iter().enumerate() {
                let mut memfds = Vec::new();
                for (index, fourcc) in formats.into_iter().enumerate() {
                    let memfd = shm_memfd(&shm_bytes(fourcc, SIZE, stride));
                    let id = 100 * (round as u64 + 1) + index as u64;
                    harness.register_shm(
                        id,
                        500 + index as u64,
                        shm_backing(fourcc, SIZE, stride),
                        &memfd,
                    );
                    memfds.push(memfd);
                }
                if tier == RenderTier::Vulkan {
                    let imported = if imports { formats.len() } else { 0 };
                    assert_eq!(
                        harness.live_uploads(),
                        (formats.len(), imported),
                        "{name}, stride {stride}"
                    );
                }
                let batch = SceneDeltaBatch {
                    sequence: round as u64 + 1,
                    ..shows_surfaces(&[500, 501, 502, 503], SIZE)
                };
                assert_eq!(
                    harness.frame(80, ScenePlaneKind::Normal, Some(&batch)),
                    FrameStatus::Rendered
                );
                for index in 0..formats.len() as u32 {
                    for y in 0..SIZE[1] {
                        for x in 0..SIZE[0] {
                            assert_eq!(
                                harness.pixel(80, index * SIZE[0] + x, y),
                                shm_picture(x, y),
                                "{name}, format {index}, stride {stride}, at ({x}, {y})"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_shared_memory_surface_is_flipped_where_its_placement_says() {
        use seeddesk_core::renderer_protocol::SHM_XRGB8888_FOURCC;
        const SIZE: [u32; 2] = [4, 4];
        for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
            let mut harness = Harness::new(tier, &[(80, SIZE[0], SIZE[1])]);
            let memfd = shm_memfd(&shm_bytes(SHM_XRGB8888_FOURCC, SIZE, 16));
            harness.register_shm(1, 500, shm_backing(SHM_XRGB8888_FOURCC, SIZE, 16), &memfd);
            let mut flipped = placement(
                500,
                1,
                [0.0, 0.0, SIZE[0] as f32, SIZE[1] as f32],
                CompositedSurfaceLayer::Window,
                false,
            );
            flipped.y_inverted = true;
            harness.surfaces(80, ScenePlaneKind::Normal, false, vec![flipped]);
            harness.frame(80, ScenePlaneKind::Normal, Some(&shows_surfaces(&[], SIZE)));
            for y in 0..SIZE[1] {
                assert_eq!(
                    harness.pixel(80, 1, y),
                    shm_picture(1, SIZE[1] - 1 - y),
                    "{tier:?}"
                );
            }
        }
    }

    #[test]
    fn a_shared_memory_surface_takes_another_texture_for_another_format() {
        use seeddesk_core::renderer_protocol::{SHM_ARGB8888_FOURCC, SHM_XBGR8888_FOURCC};
        const SIZE: [u32; 2] = [7, 4];
        let mut harness = Harness::importing(&[(80, SIZE[0], SIZE[1])], RENDERER_PROTOCOL_MINOR);
        let mut memfds = Vec::new();
        let mut sequence = 0;
        let mut commit = |harness: &mut Harness, fourcc: u32| {
            let memfd = shm_memfd(&shm_bytes(fourcc, SIZE, 28));
            sequence += 1;
            harness.register_shm(sequence, 500, shm_backing(fourcc, SIZE, 28), &memfd);
            if sequence > 1 {
                harness.post(RendererMessage::ReleaseClientBuffer {
                    buffer_id: sequence - 1,
                });
            }
            memfds.push(memfd);
            let batch = SceneDeltaBatch {
                sequence,
                ..shows_surfaces(&[500], SIZE)
            };
            harness.frame(80, ScenePlaneKind::Normal, Some(&batch));
            assert_eq!(harness.pixel(80, 3, 2), shm_picture(3, 2));
            harness.shm_texture(500)
        };
        let blue_first = commit(&mut harness, SHM_ARGB8888_FOURCC);
        assert_eq!(blue_first.format(), wgpu::TextureFormat::Bgra8Unorm);
        assert!(Arc::ptr_eq(
            &blue_first,
            &commit(&mut harness, SHM_ARGB8888_FOURCC)
        ));
        let red_first = commit(&mut harness, SHM_ABGR8888_FOURCC);
        assert_eq!(red_first.format(), wgpu::TextureFormat::Rgba8Unorm);
        assert!(!Arc::ptr_eq(&blue_first, &red_first));
        assert!(Arc::ptr_eq(
            &red_first,
            &commit(&mut harness, SHM_XBGR8888_FOURCC)
        ));
        let back = commit(&mut harness, SHM_ARGB8888_FOURCC);
        assert_eq!(back.format(), wgpu::TextureFormat::Bgra8Unorm);
        assert_eq!(harness.live_uploads(), (1, 1));
    }

    #[test]
    fn a_closed_shared_memory_surface_leaves_nothing_mapped_or_imported() {
        use seeddesk_core::renderer_protocol::{MAX_SHM_UPLOAD_SLOTS, SHM_XRGB8888_FOURCC};
        const SIZE: [u32; 2] = [7, 4];
        let outputs = [(80, SIZE[0], SIZE[1])];
        for imports in [true, false] {
            let mut harness = if imports {
                Harness::importing(&outputs, RENDERER_PROTOCOL_MINOR)
            } else {
                Harness::new(RenderTier::Vulkan, &outputs)
            };
            let counted = |count: usize| (count, if imports { count } else { 0 });
            let bytes = shm_bytes(SHM_XRGB8888_FOURCC, SIZE, 28);
            let slots: Vec<SealedMemfd> = (0..MAX_SHM_UPLOAD_SLOTS)
                .map(|_| shm_memfd(&bytes))
                .collect();
            let mut id = 0;
            for _ in 0..3 {
                for slot in &slots {
                    id += 1;
                    harness.register_shm(id, 500, shm_backing(SHM_XRGB8888_FOURCC, SIZE, 28), slot);
                    if id > 1 {
                        harness.post(RendererMessage::ReleaseClientBuffer { buffer_id: id - 1 });
                    }
                    let batch = SceneDeltaBatch {
                        sequence: id,
                        ..shows_surfaces(&[500], SIZE)
                    };
                    harness.frame(80, ScenePlaneKind::Normal, Some(&batch));
                }
            }
            assert_eq!(harness.live_uploads(), counted(MAX_SHM_UPLOAD_SLOTS));

            let another = shm_memfd(&bytes);
            id += 1;
            harness.register_shm(
                id,
                500,
                shm_backing(SHM_XRGB8888_FOURCC, SIZE, 28),
                &another,
            );
            assert_eq!(harness.live_uploads(), counted(MAX_SHM_UPLOAD_SLOTS));

            let small = [3, 2];
            let resized = shm_memfd(&shm_bytes(SHM_XRGB8888_FOURCC, small, 12));
            id += 1;
            harness.register_shm(
                id,
                500,
                shm_backing(SHM_XRGB8888_FOURCC, small, 12),
                &resized,
            );
            assert_eq!(harness.live_uploads(), counted(1));

            let other = shm_memfd(&bytes);
            harness.register_shm(900, 501, shm_backing(SHM_XRGB8888_FOURCC, SIZE, 28), &other);
            assert_eq!(harness.live_uploads(), counted(2));
            harness.frame(
                80,
                ScenePlaneKind::Normal,
                Some(&SceneDeltaBatch {
                    sequence: 100,
                    ..shows_surfaces(&[500, 501], SIZE)
                }),
            );
            for buffer_id in [id - 1, id, 900] {
                harness.post(RendererMessage::ReleaseClientBuffer { buffer_id });
            }
            assert_eq!(harness.live_uploads(), (0, 0));
            assert!(!harness.renderer().has_external_gpu_texture(SurfaceId(500)));
        }
    }

    #[test]
    fn an_older_brokers_shared_memory_is_staged() {
        use seeddesk_core::renderer_protocol::{RENDERER_SHM_READING_MINOR, SHM_ARGB8888_FOURCC};
        const SIZE: [u32; 2] = [7, 4];
        for (minor, imported) in [
            (RENDERER_SHM_READING_MINOR - 1, 0),
            (RENDERER_SHM_READING_MINOR, 1),
        ] {
            let mut harness = Harness::importing(&[(80, SIZE[0], SIZE[1])], minor);
            let memfd = shm_memfd(&shm_bytes(SHM_ARGB8888_FOURCC, SIZE, 28));
            harness.register_shm(1, 500, shm_backing(SHM_ARGB8888_FOURCC, SIZE, 28), &memfd);
            assert_eq!(harness.live_uploads(), (1, imported));
            harness.frame(
                80,
                ScenePlaneKind::Normal,
                Some(&shows_surfaces(&[500], SIZE)),
            );
            assert_eq!(harness.pixel(80, 3, 2), shm_picture(3, 2));
        }
    }

    #[test]
    fn a_shared_memory_buffer_too_large_for_a_texture_is_refused_alone() {
        use seeddesk_core::renderer_protocol::SHM_ARGB8888_FOURCC;
        const SIZE: [u32; 2] = [7, 4];
        let mut harness = Harness::importing(&[(80, SIZE[0], SIZE[1])], RENDERER_PROTOCOL_MINOR);
        let memfd = shm_memfd(&shm_bytes(SHM_ARGB8888_FOURCC, SIZE, 28));
        harness.register_shm(1, 500, shm_backing(SHM_ARGB8888_FOURCC, SIZE, 28), &memfd);
        let width = harness
            .renderer()
            .shared_vulkan_device()
            .unwrap()
            .limits()
            .max_texture_dimension_2d
            + 1;
        let wide = SealedMemfd::create("wide-client-buffer", width as usize * 4, true).unwrap();
        let reply = harness.register_shm_buffer(
            2,
            500,
            shm_backing(SHM_ARGB8888_FOURCC, [width, 1], width * 4),
            &wide,
        );
        assert!(
            matches!(
                reply,
                RendererMessage::ClientBufferStatus {
                    buffer_id: 2,
                    ok: false,
                    ..
                }
            ),
            "{reply:?}"
        );
        harness.frame(
            80,
            ScenePlaneKind::Normal,
            Some(&shows_surfaces(&[500], SIZE)),
        );
        assert_eq!(harness.pixel(80, 3, 2), shm_picture(3, 2));
        assert_eq!(harness.live_uploads(), (1, 1));
    }

    #[test]
    fn opaque_dmabuf_client_buffers_draw_opaque_across_frames_flips_colour_descs_and_captures() {
        use crate::dmabuf_vulkan::{drm_fourcc, drm_fourcc_info, ImportedDmaBufTexture};

        const SIZE: [u32; 2] = [8, 8];
        let mut harness = Harness::new(RenderTier::Vulkan, &[(80, SIZE[0], SIZE[1])]);
        let device = Arc::clone(harness.renderer().shared_vulkan_device().unwrap());
        let queue = Arc::clone(harness.renderer().shared_vulkan_queue().unwrap());

        let make_dmabuf = |fourcc_code: [u8; 4], bytes_per_pixel: u32, data: &[u8]| {
            let fourcc = drm_fourcc(fourcc_code);
            let info = drm_fourcc_info(fourcc).unwrap();
            let extent = wgpu::Extent3d {
                width: SIZE[0],
                height: SIZE[1],
                depth_or_array_layers: 1,
            };
            let texture = Arc::new(device.create_texture(&wgpu::TextureDescriptor {
                label: Some("test dmabuf"),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: info.wgpu_format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            }));
            queue.write_texture(
                texture.as_image_copy(),
                data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(SIZE[0] * bytes_per_pixel),
                    rows_per_image: Some(SIZE[1]),
                },
                extent,
            );
            let view = Arc::new(texture.create_view(&wgpu::TextureViewDescriptor::default()));
            ImportedDmaBufTexture {
                texture,
                view,
                raw_image: vk::Image::null(),
                width: SIZE[0],
                height: SIZE[1],
                format: info.wgpu_format,
                fourcc,
                modifier: 0,
                bgra_swizzle: info.bgra_swizzle,
                opaque: info.opaque,
                scanout_target: false,
                y_inverted: false,
            }
        };

        let mut xr24_pixels = Vec::with_capacity((SIZE[0] * SIZE[1] * 4) as usize);
        for y in 0..SIZE[1] {
            let (r, g, b) = if y < 4 {
                (200u8, 40, 20)
            } else {
                (220, 200, 20)
            };
            for _ in 0..SIZE[0] {
                xr24_pixels.extend_from_slice(&[b, g, r, 0]);
            }
        }
        let surface_id = SurfaceId(500);
        harness
            .server
            .bind_imported_dmabuf(10, surface_id, make_dmabuf(*b"XR24", 4, &xr24_pixels));
        assert_eq!(
            harness.renderer().external_surface_alpha(surface_id),
            Some(SurfaceAlpha::Opaque)
        );

        harness.post(RendererMessage::SetSourceColorDescription {
            description_id: 7,
            matrix_3x3: IDENTITY_MATRIX,
            lut_ring_slice: None,
            premultiplied: false,
        });

        let desktop = scene_batch(
            1,
            1,
            vec![
                SceneDelta::Reset {
                    scene_id: SceneId(1),
                },
                SceneDelta::UpsertNode(solid_box(100, [0.0, 0.0, 8.0, 8.0], [0.0, 1.0, 0.0, 1.0])),
                SceneDelta::UpsertNode(group_node(3, vec![100])),
                SceneDelta::UpsertNode(root(vec![3])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        );
        let mut win = placement(
            surface_id.0,
            10,
            [0.0, 0.0, 8.0, 8.0],
            CompositedSurfaceLayer::Window,
            false,
        );
        win.color_description_id = Some(7);
        harness.surfaces(80, ScenePlaneKind::Normal, false, vec![win.clone()]);
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, Some(&desktop)),
            FrameStatus::Rendered
        );
        assert_eq!(
            harness.renderer().external_surface_alpha(surface_id),
            Some(SurfaceAlpha::Opaque)
        );
        assert_eq!(harness.pixel(80, 2, 1), [200, 40, 20, 255]);
        assert_eq!(harness.pixel(80, 2, 6), [220, 200, 20, 255]);

        win.y_inverted = true;
        harness.surfaces(80, ScenePlaneKind::Normal, false, vec![win.clone()]);
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        assert_eq!(
            harness.renderer().external_surface_alpha(surface_id),
            Some(SurfaceAlpha::Opaque)
        );
        assert_eq!(harness.pixel(80, 2, 1), [220, 200, 20, 255]);
        assert_eq!(harness.pixel(80, 2, 6), [200, 40, 20, 255]);

        let cap_batch = single_node_batch(
            99,
            1,
            true,
            external_surface(
                1,
                surface_id.0,
                10,
                [0.0, 0.0, 8.0, 8.0],
                [0.0, 0.0, 8.0, 8.0],
                Some(7),
            ),
        );
        let cap_slice = harness.write_batch(&cap_batch);
        let (reply, cap_target) =
            harness.submit_capture(80, SIZE[0], SIZE[1], cap_slice, [0.0, 1.0, 0.0, 1.0]);
        assert!(matches!(
            reply,
            RendererMessage::CaptureReady { ok: true, .. }
        ));
        let stride = SIZE[0] * 4;
        assert_eq!(pixel_at(&cap_target, stride, 2, 1), [220, 200, 20, 255]);
        assert_eq!(pixel_at(&cap_target, stride, 2, 6), [200, 40, 20, 255]);

        let transparent_ar24 = [0u8, 0, 200, 0].repeat((SIZE[0] * SIZE[1]) as usize);
        harness.server.bind_imported_dmabuf(
            11,
            surface_id,
            make_dmabuf(*b"AR24", 4, &transparent_ar24),
        );
        win.buffer_id = 11;
        win.y_inverted = false;
        harness.surfaces(80, ScenePlaneKind::Normal, false, vec![win]);
        assert_eq!(
            harness.frame(80, ScenePlaneKind::Normal, None),
            FrameStatus::Rendered
        );
        assert_eq!(
            harness.renderer().external_surface_alpha(surface_id),
            Some(SurfaceAlpha::Straight)
        );
        assert_eq!(harness.pixel(80, 2, 1), [0, 255, 0, 255]);
    }

    #[test]
    fn frame_particles_draw_with_viewport_scale_strip_placeholders_clear_and_obey_gates() {
        use seeddesk_core::renderer_protocol::{
            encode_frame_particles, FrameParticle, FrameParticleLayer,
        };

        let mut harness = RendererTestHarness::new(RenderTier::Cpu, &[(1, 32, 32)]);
        // Output sits at logical origin (100, 50) with 200% scale: logical (108, 58) maps to
        // output device pixel (16, 16).
        harness.post(RendererMessage::SetOutputViewport {
            output_id: 1,
            origin_x: 100.0,
            origin_y: 50.0,
            scale_percent: 200,
        });

        // Desktop tree containing a placeholder emitter MaterialPass in GROUP_PARTICLES_FRONT_ID
        // (NodeId(12)) with bogus uniforms that must be stripped even when no live particles arrive,
        // plus a blue shell chrome rect covering logical (104..112, 54..62) so layer Z-order
        // (Desktop behind chrome vs Front in front of chrome) is observable.
        let placeholder_pass = SceneNode::new(
            NodeId(500),
            NodeKind::MaterialPass {
                bounds: RectF::new(100.0, 50.0, 16.0, 16.0),
                shader_id: seeddesk_render::effects::BuiltinEffect::Particles.shader_id(),
                uniforms: [0.0; 16],
                inputs: Vec::new(),
                ping_pong_id: None,
                quality_cost: 20,
            },
        );
        let chrome_rect = solid_box(501, [104.0, 54.0, 8.0, 8.0], [0.0, 0.0, 1.0, 1.0]);
        let batch = scene_batch(
            1,
            1,
            vec![
                SceneDelta::Reset {
                    scene_id: SceneId(1),
                },
                SceneDelta::UpsertNode(chrome_rect),
                SceneDelta::UpsertNode(placeholder_pass),
                SceneDelta::UpsertNode(group_node(5, vec![501])),
                SceneDelta::UpsertNode(group_node(12, vec![500])),
                SceneDelta::UpsertNode(group_node(DESKTOP_ROOT_ID.0, vec![5, 12])),
                SceneDelta::SetRoot(Some(DESKTOP_ROOT_ID)),
            ],
        );
        let scene_slice = harness.write_batch(&batch);

        // Frame 1: no live particles — placeholder pass is stripped, only blue chrome shows.
        let reply = harness.submit(
            FrameRequest::new(1)
                .slice(scene_slice)
                .background([0.0, 0.0, 0.0, 1.0]),
        );
        assert!(matches!(
            reply,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        assert_eq!(harness.pixel(1, 16, 16), [0, 0, 255, 255]);
        assert_eq!(harness.pixel(1, 4, 4), [0, 0, 0, 255]);

        let write_particles =
            |harness: &mut RendererTestHarness, particles: &[FrameParticle]| -> RingSlice {
                let bytes = encode_frame_particles(particles).unwrap();
                harness.write_bytes(&bytes)
            };

        let front_red = FrameParticle {
            layer: FrameParticleLayer::Front,
            sprite: 2, // Pixel (solid square)
            centre: [108.0, 58.0],
            axis: [1.0, 0.0],
            extent: [2.0, 2.0],
            flip: 1.0,
            colour: [1.0, 0.0, 0.0, 1.0],
            glow: 0.0,
            variant: 0.0,
        };
        let desktop_green_behind_chrome = FrameParticle {
            layer: FrameParticleLayer::Desktop,
            sprite: 2,
            centre: [108.0, 58.0],
            axis: [1.0, 0.0],
            extent: [3.0, 3.0],
            flip: 1.0,
            colour: [0.0, 1.0, 0.0, 1.0],
            glow: 0.0,
            variant: 0.0,
        };
        let desktop_green_open = FrameParticle {
            layer: FrameParticleLayer::Desktop,
            sprite: 2,
            centre: [102.0, 52.0],
            axis: [1.0, 0.0],
            extent: [1.5, 1.5],
            flip: 1.0,
            colour: [0.0, 1.0, 0.0, 1.0],
            glow: 0.0,
            variant: 0.0,
        };
        let p_slice = write_particles(
            &mut harness,
            &[front_red, desktop_green_behind_chrome, desktop_green_open],
        );

        // Frame 2: Front red particle paints over blue chrome at (16, 16); Desktop green particle
        // paints on open background at (4, 4) while staying behind blue chrome at (11, 16).
        let reply = harness.submit(
            FrameRequest::new(1)
                .at(2_000_000_000)
                .particles_slice(Some(p_slice)),
        );
        assert!(matches!(
            reply,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        assert_eq!(harness.pixel(1, 16, 16), [255, 0, 0, 255]);
        assert_eq!(harness.pixel(1, 11, 16), [0, 0, 255, 255]);
        assert_eq!(harness.pixel(1, 4, 4), [0, 255, 0, 255]);

        // Frame 3: Accessibility gates suppress particles cleanly.
        for a11y in [
            [true, false, false],
            [false, true, false],
            [false, false, true],
        ] {
            let reply = harness.submit(
                FrameRequest::new(1)
                    .at(3_000_000_000)
                    .a11y(a11y)
                    .particles_slice(Some(p_slice)),
            );
            assert!(matches!(
                reply,
                RendererMessage::FrameReady {
                    status: FrameStatus::Rendered,
                    ..
                }
            ));
            assert_eq!(harness.pixel(1, 16, 16), [0, 0, 255, 255], "a11y={a11y:?}");
            assert_eq!(harness.pixel(1, 4, 4), [0, 0, 0, 255], "a11y={a11y:?}");
        }

        // Frame 4: Exclusive plane never draws particles.
        let reply = harness.submit(
            FrameRequest::new(1)
                .at(4_000_000_000)
                .plane(ScenePlaneKind::Exclusive)
                .particles_slice(Some(p_slice)),
        );
        assert!(matches!(
            reply,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        assert_eq!(harness.pixel(1, 16, 16), [0, 0, 0, 255]);
        assert_eq!(harness.pixel(1, 4, 4), [0, 0, 0, 255]);

        // Frame 5: Back to Normal with particles, then Frame 6 without particles clears them.
        harness.submit(
            FrameRequest::new(1)
                .at(5_000_000_000)
                .particles_slice(Some(p_slice)),
        );
        assert_eq!(harness.pixel(1, 16, 16), [255, 0, 0, 255]);

        let reply = harness.submit(FrameRequest::new(1).at(6_000_000_000));
        assert!(matches!(
            reply,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                reused_idle_frame: false,
                ..
            }
        ));
        assert_eq!(harness.pixel(1, 16, 16), [0, 0, 255, 255]);
        assert_eq!(harness.pixel(1, 4, 4), [0, 0, 0, 255]);
    }
}
