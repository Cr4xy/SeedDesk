//! Unified [`SceneRenderer`] facade over Vulkan (Tier 2), OpenGL ES 3.0 (Tier 1), and CPU (Tier 0)
//! backends with [`RenderTier::LADDER`] fallback, [`QualityLadder`], unbreakable
//! [`AccessibilityOverrides`], caching/damage tracking, idle-frame zero-work reuse, and
//! content-free [`FramePassTimings`].

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{bail, ensure};
use seeddesk_scene::{
    ColorRgba, DamageTracker, EvaluatedNode, EvaluatedScene, FrameEvalContext, MaterialInput,
    NodeKind, RectF, ResourceId, SceneTree, ShaderId, SurfaceId,
};
use serde::{Deserialize, Serialize};

use crate::atlas::TextureAtlas;
use crate::color::{ColorSpaceMode, OutputColorTransform};
use crate::pass3d::{
    self, CustomShaderRegistry, MaterialCpuHook, Pass3dFrame, PingPongFormat, PingPongId,
    ResourceTextureStore,
};
use crate::pipeline_builder::{PipelinePreparation, PipelineReadiness, PipelineWaker};
use crate::quality::{AccessibilityOverrides, QualityLadder, QualityLevel};
use crate::tier0_cpu::{
    pixel_rects_to_rectf, render_tree_cpu_with_damage, resolve_pixel_damage_rects,
    CpuRenderContext, CpuTargetState,
};
use crate::tier1_gles3::Gles3Backend;
use crate::tier2_vulkan::VulkanBackend;
use crate::tiles::TileCache;
use crate::wgsl::{CompiledShader, DiskShaderCache, ShaderPolicy};
use crate::RenderTier;

/// How an external surface's texels carry alpha, stated where the surface
/// is registered; every tier samples the surface accordingly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SurfaceAlpha {
    /// Colour already multiplied by alpha: a Wayland client's buffer, by the
    /// protocol's convention, unless its colour description says otherwise.
    #[default]
    Premultiplied,
    /// Colour independent of alpha: a frame a [`SceneRenderer`] returned.
    Straight,
    /// The fourth channel is padding (for example `XRGB8888`, `XBGR8888`,
    /// `XBGR16161616F`): every texel is opaque (`alpha = 1.0`), whatever
    /// its fourth channel holds.
    Opaque,
}

impl SurfaceAlpha {
    #[must_use]
    pub fn is_premultiplied(self) -> bool {
        self == Self::Premultiplied
    }

    #[must_use]
    pub fn is_opaque(self) -> bool {
        self == Self::Opaque
    }

    /// Shader flag shared by the quad and built-in effect shaders: `0.0`
    /// straight, `1.0` premultiplied, `2.0` opaque.
    #[must_use]
    pub(crate) fn shader_flag(self) -> f32 {
        match self {
            Self::Straight => 0.0,
            Self::Premultiplied => 1.0,
            Self::Opaque => 2.0,
        }
    }
}

/// Registered client/compositor RGBA8 pixel buffer referenced by [`seeddesk_scene::NodeKind::ExternalSurface`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalSurfaceBuffer {
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8 pixels, shared rather than copied with the
    /// frame they were rendered into.
    pub rgba: Arc<Vec<u8>>,
    pub alpha: SurfaceAlpha,
    /// Changes whenever these pixels are replaced, so a GPU tier uploads a
    /// surface again only when its contents changed.
    pub generation: u64,
}

/// Most render targets (for example an output's plane) whose idle frame
/// and damage state a [`SceneRenderer`] keeps at once; the least recently
/// drawn one is forgotten first.
pub const MAX_RENDER_TARGETS: usize = 16;

/// GPU-resident external texture (for example an imported Wayland client DMA-BUF
/// on the shared Vulkan device) sampled directly on the GPU without CPU upload.
#[derive(Clone, Debug)]
pub struct ExternalGpuTexture {
    pub texture: Arc<wgpu::Texture>,
    pub view: Arc<wgpu::TextureView>,
    pub width: u32,
    pub height: u32,
    pub y_inverted: bool,
    pub alpha: SurfaceAlpha,
}

/// Strictly content-free per-frame pass timings (in microseconds), matching
/// the `GpuPass` categories in `docs/agents/reference/RENDER_ENGINE.md` §7.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FramePassTimings {
    pub shell_us: u64,
    pub windows_us: u64,
    pub backdrop_blur_us: u64,
    pub screen_effect_us: u64,
    pub window_effect_us: u64,
    pub living_background_us: u64,
    pub particles_us: u64,
    pub color_transform_us: u64,
    pub capture_us: u64,
    pub total_us: u64,
}

#[derive(Clone, Debug)]
pub struct SceneRendererConfig {
    /// Whether software Vulkan adapters (e.g., Mesa `lavapipe`) are permitted for Tier 2.
    pub allow_software_vulkan: bool,
    pub color_mode: ColorSpaceMode,
    /// Target frame budget in microseconds from the output's real refresh rate; `None` (default)
    /// when unknown so the ladder holds [`Self::initial_quality`] instead of judging against an
    /// assumed rate.
    pub target_frame_budget_us: Option<u64>,
    pub initial_quality: QualityLevel,
    /// Unbreakable accessibility overrides applied on top of every frame.
    pub accessibility: AccessibilityOverrides,
    /// Output linear-to-display color transform (matrix, optional LUTs, opacity).
    pub output_transform: OutputColorTransform,
    pub background: ColorRgba,
    /// Atlas shelf page width/height in pixels (default 2048).
    pub atlas_page_size: u32,
    /// Atlas memory ceiling in bytes (default 96 MiB).
    pub atlas_max_bytes: usize,
    /// Picture-tile cache memory ceiling in bytes (default 32 MiB).
    pub tile_cache_max_bytes: usize,
    /// Maximum merged damage rects before coalescing to the full viewport.
    pub max_damage_rects: usize,
    /// Logical-to-physical render scale in percent (default 100).
    pub scale_percent: u16,
    pub shader_cache: Option<Arc<DiskShaderCache>>,
    /// When the GPU tiers build the pipelines a frame draws with: by
    /// default on a background thread, never inside a frame.
    pub pipeline_preparation: PipelinePreparation,
}

impl Default for SceneRendererConfig {
    fn default() -> Self {
        Self {
            allow_software_vulkan: false,
            color_mode: ColorSpaceMode::EncodedSrgb,
            target_frame_budget_us: None,
            initial_quality: QualityLevel::High,
            accessibility: AccessibilityOverrides::default(),
            output_transform: OutputColorTransform::default(),
            background: ColorRgba::BLACK,
            atlas_page_size: TextureAtlas::DEFAULT_PAGE_SIZE,
            atlas_max_bytes: TextureAtlas::DEFAULT_MAX_BYTES,
            tile_cache_max_bytes: TileCache::DEFAULT_MAX_BYTES,
            max_damage_rects: 16,
            scale_percent: 100,
            shader_cache: None,
            pipeline_preparation: PipelinePreparation::default(),
        }
    }
}

/// Output frame produced by [`SceneRenderer::render_scene`] (`P = Vec<u8>`) or
/// [`SceneRenderer::render_scene_shared`] (`P = Arc<Vec<u8>>`, aliased as
/// [`SharedRenderedFrame`]).
#[derive(Clone, Debug, PartialEq)]
pub struct RenderedFrame<P = Vec<u8>> {
    pub width: u32,
    pub height: u32,
    /// Tightly packed top-down RGBA8 pixels (`width * height * 4` bytes).
    pub pixels: P,
    pub tier: RenderTier,
    pub color_mode: ColorSpaceMode,
    pub damage: Vec<RectF>,
    /// `true` when the frame was completely idle (`damage.is_empty()` and no
    /// active animations) and the previous rendered buffer was reused with zero draw work.
    pub reused_idle_frame: bool,
    pub has_active_animations: bool,
    /// `true` when a pass was omitted while its pipeline builds (a window effect's window drawn
    /// plain); redrawn once ready via [`PipelineWaker`], or without one because
    /// `has_active_animations` keeps frames coming.
    pub waits_for_pipelines: bool,
    pub quality_level: QualityLevel,
    pub timings: FramePassTimings,
}

impl<P> RenderedFrame<P> {
    fn map_pixels<Q>(self, f: impl FnOnce(P) -> Q) -> RenderedFrame<Q> {
        RenderedFrame {
            width: self.width,
            height: self.height,
            pixels: f(self.pixels),
            tier: self.tier,
            color_mode: self.color_mode,
            damage: self.damage,
            reused_idle_frame: self.reused_idle_frame,
            has_active_animations: self.has_active_animations,
            waits_for_pipelines: self.waits_for_pipelines,
            quality_level: self.quality_level,
            timings: self.timings,
        }
    }
}

/// [`RenderedFrame`] whose pixels are shared with the renderer's idle-frame
/// cache instead of copied out of it, produced by
/// [`SceneRenderer::render_scene_shared`].
pub type SharedRenderedFrame = RenderedFrame<Arc<Vec<u8>>>;

impl From<SharedRenderedFrame> for RenderedFrame {
    fn from(frame: SharedRenderedFrame) -> Self {
        frame.map_pixels(Arc::unwrap_or_clone)
    }
}

/// Output metadata produced by [`SceneRenderer::render_planned_to_gpu_target`]
/// when rendering directly into a caller-provided GPU texture view with zero
/// CPU readback.
#[derive(Clone, Debug, PartialEq)]
pub struct GpuRenderedFrame {
    pub width: u32,
    pub height: u32,
    pub tier: RenderTier,
    pub color_mode: ColorSpaceMode,
    pub damage: Vec<RectF>,
    /// `true` when the scene was completely idle (`damage.is_empty()` and no
    /// active animations) and the cached GPU working target was presented
    /// directly without re-rendering scene passes.
    pub reused_idle_frame: bool,
    pub has_active_animations: bool,
    /// `true` when a pass was omitted while its pipeline builds (a window effect's window drawn
    /// plain); redrawn once ready via [`PipelineWaker`], or without one because
    /// `has_active_animations` keeps frames coming.
    pub waits_for_pipelines: bool,
    pub quality_level: QualityLevel,
    pub timings: FramePassTimings,
    /// Which drawing the caller's view now holds: a reused frame names the
    /// drawing it presented again, and every other frame a new one.
    pub drawing: DrawingId,
}

/// One drawing of a scene, unlike any other this process made, whatever
/// renderer or render target made it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DrawingId(u64);

impl DrawingId {
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// A frame [`SceneRenderer::plan_gpu_frame`] evaluated, which
/// [`SceneRenderer::render_planned_to_gpu_target`] draws.
pub struct GpuFramePlan {
    render_target_key: u64,
    viewport: [u32; 2],
    unchanged: Option<DrawingId>,
    plan: FramePlan,
}

impl GpuFramePlan {
    /// The render target's last drawing, when drawing this plan would show
    /// exactly that again: nothing in it is damaged or animates, and
    /// everything it was drawn with is as it was. `None` draws.
    #[must_use]
    pub fn unchanged_drawing(&self) -> Option<DrawingId> {
        self.unchanged
    }
}

/// What one render target last drew, and with which settings, so its next
/// frame can be reused or damage-tracked against it whatever other targets
/// drew in between.
struct RenderTargetState {
    last_evaluated: Option<EvaluatedScene>,
    last_viewport: Option<[u32; 2]>,
    last_pixels: Option<Arc<Vec<u8>>>,
    last_pointer: Option<[f32; 2]>,
    last_color_mode: Option<ColorSpaceMode>,
    last_accessibility: Option<AccessibilityOverrides>,
    last_background: Option<ColorRgba>,
    last_output_transform: Option<OutputColorTransform>,
    last_quality: Option<QualityLevel>,
    last_scale_percent: Option<u16>,
    /// Fingerprint of the generations of the external surfaces it read.
    last_surfaces: u64,
    /// The renderer-wide content epoch it was drawn at.
    content_epoch: u64,
    /// The drawing this target's caches hold, once it has drawn.
    drawing: Option<DrawingId>,
    force_full_redraw: bool,
    last_used: u64,
}

impl RenderTargetState {
    fn new() -> Self {
        Self {
            last_evaluated: None,
            last_viewport: None,
            last_pixels: None,
            last_pointer: None,
            last_color_mode: None,
            last_accessibility: None,
            last_background: None,
            last_output_transform: None,
            last_quality: None,
            last_scale_percent: None,
            last_surfaces: 0,
            content_epoch: 0,
            drawing: None,
            force_full_redraw: true,
            last_used: 0,
        }
    }
}

/// One frame's scene evaluation and damage, before any tier draws it.
struct FramePlan {
    effective_ctx: FrameEvalContext,
    evaluated: EvaluatedScene,
    damage: Vec<RectF>,
    live: bool,
    /// Whether the target's previous frame is still valid to reuse or to
    /// damage-track against.
    previous_valid: bool,
    surfaces: u64,
}

impl FramePlan {
    fn unchanged(&self) -> bool {
        self.damage.is_empty() && !self.evaluated.has_active_animations && self.previous_valid
    }
}

enum ActiveBackend {
    Vulkan(Box<VulkanBackend>),
    Gles3(Box<Gles3Backend>),
    Cpu(CpuTargetState),
}

/// Unified tiered 2D scene renderer managing Tier 2 Vulkan, Tier 1 GLES 3.0,
/// and Tier 0 CPU backends behind one deterministic interface.
pub struct SceneRenderer {
    tier: RenderTier,
    backend: ActiveBackend,
    color_mode: ColorSpaceMode,
    quality_ladder: QualityLadder,
    accessibility: AccessibilityOverrides,
    output_transform: OutputColorTransform,
    background: ColorRgba,
    scale_percent: u16,
    atlas: TextureAtlas,
    tile_cache: TileCache,
    damage_tracker: DamageTracker,
    shader_cache: Option<Arc<DiskShaderCache>>,
    external_surfaces: BTreeMap<SurfaceId, ExternalSurfaceBuffer>,
    /// The generation of every registered external surface (CPU or GPU);
    /// a surface's frames redraw the targets that read it, and no others.
    surface_generations: BTreeMap<SurfaceId, u64>,
    /// The generation of every raster image registered through
    /// [`Self::register_raster_image`]; like a surface's, an image's new
    /// pixels redraw the targets that show it, and no others.
    image_generations: BTreeMap<ResourceId, u64>,
    next_surface_generation: u64,
    material_shaders: CustomShaderRegistry,
    resource_textures: ResourceTextureStore,
    render_target_key: u64,
    /// Idle-frame and damage state by render target key, bounded by [`MAX_RENDER_TARGETS`].
    targets: BTreeMap<u64, RenderTargetState>,
    target_tick: u64,
    /// Moves whenever something every target draws changes.
    content_epoch: u64,
    /// The render target whose pixels the Tier 0 retained surface holds.
    cpu_state_owner: Option<u64>,
}

impl SceneRenderer {
    /// Creates a [`SceneRenderer`] by walking [`RenderTier::LADDER`]
    /// (`Vulkan` -> `Gles3` -> `Cpu`), always succeeding via Tier 0 fallback.
    pub fn new(config: SceneRendererConfig) -> Self {
        for tier in RenderTier::LADDER {
            match Self::with_tier(tier, config.clone()) {
                Ok(renderer) => {
                    tracing::debug!(?tier, "initialized SceneRenderer backend");
                    return renderer;
                }
                Err(err) => {
                    tracing::info!(?tier, error = %err, "render tier unavailable, stepping down ladder");
                }
            }
        }
        Self::with_tier(RenderTier::Cpu, config).expect("CPU render tier is infallible")
    }

    /// Explicitly constructs a [`SceneRenderer`] locked to `tier` (for example,
    /// `SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default())`
    /// in deterministic tests).
    pub fn with_tier(tier: RenderTier, config: SceneRendererConfig) -> anyhow::Result<Self> {
        let cache_ref = config.shader_cache.as_deref();
        let backend = match tier {
            RenderTier::Vulkan => {
                let vk = VulkanBackend::new(config.allow_software_vulkan, cache_ref)?;
                ActiveBackend::Vulkan(Box::new(vk))
            }
            RenderTier::Gles3 => {
                let gl = Gles3Backend::new(cache_ref)?;
                ActiveBackend::Gles3(Box::new(gl))
            }
            RenderTier::Cpu => ActiveBackend::Cpu(CpuTargetState::default()),
        };

        Ok(Self::from_backend(tier, backend, config))
    }

    /// Constructs a Tier 2 Vulkan [`SceneRenderer`] bound to an externally opened
    /// shared `wgpu::Device` and `wgpu::Queue` (so the render daemon uses a single
    /// Vulkan logical device and queue across DMA-BUF import, sync, and rendering).
    pub fn with_shared_vulkan(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        config: SceneRendererConfig,
    ) -> anyhow::Result<Self> {
        let cache_ref = config.shader_cache.as_deref();
        let vk = VulkanBackend::from_shared_device(device, queue, cache_ref)?;
        Ok(Self::from_backend(
            RenderTier::Vulkan,
            ActiveBackend::Vulkan(Box::new(vk)),
            config,
        ))
    }

    fn from_backend(
        tier: RenderTier,
        mut backend: ActiveBackend,
        config: SceneRendererConfig,
    ) -> Self {
        match &mut backend {
            ActiveBackend::Vulkan(vk) => vk.set_pipeline_preparation(&config.pipeline_preparation),
            ActiveBackend::Gles3(gl) => gl.set_pipeline_preparation(&config.pipeline_preparation),
            ActiveBackend::Cpu(_) => {}
        }
        let mut renderer = Self {
            tier,
            backend,
            color_mode: config.color_mode,
            quality_ladder: QualityLadder::with_budget(
                config.initial_quality,
                config.target_frame_budget_us,
            ),
            accessibility: config.accessibility,
            output_transform: config.output_transform,
            background: config.background,
            scale_percent: config.scale_percent.max(1),
            atlas: TextureAtlas::with_config(config.atlas_page_size, config.atlas_max_bytes),
            tile_cache: TileCache::new(config.tile_cache_max_bytes),
            damage_tracker: DamageTracker::new(config.max_damage_rects),
            shader_cache: config.shader_cache,
            external_surfaces: BTreeMap::new(),
            surface_generations: BTreeMap::new(),
            image_generations: BTreeMap::new(),
            next_surface_generation: 0,
            material_shaders: CustomShaderRegistry::new(),
            resource_textures: ResourceTextureStore::new(),
            render_target_key: 0,
            targets: BTreeMap::new(),
            target_tick: 0,
            content_epoch: 0,
            cpu_state_owner: None,
        };
        renderer.set_scale_percent(config.scale_percent);
        renderer
    }

    /// Chooses which render target (for example an output's plane) the
    /// following frames belong to; the default is `0`. Every target keeps its
    /// own idle frame and damage state, and on Tier 2 its own working target,
    /// so switching between targets reuses each one's idle frame rather than
    /// redrawing it. The [`MAX_RENDER_TARGETS`] most recently drawn are kept.
    pub fn set_render_target_key(&mut self, key: u64) {
        self.render_target_key = key;
        match &mut self.backend {
            ActiveBackend::Vulkan(vk) => vk.set_render_target_key(key),
            ActiveBackend::Gles3(gl) => gl.set_render_target_key(key),
            ActiveBackend::Cpu(state) => state.ping_pong.set_target(key),
        }
    }

    #[must_use]
    pub fn render_target_key(&self) -> u64 {
        self.render_target_key
    }

    #[must_use]
    pub fn render_target_count(&self) -> usize {
        self.targets.len()
    }

    /// The pointer position render target `key`'s latest frame was
    /// evaluated with, in that target's pixels.
    #[must_use]
    pub fn last_pointer(&self, key: u64) -> Option<[f32; 2]> {
        self.targets.get(&key).and_then(|state| state.last_pointer)
    }

    /// Forces render target `key`'s next frame to redraw, leaving every
    /// other target's idle frame alone.
    pub fn invalidate_render_target(&mut self, key: u64) {
        if let Some(state) = self.targets.get_mut(&key) {
            state.force_full_redraw = true;
            state.last_pixels = None;
        }
    }

    /// Forgets everything kept for render target `key` (its idle frame, its
    /// working target and its ping-pong simulations), for a target that
    /// will not draw again.
    pub fn forget_render_target(&mut self, key: u64) {
        self.targets.remove(&key);
        if self.cpu_state_owner == Some(key) {
            self.cpu_state_owner = None;
        }
        match &mut self.backend {
            ActiveBackend::Vulkan(vk) => vk.forget_render_target(key),
            ActiveBackend::Gles3(gl) => gl.forget_render_target(key),
            ActiveBackend::Cpu(state) => {
                drop(state.ping_pong.forget_target(key));
            }
        }
    }

    /// How many textures the GPU backend has allocated (`0` on Tier 0).
    #[must_use]
    pub fn texture_allocations(&self) -> u64 {
        match &self.backend {
            ActiveBackend::Vulkan(vk) => vk.texture_allocations(),
            ActiveBackend::Gles3(gl) => gl.texture_allocations(),
            ActiveBackend::Cpu(_) => 0,
        }
    }

    /// How many working targets the Tier 2 backend keeps (`0` on other tiers).
    #[must_use]
    pub fn working_target_count(&self) -> usize {
        match &self.backend {
            ActiveBackend::Vulkan(vk) => vk.working_target_count(),
            ActiveBackend::Gles3(_) | ActiveBackend::Cpu(_) => 0,
        }
    }

    fn bump_surface_generation(&mut self, id: SurfaceId) -> u64 {
        self.next_surface_generation += 1;
        self.surface_generations
            .insert(id, self.next_surface_generation);
        self.next_surface_generation
    }

    pub fn shared_vulkan_device(&self) -> Option<&Arc<wgpu::Device>> {
        match &self.backend {
            ActiveBackend::Vulkan(vk) => Some(vk.device()),
            ActiveBackend::Gles3(_) | ActiveBackend::Cpu(_) => None,
        }
    }

    /// Returns wgpu's Vulkan shader-compilation facts when Tier 2 opened its own adapter; returns
    /// `None` on a shared device (known to the device's owner) or non-Vulkan tiers.
    pub fn vulkan_shader_facts(
        &self,
    ) -> Option<crate::theme_bundle::preparation::VulkanShaderFacts> {
        match &self.backend {
            ActiveBackend::Vulkan(vk) => vk.shader_facts(),
            ActiveBackend::Gles3(_) | ActiveBackend::Cpu(_) => None,
        }
    }

    pub fn shared_vulkan_queue(&self) -> Option<&Arc<wgpu::Queue>> {
        match &self.backend {
            ActiveBackend::Vulkan(vk) => Some(vk.queue()),
            ActiveBackend::Gles3(_) | ActiveBackend::Cpu(_) => None,
        }
    }

    pub fn active_tier(&self) -> RenderTier {
        self.tier
    }

    pub fn color_mode(&self) -> ColorSpaceMode {
        self.color_mode
    }

    /// Switches composition color space mode; each render target redraws
    /// when it next draws in a mode other than its last frame's.
    pub fn set_color_mode(&mut self, mode: ColorSpaceMode) {
        if self.color_mode != mode {
            self.color_mode = mode;
            self.tile_cache.clear();
        }
    }

    pub fn background(&self) -> ColorRgba {
        self.background
    }

    /// Updates the clear background color; each render target redraws when
    /// it next draws on a background other than its last frame's.
    pub fn set_background(&mut self, background: ColorRgba) {
        self.background = background;
    }

    pub fn quality_ladder(&self) -> &QualityLadder {
        &self.quality_ladder
    }

    /// Mutable access to the quality ladder; each render target redraws when
    /// it next draws at a quality level other than its last frame's.
    pub fn quality_ladder_mut(&mut self) -> &mut QualityLadder {
        &mut self.quality_ladder
    }

    /// Sets the quality level for callers maintaining a per-display ladder (e.g. the render
    /// daemon); each render target redraws when it next draws at a level other than its last
    /// frame's.
    pub fn set_quality_level(&mut self, level: QualityLevel) {
        if self.quality_ladder.level() != level {
            self.quality_ladder.set_level(level);
        }
    }

    pub fn record_frame_duration_us(&mut self, duration_us: u64) -> QualityLevel {
        self.quality_ladder.record_frame_us(duration_us)
    }

    /// The logical-to-physical scale, in percent, the current render target
    /// rasterizes vectors and picture tiles at.
    #[must_use]
    pub fn scale_percent(&self) -> u16 {
        self.scale_percent
    }

    /// Sets the scale the following frames rasterize vectors and picture
    /// tiles at: each output draws at its own, and a render
    /// target redraws when it next draws at a scale other than its last frame's.
    pub fn set_scale_percent(&mut self, scale_percent: u16) {
        self.scale_percent = scale_percent.max(1);
        match &mut self.backend {
            ActiveBackend::Vulkan(vk) => vk.set_scale_percent(self.scale_percent),
            ActiveBackend::Gles3(gl) => gl.set_scale_percent(self.scale_percent),
            ActiveBackend::Cpu(_) => {}
        }
    }

    pub fn accessibility(&self) -> AccessibilityOverrides {
        self.accessibility
    }

    /// Updates accessibility overrides; each render target redraws when it
    /// next draws under overrides other than its last frame's.
    pub fn set_accessibility(&mut self, overrides: AccessibilityOverrides) {
        self.accessibility = overrides;
    }

    pub fn output_transform(&self) -> &OutputColorTransform {
        &self.output_transform
    }

    /// Updates the output color transform; each render target redraws when
    /// it next draws through a transform other than its last frame's.
    pub fn set_output_transform(&mut self, transform: OutputColorTransform) {
        if self.output_transform != transform {
            self.output_transform = transform;
        }
    }

    /// Shared glyph/vector/image shelf atlas.
    pub fn atlas(&self) -> &TextureAtlas {
        &self.atlas
    }

    pub fn atlas_mut(&mut self) -> &mut TextureAtlas {
        self.content_epoch += 1;
        &mut self.atlas
    }

    /// Registers/replaces RGBA8 image `id` (premultiplied composites exact source-over; straight
    /// matches `TextureAtlas::insert_image`).
    /// Pinned under a dedicated raster budget (never evicted by glyphs/vectors); exceeding it fails
    /// and leaves `id` unregistered, redrawing only targets showing `id`.
    pub fn register_raster_image(
        &mut self,
        id: ResourceId,
        width: u32,
        height: u32,
        rgba: &[u8],
        premultiplied: bool,
    ) -> anyhow::Result<()> {
        let evictions = self.atlas.evictions();
        let replaced = self.atlas.peek_image(id).is_some();
        let inserted = if premultiplied {
            self.atlas
                .insert_image_premultiplied(id, width, height, rgba)
        } else {
            self.atlas.insert_image(id, width, height, rgba)
        };
        // Refused replacement already dropped previous pixels, so cached tiles must be cleared.
        if inserted.is_ok() || replaced {
            self.tile_cache.clear();
        }
        if self.atlas.evictions() != evictions {
            self.content_epoch += 1;
        }
        match inserted {
            Ok(_) => {
                self.next_surface_generation += 1;
                self.image_generations
                    .insert(id, self.next_surface_generation);
                Ok(())
            }
            Err(err) => {
                // A failed replacement left the image unregistered.
                self.image_generations.remove(&id);
                Err(err)
            }
        }
    }

    /// Removes raster image `id`, returning whether it was registered; the
    /// targets showing it redraw without it.
    pub fn remove_image(&mut self, id: ResourceId) -> bool {
        let removed = self.atlas.remove_image(id);
        let tracked = self.image_generations.remove(&id).is_some();
        if removed || tracked {
            self.tile_cache.clear();
        }
        if removed && !tracked {
            // An image registered through `atlas_mut` carries no generation
            // for the targets to notice its removal by.
            self.content_epoch += 1;
        }
        removed
    }

    pub fn tile_cache(&self) -> &TileCache {
        &self.tile_cache
    }

    pub fn tile_cache_mut(&mut self) -> &mut TileCache {
        &mut self.tile_cache
    }

    pub fn shader_cache(&self) -> Option<&Arc<DiskShaderCache>> {
        self.shader_cache.as_ref()
    }

    pub fn register_external_surface(
        &mut self,
        id: SurfaceId,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        alpha: SurfaceAlpha,
    ) -> anyhow::Result<()> {
        self.register_external_surface_shared(id, width, height, Arc::new(rgba), alpha)
    }

    pub fn register_external_surface_shared(
        &mut self,
        id: SurfaceId,
        width: u32,
        height: u32,
        rgba: Arc<Vec<u8>>,
        alpha: SurfaceAlpha,
    ) -> anyhow::Result<()> {
        ensure!(
            width > 0 && height > 0,
            "external surface dimensions must be positive"
        );
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| anyhow::anyhow!("external surface byte size overflow"))?;
        ensure!(
            rgba.len() == expected,
            "external surface buffer length {} does not match {}x{}x4 ({expected})",
            rgba.len(),
            width,
            height
        );
        if let ActiveBackend::Vulkan(vk) = &mut self.backend {
            vk.unregister_external_gpu_texture(id);
        }
        let generation = self.bump_surface_generation(id);
        self.external_surfaces.insert(
            id,
            ExternalSurfaceBuffer {
                width,
                height,
                rgba,
                alpha,
                generation,
            },
        );
        Ok(())
    }

    /// Registers or replaces an external GPU-resident texture (such as an imported
    /// Wayland client DMA-BUF on the shared Vulkan device) for zero-copy sampling
    /// under `surface_id`, its texels carrying alpha as `alpha` says. Removes
    /// any stale CPU buffer for `surface_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn register_external_gpu_texture(
        &mut self,
        surface_id: SurfaceId,
        texture: Arc<wgpu::Texture>,
        view: Arc<wgpu::TextureView>,
        width: u32,
        height: u32,
        y_inverted: bool,
        alpha: SurfaceAlpha,
    ) {
        self.external_surfaces.remove(&surface_id);
        if width == 0 || height == 0 {
            if let ActiveBackend::Vulkan(vk) = &mut self.backend {
                vk.unregister_external_gpu_texture(surface_id);
            }
            self.surface_generations.remove(&surface_id);
            return;
        }
        if let ActiveBackend::Vulkan(vk) = &mut self.backend {
            vk.register_external_gpu_texture(
                surface_id,
                ExternalGpuTexture {
                    texture,
                    view,
                    width,
                    height,
                    y_inverted,
                    alpha,
                },
            );
        }
        self.bump_surface_generation(surface_id);
    }

    /// Changes how external surface `id`'s texels are read to carry alpha
    /// (for a client buffer whose colour description names its alpha), its
    /// pixels unchanged; the targets showing it redraw when that changed.
    pub fn set_external_surface_alpha(&mut self, id: SurfaceId, alpha: SurfaceAlpha) {
        let mut changed = false;
        if let Some(buffer) = self.external_surfaces.get_mut(&id) {
            changed |= buffer.alpha != alpha;
            buffer.alpha = alpha;
        }
        if let ActiveBackend::Vulkan(vk) = &mut self.backend {
            changed |= vk.set_external_gpu_texture_alpha(id, alpha);
        }
        if changed {
            self.bump_surface_generation(id);
        }
    }

    #[must_use]
    pub fn external_surface_alpha(&self, id: SurfaceId) -> Option<SurfaceAlpha> {
        if let Some(buffer) = self.external_surfaces.get(&id) {
            return Some(buffer.alpha);
        }
        match &self.backend {
            ActiveBackend::Vulkan(vk) => vk.external_gpu_texture(id).map(|t| t.alpha),
            ActiveBackend::Gles3(_) | ActiveBackend::Cpu(_) => None,
        }
    }

    pub fn has_external_gpu_texture(&self, id: SurfaceId) -> bool {
        match &self.backend {
            ActiveBackend::Vulkan(vk) => vk.external_gpu_texture(id).is_some(),
            ActiveBackend::Gles3(_) | ActiveBackend::Cpu(_) => false,
        }
    }

    pub fn unregister_external_surface(&mut self, id: SurfaceId) {
        let mut removed = self.external_surfaces.remove(&id).is_some();
        if let ActiveBackend::Vulkan(vk) = &mut self.backend {
            removed |= vk.unregister_external_gpu_texture(id);
        }
        if removed {
            self.surface_generations.remove(&id);
        }
    }

    /// Validates `wgsl_source` under `policy` and `MATERIAL_PASS_PRELUDE_WGSL` before any tier
    /// builds a pipeline, registering it for `MaterialPass`.
    /// Refuses built-in `seeddesk:*` IDs so built-in effects keep their own path.
    pub fn register_material_shader(
        &mut self,
        shader_id: ShaderId,
        wgsl_source: &str,
        policy: ShaderPolicy,
    ) -> anyhow::Result<CompiledShader> {
        let compiled = self
            .material_shaders
            .register(shader_id, wgsl_source, &policy)?;
        self.prepare_material_pipeline(shader_id);
        self.invalidate_frame();
        Ok(compiled)
    }

    fn prepare_material_pipeline(&mut self, shader_id: ShaderId) {
        let Some(shader) = self.material_shaders.get(shader_id) else {
            return;
        };
        match &mut self.backend {
            ActiveBackend::Vulkan(vk) => vk.prepare_material_pipeline(shader),
            ActiveBackend::Gles3(gl) => gl.prepare_material_program(shader),
            ActiveBackend::Cpu(_) => {}
        }
    }

    #[must_use]
    pub fn pipelines_pending(&self) -> bool {
        match &self.backend {
            ActiveBackend::Vulkan(vk) => vk.pipelines_pending(),
            ActiveBackend::Gles3(gl) => gl.programs_pending(),
            ActiveBackend::Cpu(_) => false,
        }
    }

    /// Waits until the GPU tier finished every pipeline requested so far.
    /// For tests and offline rendering: a drawing thread never waits, it
    /// draws without a pipeline until it is ready.
    pub fn wait_for_pipelines(&mut self) {
        match &mut self.backend {
            ActiveBackend::Vulkan(vk) => vk.wait_for_pipelines(),
            ActiveBackend::Gles3(gl) => gl.wait_for_programs(),
            ActiveBackend::Cpu(_) => {}
        }
    }

    /// Calls `waker` on the pipeline-build thread once per omitted pipeline when ready so the frame
    /// redraws and clears `RenderedFrame::waits_for_pipelines`.
    /// Tiers without background pipeline builds never call it.
    pub fn set_pipeline_waker(&mut self, waker: Option<PipelineWaker>) {
        match &mut self.backend {
            ActiveBackend::Vulkan(vk) => vk.set_pipeline_waker(waker),
            ActiveBackend::Gles3(gl) => gl.set_program_waker(waker),
            ActiveBackend::Cpu(_) => {}
        }
    }

    /// Whether a frame that left out a pipeline is woken for when it is
    /// ready ([`Self::set_pipeline_waker`]) rather than kept animating.
    #[must_use]
    pub fn wakes_for_pipelines(&self) -> bool {
        match &self.backend {
            ActiveBackend::Vulkan(vk) => vk.wakes_for_pipelines(),
            ActiveBackend::Gles3(gl) => gl.wakes_for_programs(),
            ActiveBackend::Cpu(_) => false,
        }
    }

    /// Replaces window effects/bends (built-in, custom, or combined) whose pipelines are building,
    /// missing, unregistered, over-budget, or accessibility-suppressed with the strongest still-valid
    /// representation (`Deform` alone, `WindowEffect` alone, or `plain_window_stand_in`) so a client
    /// window can never vanish on any render tier.
    /// Returns `(Some(scene), building, frame_overrides)` where `frame_overrides` lists any
    /// degraded `WindowEffect`-only `(surface_id, local_window_frame)` entries.
    fn stand_in_unready_windows(
        &mut self,
        evaluated: &EvaluatedScene,
        budget: crate::quality::QualityBudget,
        frames: &BTreeMap<u64, RectF>,
        morph_reach: &BTreeMap<u64, [f32; 2]>,
    ) -> (Option<EvaluatedScene>, bool, Vec<(u64, RectF)>) {
        let color_mode = self.color_mode;
        let overrides = self.accessibility;
        let mut stood_in: Option<EvaluatedScene> = None;
        let mut building = false;
        let mut frame_overrides: Vec<(u64, RectF)> = Vec::new();
        let apply_plain = |target: &mut EvaluatedNode, plain: NodeKind| {
            if let NodeKind::ExternalSurface {
                bounds, surface_id, ..
            } = &plain
            {
                target.clip = crate::effects::morph_stand_in_clip(
                    target.clip,
                    *bounds,
                    target.world_transform,
                    *surface_id,
                    morph_reach,
                );
                target.world_bounds = target.world_transform.transform_rect_aabb(*bounds);
            }
            target.kind = plain;
            target.surface_effect = None;
        };
        for (index, node) in evaluated.nodes.iter().enumerate() {
            if let Some(effect) = node.surface_effect.as_deref() {
                if matches!(
                    crate::effects::builtin_of(&node.kind),
                    Some((crate::effects::BuiltinEffect::Deform, _))
                ) {
                    let deform_allowed =
                        crate::effects::gate(crate::effects::BuiltinEffect::Deform, overrides)
                            == crate::effects::Gate::Run;
                    let deform_readiness = if deform_allowed {
                        match &mut self.backend {
                            ActiveBackend::Vulkan(vk) => vk.effect_readiness(
                                crate::effects::BuiltinEffect::Deform,
                                color_mode,
                            ),
                            ActiveBackend::Gles3(gl) => {
                                gl.effect_readiness(crate::effects::BuiltinEffect::Deform)
                            }
                            ActiveBackend::Cpu(_) => PipelineReadiness::Ready,
                        }
                    } else {
                        PipelineReadiness::Unavailable
                    };
                    let deform_active =
                        deform_allowed && deform_readiness == PipelineReadiness::Ready;
                    building |= deform_allowed && deform_readiness == PipelineReadiness::Building;

                    let effect_shader = pass3d::combined_effect_shader(
                        effect,
                        &self.material_shaders,
                        budget,
                        overrides,
                    );
                    let effect_readiness = match effect_shader {
                        None => PipelineReadiness::Unavailable,
                        Some(shader) => match &mut self.backend {
                            ActiveBackend::Vulkan(vk) => {
                                vk.material_readiness(shader, PingPongFormat::Rgba8)
                            }
                            ActiveBackend::Gles3(gl) => {
                                gl.material_readiness(shader, PingPongFormat::Rgba8)
                            }
                            ActiveBackend::Cpu(_) => PipelineReadiness::Ready,
                        },
                    };
                    let effect_active = effect_readiness == PipelineReadiness::Ready;
                    building |= effect_readiness == PipelineReadiness::Building;

                    match (deform_active, effect_active) {
                        (true, true) => continue,
                        (true, false) => {
                            let target = stood_in.get_or_insert_with(|| evaluated.clone());
                            target.nodes[index].surface_effect = None;
                            if let Some(deform_only) =
                                crate::effects::deform::deform_only_stand_in(&node.kind, effect)
                            {
                                if let NodeKind::Mesh3D { material, .. } = &deform_only {
                                    if let Some(surface_id) =
                                        crate::effects::deform::surface_of(material)
                                    {
                                        target.nodes[index].clip =
                                            crate::effects::morph_stand_in_clip(
                                                node.clip,
                                                effect.window_bounds,
                                                node.world_transform,
                                                surface_id,
                                                morph_reach,
                                            );
                                    }
                                }
                                target.nodes[index].kind = deform_only;
                            } else if let Some(plain) =
                                crate::effects::plain_window_stand_in_for_node(node, frames)
                            {
                                apply_plain(&mut target.nodes[index], plain);
                            }
                        }
                        (false, true) => {
                            let target = stood_in.get_or_insert_with(|| evaluated.clone());
                            target.nodes[index].surface_effect = None;
                            if let Some((pass_kind, new_world, sid, local_frame)) =
                                crate::effects::window_effect_only_stand_in(
                                    &node.kind,
                                    effect,
                                    node.world_transform,
                                )
                            {
                                target.nodes[index].kind = pass_kind;
                                target.nodes[index].world_transform = new_world;
                                frame_overrides.push((sid.0, local_frame));
                            } else if let Some(plain) =
                                crate::effects::plain_window_stand_in_for_node(node, frames)
                            {
                                apply_plain(&mut target.nodes[index], plain);
                            }
                        }
                        (false, false) => {
                            if let Some(plain) =
                                crate::effects::plain_window_stand_in_for_node(node, frames)
                            {
                                let target = stood_in.get_or_insert_with(|| evaluated.clone());
                                apply_plain(&mut target.nodes[index], plain);
                            }
                        }
                    }
                    continue;
                }
            }
            if let Some((effect, _)) = crate::effects::builtin_of(&node.kind) {
                if effect.family() != crate::effects::EffectFamily::Deform {
                    continue;
                }
                let readiness = match &mut self.backend {
                    ActiveBackend::Vulkan(vk) => vk.effect_readiness(effect, color_mode),
                    ActiveBackend::Gles3(gl) => gl.effect_readiness(effect),
                    ActiveBackend::Cpu(_) => PipelineReadiness::Ready,
                };
                if readiness == PipelineReadiness::Ready {
                    continue;
                }
                building |= readiness == PipelineReadiness::Building;
                if let Some(plain) = crate::effects::plain_window_stand_in(&node.kind, frames) {
                    let target = stood_in.get_or_insert_with(|| evaluated.clone());
                    apply_plain(&mut target.nodes[index], plain);
                }
                continue;
            }
            if !crate::effects::is_custom_window_effect(&node.kind) {
                continue;
            }
            let shader = pass3d::custom_pass_shader(&node.kind, &self.material_shaders, budget);
            let suppressed = overrides.screen_effects_off
                || overrides.high_contrast
                || (overrides.reduce_motion && !shader.is_some_and(|s| s.kept_under_reduce_motion));
            let shader = (!suppressed).then_some(shader).flatten();
            let readiness = match shader {
                None => PipelineReadiness::Unavailable,
                Some(shader) => {
                    let format = match &node.kind {
                        NodeKind::MaterialPass {
                            ping_pong_id: Some(id),
                            ..
                        } => self.material_shaders.ping_pong_format(*id),
                        _ => PingPongFormat::Rgba8,
                    };
                    match &mut self.backend {
                        ActiveBackend::Vulkan(vk) => vk.material_readiness(shader, format),
                        ActiveBackend::Gles3(gl) => gl.material_readiness(shader, format),
                        ActiveBackend::Cpu(_) => PipelineReadiness::Ready,
                    }
                }
            };
            if readiness == PipelineReadiness::Ready {
                continue;
            }
            building |= readiness == PipelineReadiness::Building;
            if let Some(plain) = crate::effects::plain_window_stand_in(&node.kind, frames) {
                let target = stood_in.get_or_insert_with(|| evaluated.clone());
                apply_plain(&mut target.nodes[index], plain);
            }
        }
        (stood_in, building, frame_overrides)
    }

    #[cfg(test)]
    pub(crate) fn gles3_backend(&self) -> Option<&Gles3Backend> {
        match &self.backend {
            ActiveBackend::Gles3(gl) => Some(gl),
            _ => None,
        }
    }

    fn frame_missed_pipelines(&self) -> bool {
        match &self.backend {
            ActiveBackend::Vulkan(vk) => vk.frame_missed_pipelines(),
            ActiveBackend::Gles3(gl) => gl.frame_missed_programs(),
            ActiveBackend::Cpu(_) => false,
        }
    }

    /// Registers an externally verified (`VerifiedMaterialShader::verify`) shader without compiling
    /// so it goes live on the drawing thread within a refresh.
    /// Refuses built-in `seeddesk:*` IDs.
    pub fn register_verified_material_shader(
        &mut self,
        shader_id: ShaderId,
        verified: &crate::pass3d::pingpong::VerifiedMaterialShader,
    ) -> anyhow::Result<()> {
        self.material_shaders
            .register_verified(shader_id, verified)?;
        self.prepare_material_pipeline(shader_id);
        self.invalidate_frame();
        Ok(())
    }

    /// Marks whether a registered custom shader belongs to `BundleMaterialRole::WindowEffect`.
    /// Only `WindowEffect` shaders keep slot 0 (`MaterialInput::Surface`) under `screen_blind`.
    pub fn set_material_window_effect_role(&mut self, shader_id: ShaderId, is_window_effect: bool) {
        if self
            .material_shaders
            .set_window_effect_role(shader_id, is_window_effect)
        {
            self.invalidate_frame();
        }
    }

    /// Marks whether a registered custom shader belongs to `BundleMaterialRole::LivingBackground`
    /// and whether its clock runs only while raining.
    pub fn set_material_living_background_role(
        &mut self,
        shader_id: ShaderId,
        is_living_background: bool,
        clock_requires_rain: bool,
    ) {
        if self.material_shaders.set_living_background_role(
            shader_id,
            is_living_background,
            clock_requires_rain,
        ) {
            self.invalidate_frame();
        }
    }

    /// Marks whether a registered custom shader belongs to `BundleMaterialRole::ScreenPost`.
    pub fn set_material_screen_post_role(&mut self, shader_id: ShaderId, is_screen_post: bool) {
        if self
            .material_shaders
            .set_screen_post_role(shader_id, is_screen_post)
        {
            self.invalidate_frame();
        }
    }

    /// Marks whether a registered custom shader is permitted to advance with the clock.
    pub fn set_material_clock_allowed(&mut self, shader_id: ShaderId, clock_allowed: bool) {
        if self
            .material_shaders
            .set_clock_allowed(shader_id, clock_allowed)
        {
            self.invalidate_frame();
        }
    }

    /// Marks whether a registered custom shader remains active (held still) under `reduce_motion`.
    pub fn set_material_kept_under_reduce_motion(
        &mut self,
        shader_id: ShaderId,
        kept_under_reduce_motion: bool,
    ) {
        if self
            .material_shaders
            .set_kept_under_reduce_motion(shader_id, kept_under_reduce_motion)
        {
            self.invalidate_frame();
        }
    }

    /// Updates live material environment (`day` `0..1`, `rain`, and whether `ScreenPost` passes
    /// are held still on battery).
    pub fn set_material_environment(&mut self, day: f32, rain: bool, screen_post_still: bool) {
        if self
            .material_shaders
            .set_material_environment(day, rain, screen_post_still)
        {
            self.invalidate_frame();
        }
    }

    fn sync_material_environment_from_tree(&mut self, tree: &SceneTree) {
        if let Some((day, rain, screen_post_still)) = pass3d::material_environment_from_tree(tree) {
            self.set_material_environment(day, rain, screen_post_still);
        }
    }

    /// Toggles `mp.env.z = 1.0` for readability probes evaluating living-background ground alone.
    pub(crate) fn set_material_ground_only(&mut self, ground_only: bool) {
        if self.material_shaders.set_ground_only(ground_only) {
            self.invalidate_frame();
        }
    }

    /// Sets `screen_blind` (no inputs) and `pointer_blind` (no pointer) marks, clearing all
    /// unmarked shaders (`CustomShaderRegistry::set_input_limits`).
    /// Rebuilds no pipelines (safe per-frame); any mark change forces the next frame to redraw
    /// instead of reusing its idle frame.
    pub fn set_material_input_limits(
        &mut self,
        screen_blind: &std::collections::BTreeSet<ShaderId>,
        pointer_blind: &std::collections::BTreeSet<ShaderId>,
    ) {
        if self
            .material_shaders
            .set_input_limits(screen_blind, pointer_blind)
        {
            self.invalidate_frame();
        }
    }

    /// Removes a custom material shader; passes naming it draw nothing.
    pub fn unregister_material_shader(&mut self, shader_id: ShaderId) {
        if self.material_shaders.unregister(shader_id) {
            self.invalidate_frame();
        }
    }

    /// Sets (or clears) a hand-written Tier 0 stand-in for a registered custom
    /// material shader: one straight encoded sRGB colour per pixel. Without
    /// one, the CPU tier runs the shader itself ([`crate::wgsl::cpu_eval`]).
    pub fn set_material_shader_cpu_hook(
        &mut self,
        shader_id: ShaderId,
        hook: Option<MaterialCpuHook>,
    ) -> anyhow::Result<()> {
        self.material_shaders.set_cpu_hook(shader_id, hook)?;
        self.invalidate_frame();
        Ok(())
    }

    pub fn material_shaders(&self) -> &CustomShaderRegistry {
        &self.material_shaders
    }

    /// Registers or replaces a bounded RGBA8 texture that meshes
    /// (`albedo_texture`, `normal_texture`) and material passes
    /// (`MaterialInput::Resource`) bind on every tier.
    pub fn register_resource_texture(
        &mut self,
        resource_id: ResourceId,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> anyhow::Result<()> {
        self.resource_textures
            .insert(resource_id, width, height, rgba)?;
        self.invalidate_frame();
        Ok(())
    }

    /// Registers or replaces a custom particle sprite RGBA8 template texture in the dedicated
    /// non-starvable particle-sprite pool (`MAX_PARTICLE_SPRITE_RESOURCE_TEXTURES`), isolated from
    /// general theme/mesh resource texture capacity.
    pub fn register_particle_sprite_texture(
        &mut self,
        resource_id: ResourceId,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> anyhow::Result<()> {
        self.resource_textures
            .insert_particle_sprite(resource_id, width, height, rgba)?;
        self.invalidate_frame();
        Ok(())
    }

    /// Registers or replaces a data texture: `width` × `height` texels of four
    /// floats, at most [`crate::pass3d::MAX_DATA_TEXTURE_BYTES`] of them. A
    /// material pass that binds it (`MaterialInput::Resource`) loads the very
    /// values given on every tier, but for those not finite, which read 0.
    pub fn register_data_texture(
        &mut self,
        resource_id: ResourceId,
        width: u32,
        height: u32,
        texels: &[[f32; 4]],
    ) -> anyhow::Result<()> {
        self.resource_textures
            .insert_data(resource_id, width, height, texels)?;
        self.invalidate_frame();
        Ok(())
    }

    /// Synchronizes all world-module data texture slots into [`ResourceTextureStore`], uploading
    /// only slots whose [`crate::sandbox::DynamicTextureData::revision`] strictly advanced and
    /// unregistering cleared slots. Monotonic revision tracking prevents alternating re-uploads
    /// or spurious `invalidate_frame()` calls across multi-output snapshots. Returns `true` when
    /// any slot changed.
    pub fn sync_world_data_textures(
        &mut self,
        slots: &crate::sandbox::DataTextureSlots,
        uploaded_revisions: &mut [Option<u64>; crate::sandbox::MAX_DATA_TEXTURE_SLOTS],
    ) -> anyhow::Result<bool> {
        let mut changed = false;
        for (slot_idx, maybe_data) in slots.iter().enumerate() {
            let id = crate::sandbox::world_data_texture_resource_id(slot_idx as u32)
                .expect("slot index bounded by MAX_DATA_TEXTURE_SLOTS");
            match maybe_data {
                Some(data) => {
                    let should_upload =
                        uploaded_revisions[slot_idx].is_none_or(|prev| data.revision > prev);
                    if should_upload {
                        self.resource_textures.insert_world_data(
                            id,
                            data.width,
                            data.height,
                            &data.texels,
                        )?;
                        uploaded_revisions[slot_idx] = Some(data.revision);
                        changed = true;
                    }
                }
                None => {
                    let removed = self.resource_textures.remove(id);
                    if uploaded_revisions[slot_idx].take().is_some() || removed {
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.invalidate_frame();
        }
        Ok(changed)
    }

    /// Unregisters every world-module dynamic data texture slot and resets `uploaded_revisions`.
    /// Returns `true` when any slot was removed.
    pub fn clear_world_data_textures(
        &mut self,
        uploaded_revisions: &mut [Option<u64>; crate::sandbox::MAX_DATA_TEXTURE_SLOTS],
    ) -> bool {
        let mut changed = false;
        for (slot_idx, rev) in uploaded_revisions.iter_mut().enumerate() {
            let id = crate::sandbox::world_data_texture_resource_id(slot_idx as u32)
                .expect("slot index bounded by MAX_DATA_TEXTURE_SLOTS");
            let removed = self.resource_textures.remove(id);
            if rev.take().is_some() || removed {
                changed = true;
            }
        }
        if changed {
            self.invalidate_frame();
        }
        changed
    }

    /// Puts back a texture [`Self::resource_textures`] held, picture or data.
    pub(crate) fn restore_resource_texture(
        &mut self,
        resource_id: ResourceId,
        texture: crate::pass3d::ResourceTexture,
    ) -> anyhow::Result<()> {
        self.resource_textures.restore(resource_id, texture)?;
        self.invalidate_frame();
        Ok(())
    }

    pub fn unregister_resource_texture(&mut self, resource_id: ResourceId) {
        if self.resource_textures.remove(resource_id) {
            self.invalidate_frame();
        }
    }

    pub fn resource_textures(&self) -> &ResourceTextureStore {
        &self.resource_textures
    }

    /// Chooses how ping-pong simulation `id` holds its state on every render
    /// target; `Rgba8` unless set. A change starts the simulation over. A
    /// Tier 1 context that cannot draw into float textures uses half floats
    /// for them, and without those either leaves the pass out.
    ///
    /// What a pass writes in `Rgba8` is also shown; state in floats is no
    /// picture and is never shown, only read by the passes that show it.
    pub fn set_ping_pong_format(&mut self, id: PingPongId, format: PingPongFormat) {
        if self.material_shaders.set_ping_pong_format(id, format) {
            self.reset_ping_pong(id);
            self.invalidate_frame();
        }
    }

    /// Chooses the size of ping-pong simulation `id`'s targets as a fraction of the display each
    /// way, held to `0.05..=1.0`; full size unless set. The quality budget's scale applies on top.
    /// A change starts the simulation over.
    pub fn set_ping_pong_scale(&mut self, id: PingPongId, scale: f32) {
        if self.material_shaders.set_ping_pong_scale(id, scale) {
            self.reset_ping_pong(id);
            self.invalidate_frame();
        }
    }

    pub fn ping_pong_format(&self, id: PingPongId) -> PingPongFormat {
        self.material_shaders.ping_pong_format(id)
    }

    pub fn ping_pong_scale(&self, id: PingPongId) -> f32 {
        self.material_shaders.ping_pong_scale(id)
    }

    /// Drops ping-pong simulation `id` on every render target; its next
    /// pass starts from transparent.
    pub fn reset_ping_pong(&mut self, id: PingPongId) {
        let removed = match &mut self.backend {
            ActiveBackend::Vulkan(vk) => vk.reset_ping_pong(id),
            ActiveBackend::Gles3(gl) => gl.reset_ping_pong(id),
            ActiveBackend::Cpu(state) => !state.ping_pong.remove(id).is_empty(),
        };
        if removed {
            self.invalidate_frame();
        }
    }

    pub fn clear_ping_pong_targets(&mut self) {
        match &mut self.backend {
            ActiveBackend::Vulkan(vk) => vk.clear_ping_pong_targets(),
            ActiveBackend::Gles3(gl) => gl.clear_ping_pong_targets(),
            ActiveBackend::Cpu(state) => drop(state.ping_pong.drain()),
        }
        self.invalidate_frame();
    }

    /// How many passes have written the current render target's ping-pong
    /// simulation `id`, if it exists.
    pub fn ping_pong_iterations(&self, id: PingPongId) -> Option<u64> {
        match &self.backend {
            ActiveBackend::Vulkan(vk) => vk.ping_pong_iterations(id),
            ActiveBackend::Gles3(gl) => gl.ping_pong_iterations(id),
            ActiveBackend::Cpu(state) => state.ping_pong.peek(id).map(|e| e.iterations),
        }
    }

    /// How many ping-pong simulations the active tier holds, over every
    /// render target.
    pub fn ping_pong_target_count(&self) -> usize {
        match &self.backend {
            ActiveBackend::Vulkan(vk) => vk.ping_pong_target_count(),
            ActiveBackend::Gles3(gl) => gl.ping_pong_target_count(),
            ActiveBackend::Cpu(state) => state.ping_pong.len(),
        }
    }

    /// Forces the next frame of every render target to redraw rather than
    /// reuse its cached idle frame; [`Self::invalidate_render_target`] forces
    /// only one.
    pub fn invalidate_frame(&mut self) {
        self.content_epoch += 1;
        for state in self.targets.values_mut() {
            state.last_pixels = None;
        }
    }

    /// Verifies RGBA16F linear storage and premultiplied blending accuracy
    /// within [`crate::color::FP16_LINEAR_TOLERANCE`] (`0.004`) on the active backend.
    pub fn verify_fp16_linear_support(&mut self) -> anyhow::Result<bool> {
        match &mut self.backend {
            ActiveBackend::Vulkan(vk) => vk.verify_fp16_linear_support(),
            ActiveBackend::Gles3(_) => Ok(false),
            ActiveBackend::Cpu(_) => Ok(true),
        }
    }

    /// Evaluates `tree` at `ctx`, tracks minimal damage via `DamageTracker` (skipping redraw when
    /// idle), and renders RGBA8 `RenderedFrame` with content-free `FramePassTimings`.
    /// Copies pixels out of the idle-frame cache; use `Self::render_scene_shared` for zero-copy
    /// reads.
    pub fn render_scene(
        &mut self,
        tree: &SceneTree,
        ctx: &FrameEvalContext,
        viewport: [u32; 2],
    ) -> anyhow::Result<RenderedFrame> {
        self.render_scene_shared(tree, ctx, viewport)
            .map(RenderedFrame::from)
    }

    /// [`Self::render_scene`] for the current render target, returning pixels
    /// shared with that target's idle-frame cache: neither a drawn nor a
    /// reused frame copies them.
    pub fn render_scene_shared(
        &mut self,
        tree: &SceneTree,
        ctx: &FrameEvalContext,
        viewport: [u32; 2],
    ) -> anyhow::Result<SharedRenderedFrame> {
        let [width, height] = viewport;
        ensure!(
            width > 0 && height > 0,
            "viewport dimensions must be positive"
        );
        let mut state = self.take_target();
        let result = self.render_shared_into(&mut state, tree, ctx, viewport);
        self.put_target(state);
        result
    }

    fn render_shared_into(
        &mut self,
        state: &mut RenderTargetState,
        tree: &SceneTree,
        ctx: &FrameEvalContext,
        viewport: [u32; 2],
    ) -> anyhow::Result<SharedRenderedFrame> {
        let [width, height] = viewport;
        self.sync_material_environment_from_tree(tree);
        let plan = self.plan_frame(state, tree, ctx, viewport);
        let viewport_rect = RectF::new(0.0, 0.0, width as f32, height as f32);

        if plan.unchanged() {
            if let Some(cached_pixels) = &state.last_pixels {
                return Ok(SharedRenderedFrame {
                    width,
                    height,
                    pixels: Arc::clone(cached_pixels),
                    tier: self.tier,
                    color_mode: self.color_mode,
                    damage: plan.damage,
                    reused_idle_frame: true,
                    has_active_animations: false,
                    waits_for_pipelines: false,
                    quality_level: self.quality_ladder.level(),
                    timings: FramePassTimings::default(),
                });
            }
        }

        let FramePlan {
            mut effective_ctx,
            evaluated,
            damage,
            live,
            ..
        } = plan;
        let budget = self.quality_ladder.effective_budget(self.accessibility);
        // Tier 0 retains only the last target's pixels, so switching targets invalidates damage.
        let cpu_holds_target = self.cpu_state_owner == Some(self.render_target_key);
        let effective_damage = if damage.is_empty()
            || (matches!(self.backend, ActiveBackend::Cpu(_)) && !cpu_holds_target)
        {
            vec![viewport_rect]
        } else {
            damage.clone()
        };

        let (stood_in, stand_in_building, frame_overrides) = self.stand_in_unready_windows(
            &evaluated,
            budget,
            &effective_ctx.transition_frames,
            &effective_ctx.transition_morph_reach,
        );
        for (sid, local_frame) in frame_overrides {
            effective_ctx.transition_frames.insert(sid, local_frame);
        }
        let drawn = stood_in.as_ref().unwrap_or(&evaluated);
        let frame_inputs = crate::effects::FrameInputs::of(
            evaluated.present_time_ns,
            Some(&effective_ctx),
            self.accessibility.reduce_motion,
        );
        let shader_pointer = if effective_ctx.blind_shader_pointer {
            [0.0; 2]
        } else {
            effective_ctx.pointer_pos
        };
        let pass3d_frame = Pass3dFrame {
            registry: &self.material_shaders,
            resources: &self.resource_textures,
            pointer: shader_pointer,
            overrides: self.accessibility,
            base_color: self.background,
        };
        // Drop previous frame pixels before rendering so at most one buffer is live at once.
        state.last_pixels = None;
        let (pixels, timings, damage) = match &mut self.backend {
            ActiveBackend::Cpu(cpu_state) => {
                let mut cpu_ctx = CpuRenderContext {
                    viewport,
                    color_mode: self.color_mode,
                    output_transform: &self.output_transform,
                    budget,
                    overrides: self.accessibility,
                    background: self.background,
                    damage: &effective_damage,
                    atlas: &mut self.atlas,
                    tile_cache: &mut self.tile_cache,
                    external_surfaces: &self.external_surfaces,
                    scale_percent: self.scale_percent,
                    pass3d: pass3d_frame,
                };
                self.cpu_state_owner = None;
                let (pixels, timings, expanded_damage) = render_tree_cpu_with_damage(
                    tree,
                    &effective_ctx,
                    drawn,
                    cpu_state,
                    &mut cpu_ctx,
                )?;
                self.cpu_state_owner = Some(self.render_target_key);
                let damage = expanded_damage.unwrap_or_else(|| {
                    if !cpu_holds_target {
                        expand_damage_for_device_pixel_readers(damage, drawn, viewport, budget)
                    } else {
                        damage
                    }
                });
                (pixels, timings, damage)
            }
            ActiveBackend::Vulkan(vk) => {
                let (pixels, timings) = vk.render_to_rgba8_with_pass3d(
                    drawn,
                    viewport,
                    self.color_mode,
                    &self.output_transform,
                    budget,
                    self.accessibility,
                    self.background,
                    &mut self.atlas,
                    &self.external_surfaces,
                    &frame_inputs,
                    &pass3d_frame,
                )?;
                let damage =
                    expand_damage_for_device_pixel_readers(damage, drawn, viewport, budget);
                (pixels, timings, damage)
            }
            ActiveBackend::Gles3(gl) => {
                let (pixels, timings) = gl.render_to_rgba8_with_pass3d(
                    drawn,
                    viewport,
                    self.color_mode,
                    &self.output_transform,
                    budget,
                    self.accessibility,
                    self.background,
                    &mut self.atlas,
                    &self.external_surfaces,
                    &frame_inputs,
                    &pass3d_frame,
                )?;
                let damage =
                    expand_damage_for_device_pixel_readers(damage, drawn, viewport, budget);
                (pixels, timings, damage)
            }
        };

        // Without a pipeline waker, treat missed pipelines as active animations so frames keep
        // redrawing. Likewise, if pre-draw background glyph rasterization hit its per-frame cap
        // after making progress, schedule one follow-up frame so the remaining glyphs finish
        // warming instead of reusing an incomplete cached frame.
        let deferred_background_glyphs = self.atlas.take_background_glyphs_deferred();
        let missed_pipelines = self.frame_missed_pipelines() || stand_in_building;
        let has_active_animations = evaluated.has_active_animations
            || live
            || deferred_background_glyphs
            || (missed_pipelines && !self.wakes_for_pipelines());
        let pixels = Arc::new(pixels);
        self.record_frame(state, evaluated, viewport, &effective_ctx, plan.surfaces);
        state.force_full_redraw = missed_pipelines || deferred_background_glyphs;
        state.last_pixels = Some(Arc::clone(&pixels));

        Ok(SharedRenderedFrame {
            width,
            height,
            pixels,
            tier: self.tier,
            color_mode: self.color_mode,
            damage,
            reused_idle_frame: false,
            has_active_animations,
            waits_for_pipelines: missed_pipelines,
            quality_level: self.quality_ladder.level(),
            timings,
        })
    }

    /// Evaluates `tree` at `ctx` for the current render target and draws
    /// nothing yet, so a caller already showing the target's last drawing
    /// ([`GpuFramePlan::unchanged_drawing`]) need not present it again.
    /// Draw the plan with [`Self::render_planned_to_gpu_target`] before
    /// anything else on this renderer changes.
    pub fn plan_gpu_frame(
        &mut self,
        tree: &SceneTree,
        ctx: &FrameEvalContext,
        viewport: [u32; 2],
    ) -> GpuFramePlan {
        self.sync_material_environment_from_tree(tree);
        let state = self.take_target();
        let plan = self.plan_frame(&state, tree, ctx, viewport);
        let unchanged = state.drawing.filter(|_| plan.unchanged());
        self.put_target(state);
        GpuFramePlan {
            render_target_key: self.render_target_key,
            viewport,
            unchanged,
            plan,
        }
    }

    /// Records all GPU rendering passes for a frame [`Self::plan_gpu_frame`]
    /// planned onto `encoder`, presenting directly into `target_view`
    /// (`target_format`) without CPU readback. An idle frame of the current
    /// render target presents that target's cached working target without
    /// drawing the scene again.
    pub fn render_planned_to_gpu_target(
        &mut self,
        planned: GpuFramePlan,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        encoder: &mut wgpu::CommandEncoder,
    ) -> anyhow::Result<GpuRenderedFrame> {
        let GpuFramePlan {
            render_target_key,
            viewport,
            plan,
            ..
        } = planned;
        let [width, height] = viewport;
        ensure!(
            width > 0 && height > 0,
            "viewport dimensions must be positive"
        );
        ensure!(
            render_target_key == self.render_target_key,
            "a frame planned for another render target"
        );
        if !matches!(self.backend, ActiveBackend::Vulkan(_)) {
            bail!(
                "render_planned_to_gpu_target requires Tier 2 Vulkan backend (active tier: {:?})",
                self.tier
            );
        }
        let mut state = self.take_target();
        let result = self.render_gpu_into(
            &mut state,
            plan,
            viewport,
            target_view,
            target_format,
            encoder,
        );
        self.put_target(state);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn render_gpu_into(
        &mut self,
        state: &mut RenderTargetState,
        plan: FramePlan,
        viewport: [u32; 2],
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        encoder: &mut wgpu::CommandEncoder,
    ) -> anyhow::Result<GpuRenderedFrame> {
        let [width, height] = viewport;
        let ActiveBackend::Vulkan(vk) = &mut self.backend else {
            bail!("render_planned_to_gpu_target requires Tier 2 Vulkan backend");
        };

        if let Some(drawing) = state.drawing.filter(|_| plan.unchanged()) {
            if vk.encode_present_cached_working(
                viewport,
                self.color_mode,
                &self.output_transform,
                target_view,
                target_format,
                encoder,
            ) {
                return Ok(GpuRenderedFrame {
                    width,
                    height,
                    tier: self.tier,
                    color_mode: self.color_mode,
                    damage: plan.damage,
                    reused_idle_frame: true,
                    has_active_animations: false,
                    waits_for_pipelines: false,
                    quality_level: self.quality_ladder.level(),
                    timings: FramePassTimings::default(),
                    drawing,
                });
            }
        }

        let FramePlan {
            mut effective_ctx,
            evaluated,
            damage,
            live,
            surfaces,
            ..
        } = plan;
        let budget = self.quality_ladder.effective_budget(self.accessibility);

        let (stood_in, stand_in_building, frame_overrides) = self.stand_in_unready_windows(
            &evaluated,
            budget,
            &effective_ctx.transition_frames,
            &effective_ctx.transition_morph_reach,
        );
        for (sid, local_frame) in frame_overrides {
            effective_ctx.transition_frames.insert(sid, local_frame);
        }
        let frame_inputs = crate::effects::FrameInputs::of(
            evaluated.present_time_ns,
            Some(&effective_ctx),
            self.accessibility.reduce_motion,
        );
        let drawn = stood_in.as_ref().unwrap_or(&evaluated);
        let ActiveBackend::Vulkan(vk) = &mut self.backend else {
            bail!("render_planned_to_gpu_target requires Tier 2 Vulkan backend");
        };
        let shader_pointer = if effective_ctx.blind_shader_pointer {
            [0.0; 2]
        } else {
            effective_ctx.pointer_pos
        };
        let pass3d_frame = Pass3dFrame {
            registry: &self.material_shaders,
            resources: &self.resource_textures,
            pointer: shader_pointer,
            overrides: self.accessibility,
            base_color: self.background,
        };
        let timings = vk.encode_into_target_view_with_pass3d(
            drawn,
            viewport,
            self.color_mode,
            &self.output_transform,
            budget,
            self.accessibility,
            self.background,
            &mut self.atlas,
            &self.external_surfaces,
            &frame_inputs,
            target_view,
            target_format,
            encoder,
            &pass3d_frame,
        )?;

        let damage = expand_damage_for_device_pixel_readers(damage, drawn, viewport, budget);
        let deferred_background_glyphs = self.atlas.take_background_glyphs_deferred();
        let missed_pipelines = self.frame_missed_pipelines() || stand_in_building;
        let has_active_animations = evaluated.has_active_animations
            || live
            || deferred_background_glyphs
            || (missed_pipelines && !self.wakes_for_pipelines());
        let drawing = self.record_frame(state, evaluated, viewport, &effective_ctx, surfaces);
        state.force_full_redraw = missed_pipelines || deferred_background_glyphs;
        state.last_pixels = None;

        Ok(GpuRenderedFrame {
            width,
            height,
            tier: self.tier,
            color_mode: self.color_mode,
            damage,
            reused_idle_frame: false,
            has_active_animations,
            waits_for_pipelines: missed_pipelines,
            quality_level: self.quality_ladder.level(),
            timings,
            drawing,
        })
    }

    fn take_target(&mut self) -> RenderTargetState {
        self.target_tick += 1;
        let mut state = self
            .targets
            .remove(&self.render_target_key)
            .unwrap_or_else(RenderTargetState::new);
        state.last_used = self.target_tick;
        state
    }

    fn put_target(&mut self, state: RenderTargetState) {
        self.targets.insert(self.render_target_key, state);
        while self.targets.len() > MAX_RENDER_TARGETS {
            let Some(oldest) = self
                .targets
                .iter()
                .filter(|(key, _)| **key != self.render_target_key)
                .min_by_key(|(_, state)| state.last_used)
                .map(|(key, _)| *key)
            else {
                break;
            };
            self.forget_render_target(oldest);
        }
    }

    /// Evaluates `tree` and computes its damage against the current render
    /// target's previous frame, which counts only while everything that
    /// frame was drawn with is unchanged.
    fn plan_frame(
        &self,
        state: &RenderTargetState,
        tree: &SceneTree,
        ctx: &FrameEvalContext,
        viewport: [u32; 2],
    ) -> FramePlan {
        let [width, height] = viewport;
        let effective_ctx = self.accessibility.apply_to_eval_context(ctx);
        let evaluated = tree.evaluate(&effective_ctx);
        let viewport_rect = RectF::new(0.0, 0.0, width as f32, height as f32);
        let surfaces = self.surface_fingerprint(&evaluated, &effective_ctx);

        let previous_valid = !state.force_full_redraw
            && state.content_epoch == self.content_epoch
            && state.last_viewport == Some(viewport)
            && state.last_color_mode == Some(self.color_mode)
            && state.last_accessibility == Some(self.accessibility)
            && state.last_background == Some(self.background)
            && state.last_quality == Some(self.quality_ladder.level())
            && state.last_scale_percent == Some(self.scale_percent)
            && state.last_surfaces == surfaces
            && state.last_output_transform.as_ref() == Some(&self.output_transform);
        let prev_scene = if previous_valid {
            state.last_evaluated.as_ref()
        } else {
            None
        };
        let mut damage = self
            .damage_tracker
            .compute_damage(prev_scene, &evaluated, viewport_rect);
        let shader_pointer = if effective_ctx.blind_shader_pointer {
            [0.0; 2]
        } else {
            effective_ctx.pointer_pos
        };
        let (live, must_redraw) = redraw_without_damage(
            &evaluated,
            &self.material_shaders,
            self.quality_ladder.effective_budget(self.accessibility),
            self.accessibility,
            state.last_pointer,
            shader_pointer,
        );
        if must_redraw {
            damage = vec![viewport_rect];
        }
        FramePlan {
            effective_ctx,
            evaluated,
            damage,
            live,
            previous_valid,
            surfaces,
        }
    }

    fn record_frame(
        &self,
        state: &mut RenderTargetState,
        evaluated: EvaluatedScene,
        viewport: [u32; 2],
        effective_ctx: &FrameEvalContext,
        surfaces: u64,
    ) -> DrawingId {
        state.last_evaluated = Some(evaluated);
        state.last_viewport = Some(viewport);
        state.last_pointer = Some(if effective_ctx.blind_shader_pointer {
            [0.0; 2]
        } else {
            effective_ctx.pointer_pos
        });
        state.last_color_mode = Some(self.color_mode);
        state.last_accessibility = Some(self.accessibility);
        state.last_background = Some(self.background);
        state.last_quality = Some(self.quality_ladder.level());
        state.last_scale_percent = Some(self.scale_percent);
        if state.last_output_transform.as_ref() != Some(&self.output_transform) {
            state.last_output_transform = Some(self.output_transform.clone());
        }
        state.last_surfaces = surfaces;
        state.content_epoch = self.content_epoch;
        state.force_full_redraw = false;
        let drawing = DrawingId::next();
        state.drawing = Some(drawing);
        drawing
    }

    /// Fingerprint of the generations and transition progress of every external surface and
    /// raster image `evaluated` reads, so a surface's new frame, transition progress change, or
    /// image update redraws exactly the targets showing it.
    fn surface_fingerprint(&self, evaluated: &EvaluatedScene, ctx: &FrameEvalContext) -> u64 {
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        /// Keeps an image's words apart from a surface's with the same number.
        const IMAGE_TAG: u64 = 0x494d_4147_4500_0000;
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for node in &evaluated.nodes {
            for_each_referenced_surface(&node.kind, |id| {
                let generation = self.surface_generations.get(&id).copied().unwrap_or(0);
                let progress_bits = u64::from(
                    ctx.transition_progress
                        .get(&id.0)
                        .copied()
                        .unwrap_or(1.0)
                        .to_bits(),
                );
                let time_bits = u64::from(
                    ctx.transition_time_seconds
                        .get(&id.0)
                        .copied()
                        .unwrap_or(-1.0)
                        .to_bits(),
                );
                let frame = ctx
                    .transition_frames
                    .get(&id.0)
                    .map_or([0.0; 4], |frame| {
                        [frame.x, frame.y, frame.width, frame.height]
                    })
                    .map(|value| u64::from(value.to_bits()));
                let reach = ctx
                    .transition_morph_reach
                    .get(&id.0)
                    .copied()
                    .unwrap_or([1.0, 1.0])
                    .map(|value| u64::from(value.to_bits()));
                for word in [id.0, generation, progress_bits, time_bits]
                    .into_iter()
                    .chain(frame)
                    .chain(reach)
                {
                    hash = (hash ^ word).wrapping_mul(PRIME);
                }
            });
            if let NodeKind::Image { resource_id, .. } = &node.kind {
                if let Some(&generation) = self.image_generations.get(resource_id) {
                    for word in [IMAGE_TAG, resource_id.0, generation] {
                        hash = (hash ^ word).wrapping_mul(PRIME);
                    }
                }
            }
        }
        hash
    }
}

pub(crate) fn for_each_referenced_surface(kind: &NodeKind, mut f: impl FnMut(SurfaceId)) {
    match kind {
        NodeKind::ExternalSurface { surface_id, .. } => f(*surface_id),
        NodeKind::MaterialPass { inputs, .. } => {
            for input in inputs {
                if let MaterialInput::Surface(id) = input {
                    f(*id);
                }
            }
        }
        NodeKind::Mesh3D { material, .. } if crate::effects::builtin_of(kind).is_some() => {
            if let Some(id) = crate::effects::deform::surface_of(material) {
                f(id);
            }
        }
        _ => {}
    }
}

/// Keeps reported `damage` aligned with outward device-pixel rounding whenever rounding or
/// pixel-rect coalescing triggers a backdrop or ping-pong reader beyond the float damage rects.
fn expand_damage_for_device_pixel_readers(
    damage: Vec<RectF>,
    evaluated: &EvaluatedScene,
    viewport: [u32; 2],
    budget: crate::quality::QualityBudget,
) -> Vec<RectF> {
    if damage.is_empty() {
        return damage;
    }
    let (resolved, expanded) =
        resolve_pixel_damage_rects(&damage, evaluated, viewport, budget.blur_downsample);
    if expanded {
        pixel_rects_to_rectf(&resolved)
    } else {
        damage
    }
}

/// Returns `(live, must_redraw)` when no scene change occurred: `live` if a custom material pass is
/// running (clock/simulation advance every frame),
/// `must_redraw` also if the pointer moved under something that follows it.
fn redraw_without_damage(
    evaluated: &EvaluatedScene,
    registry: &CustomShaderRegistry,
    budget: crate::quality::QualityBudget,
    overrides: AccessibilityOverrides,
    last_pointer: Option<[f32; 2]>,
    pointer: [f32; 2],
) -> (bool, bool) {
    let live = pass3d::scene_needs_live_redraw(evaluated, registry, budget, overrides);
    let pointer_moved =
        last_pointer != Some(pointer) && pass3d::scene_follows_pointer(evaluated, registry, budget);
    (live, live || pointer_moved)
}

#[cfg(test)]
mod tests {
    use seeddesk_scene::{
        CornerSpec, NodeId, NodeKind, SceneId, SceneNode, TileCacheHint, Transform3D,
    };

    use super::*;
    use crate::test_support::{
        assert_pixel_close, cpu_default, create_wgpu_target, create_wgpu_texture,
        external_surface_node, open_shared_software_vulkan, px, quadrant_rgba,
        read_wgpu_texture as read_target_bytes, render_to_gpu_target, renderer_on, scene_of,
        single_node_scene, solid_box, upload_wgpu_texture,
    };

    #[test]
    fn shared_vulkan_renders_direct_rgba8_bgra8_and_samples_external_gpu_textures() {
        let (device, queue) = open_shared_software_vulkan("seeddesk engine shared test device");

        let mut renderer = SceneRenderer::with_shared_vulkan(
            Arc::clone(&device),
            Arc::clone(&queue),
            SceneRendererConfig {
                allow_software_vulkan: true,
                background: ColorRgba::BLACK,
                ..SceneRendererConfig::default()
            },
        )
        .expect("with_shared_vulkan must succeed on shared device");
        assert_eq!(renderer.active_tier(), RenderTier::Vulkan);
        assert!(Arc::ptr_eq(
            renderer.shared_vulkan_device().unwrap(),
            &device
        ));
        assert!(Arc::ptr_eq(renderer.shared_vulkan_queue().unwrap(), &queue));

        let box_tree = scene_of(
            1001,
            1,
            vec![
                solid_box(2, RectF::new(0.0, 0.0, 16.0, 32.0), [1.0, 0.0, 0.0, 1.0]),
                solid_box(3, RectF::new(16.0, 0.0, 16.0, 32.0), [0.0, 0.0, 1.0, 1.0]),
            ],
        );

        let (frame_rgba, rgba_bytes) = render_to_gpu_target(
            &mut renderer,
            &box_tree,
            [32, 32],
            wgpu::TextureFormat::Rgba8Unorm,
        );
        assert!(!frame_rgba.reused_idle_frame);
        assert_eq!(frame_rgba.tier, RenderTier::Vulkan);
        assert_eq!(px(&rgba_bytes, 32, 6, 16), [255, 0, 0, 255]);
        assert_eq!(px(&rgba_bytes, 32, 24, 16), [0, 0, 255, 255]);

        // Second identical frame into a Bgra8Unorm view reuses the idle GPU working
        // target while presenting exact BGRA byte order directly into Bgra8Unorm!
        let (frame_bgra, bgra_bytes) = render_to_gpu_target(
            &mut renderer,
            &box_tree,
            [32, 32],
            wgpu::TextureFormat::Bgra8Unorm,
        );
        assert!(frame_bgra.reused_idle_frame);
        // Bgra8Unorm byte order: [B, G, R, A] -> red is [0, 0, 255, 255], blue is [255, 0, 0, 255].
        assert_eq!(px(&bgra_bytes, 32, 6, 16), [0, 0, 255, 255]);
        assert_eq!(px(&bgra_bytes, 32, 24, 16), [255, 0, 0, 255]);

        let (ext_tex, ext_view) = upload_wgpu_texture(
            &device,
            &queue,
            [16, 16],
            wgpu::TextureFormat::Rgba8Unorm,
            4,
            &quadrant_rgba(16),
            "surface-77-gpu",
        );

        let ext_tree = single_node_scene(
            1002,
            external_surface_node(
                1,
                SurfaceId(77),
                RectF::new(0.0, 0.0, 32.0, 32.0),
                RectF::new(0.0, 0.0, 16.0, 16.0),
                1.0,
            )
            .kind,
        );

        renderer.register_external_gpu_texture(
            SurfaceId(77),
            Arc::clone(&ext_tex),
            Arc::clone(&ext_view),
            16,
            16,
            false,
            crate::SurfaceAlpha::Straight,
        );
        assert!(renderer.has_external_gpu_texture(SurfaceId(77)));

        let (_, ext_up) = render_to_gpu_target(
            &mut renderer,
            &ext_tree,
            [32, 32],
            wgpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(px(&ext_up, 32, 6, 6), [255, 0, 0, 255]);
        assert_eq!(px(&ext_up, 32, 24, 6), [0, 255, 0, 255]);
        assert_eq!(px(&ext_up, 32, 6, 24), [0, 0, 255, 255]);
        assert_eq!(px(&ext_up, 32, 24, 24), [255, 255, 0, 255]);

        renderer.register_external_gpu_texture(
            SurfaceId(77),
            Arc::clone(&ext_tex),
            Arc::clone(&ext_view),
            16,
            16,
            true,
            crate::SurfaceAlpha::Straight,
        );
        let (_, ext_inv) = render_to_gpu_target(
            &mut renderer,
            &ext_tree,
            [32, 32],
            wgpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(px(&ext_inv, 32, 6, 6), [0, 0, 255, 255]);
        assert_eq!(px(&ext_inv, 32, 24, 6), [255, 255, 0, 255]);
        assert_eq!(px(&ext_inv, 32, 6, 24), [255, 0, 0, 255]);
        assert_eq!(px(&ext_inv, 32, 24, 24), [0, 255, 0, 255]);

        // Registering a CPU surface under the same SurfaceId clears the stale GPU texture.
        renderer
            .register_external_surface(
                SurfaceId(77),
                1,
                1,
                vec![0, 255, 255, 255],
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();
        assert!(!renderer.has_external_gpu_texture(SurfaceId(77)));

        // Re-registering GPU clears the CPU surface; unregister removes the GPU binding cleanly.
        renderer.register_external_gpu_texture(
            SurfaceId(77),
            ext_tex,
            ext_view,
            16,
            16,
            false,
            crate::SurfaceAlpha::Straight,
        );
        assert!(renderer.has_external_gpu_texture(SurfaceId(77)));
        renderer.unregister_external_surface(SurfaceId(77));
        assert!(!renderer.has_external_gpu_texture(SurfaceId(77)));

        let (_, cleared) = render_to_gpu_target(
            &mut renderer,
            &ext_tree,
            [32, 32],
            wgpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(px(&cleared, 32, 6, 6), [0, 0, 0, 255]);
    }

    /// A desktop-like scene: a full-size backdrop, a backdrop blur over it and
    /// one box whose colour is `accent`, so changing `accent` damages a frame.
    fn monitor_scene(scene_id: u64, accent: [f32; 4]) -> SceneTree {
        scene_of(
            scene_id,
            1,
            vec![
                solid_box(
                    2,
                    RectF::new(0.0, 0.0, 4096.0, 4096.0),
                    [0.2, 0.3, 0.4, 1.0],
                ),
                SceneNode::new(
                    NodeId(3),
                    NodeKind::BackdropBlur {
                        bounds: RectF::new(64.0, 64.0, 256.0, 128.0),
                        corners: [CornerSpec::Square; 4],
                        blur_radius: 6.0,
                        tint: ColorRgba([1.0, 1.0, 1.0, 0.1]),
                    },
                ),
                solid_box(4, RectF::new(0.0, 0.0, 16.0, 16.0), accent),
            ],
        )
    }

    #[test]
    fn alternating_monitor_resolutions_allocate_no_textures_after_warmup_and_reuse_idle_frames() {
        let (device, queue) = open_shared_software_vulkan("seeddesk engine shared test device");
        let mut renderer = SceneRenderer::with_shared_vulkan(
            Arc::clone(&device),
            Arc::clone(&queue),
            SceneRendererConfig {
                allow_software_vulkan: true,
                ..SceneRendererConfig::default()
            },
        )
        .unwrap();
        // Three monitors of different resolutions, plus the lock screen on
        // the first, each its own render target.
        let normal = |output: u64| output << 1;
        let lock_key = (80u64 << 1) | 1;
        let monitors: [(u64, [u32; 2]); 3] = [
            (normal(80), [3440, 1440]),
            (normal(81), [3840, 2160]),
            (normal(82), [1920, 1080]),
        ];
        let targets: Vec<_> = monitors
            .iter()
            .map(|(_, [w, h])| {
                create_wgpu_target(
                    &device,
                    *w,
                    *h,
                    wgpu::TextureFormat::Bgra8Unorm,
                    "monitor scanout",
                )
            })
            .collect();
        let draw = |renderer: &mut SceneRenderer, index: usize, tree: &SceneTree| {
            let (key, viewport) = monitors[index];
            renderer.set_render_target_key(key);
            let mut encoder = device.create_command_encoder(&Default::default());
            let frame = crate::test_support::render_scene_to_gpu_target(
                renderer,
                tree,
                &FrameEvalContext::default(),
                viewport,
                &targets[index].1,
                wgpu::TextureFormat::Bgra8Unorm,
                &mut encoder,
            )
            .unwrap();
            queue.submit([encoder.finish()]);
            frame
        };

        // Warm-up: the first frame of each monitor allocates its textures.
        let first = monitor_scene(1, [1.0, 0.0, 0.0, 1.0]);
        for index in 0..3 {
            assert!(!draw(&mut renderer, index, &first).reused_idle_frame);
        }
        let warm = renderer.texture_allocations();
        assert!(warm > 0);

        // Every later frame redraws (new content each round, blur included)
        // at an alternating resolution without allocating a single texture.
        for round in 0..4 {
            let tree = monitor_scene(1, [0.0, 0.25 * round as f32, 1.0, 1.0]);
            for index in 0..3 {
                let frame = draw(&mut renderer, index, &tree);
                assert!(!frame.reused_idle_frame, "round {round} monitor {index}");
            }
        }
        assert_eq!(renderer.texture_allocations(), warm);

        // Unchanged frames alternating across the monitors each reuse their
        // own idle frame: switching monitors invalidates nothing.
        let settled = monitor_scene(1, [0.0, 0.75, 1.0, 1.0]);
        for frame_index in 0..60 {
            let frame = draw(&mut renderer, frame_index % 3, &settled);
            assert!(frame.reused_idle_frame, "idle frame {frame_index}");
            assert!(frame.damage.is_empty());
        }
        assert_eq!(renderer.texture_allocations(), warm);
        assert_eq!(renderer.render_target_count(), 3);

        // The lock screen on the first monitor keeps its own working target:
        // an idle lock frame presents the lock scene, never the desktop drawn
        // on the same monitor in between.
        let lock_tree = monitor_scene(2, [1.0, 1.0, 0.0, 1.0]);
        let present = |renderer: &mut SceneRenderer, key: u64, tree: &SceneTree| {
            renderer.set_render_target_key(key);
            let mut encoder = device.create_command_encoder(&Default::default());
            let frame = crate::test_support::render_scene_to_gpu_target(
                renderer,
                tree,
                &FrameEvalContext::default(),
                [3440, 1440],
                &targets[0].1,
                wgpu::TextureFormat::Bgra8Unorm,
                &mut encoder,
            )
            .unwrap();
            queue.submit([encoder.finish()]);
            frame
        };
        assert!(!present(&mut renderer, lock_key, &lock_tree).reused_idle_frame);
        assert!(present(&mut renderer, normal(80), &settled).reused_idle_frame);
        let desktop = read_target_bytes(&device, &queue, &targets[0].0);
        assert_eq!(px(&desktop, 3440, 4, 4), [255, 191, 0, 255]);
        assert!(present(&mut renderer, lock_key, &lock_tree).reused_idle_frame);
        let lock = read_target_bytes(&device, &queue, &targets[0].0);
        // Bgra8Unorm: yellow is [B=0, G=255, R=255, A=255].
        assert_eq!(px(&lock, 3440, 4, 4), [0, 255, 255, 255]);
    }

    #[test]
    fn cpu_render_targets_keep_their_own_idle_frames_and_damage_against_their_own_pixels() {
        let mut renderer =
            SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
        let viewport = [48, 32];
        let a = monitor_scene(1, [1.0, 0.0, 0.0, 1.0]);
        let b = monitor_scene(2, [0.0, 1.0, 0.0, 1.0]);

        renderer.set_render_target_key(10);
        let a1 = renderer
            .render_scene_shared(&a, &FrameEvalContext::default(), viewport)
            .unwrap();
        renderer.set_render_target_key(20);
        let b1 = renderer
            .render_scene_shared(&b, &FrameEvalContext::default(), viewport)
            .unwrap();
        assert!(!a1.reused_idle_frame && !b1.reused_idle_frame);

        // Each target's idle frame survives the other drawing in between, and
        // is handed out without copying its pixels.
        renderer.set_render_target_key(10);
        let a2 = renderer
            .render_scene_shared(&a, &FrameEvalContext::default(), viewport)
            .unwrap();
        assert!(a2.reused_idle_frame);
        assert!(Arc::ptr_eq(&a1.pixels, &a2.pixels));
        renderer.set_render_target_key(20);
        let b2 = renderer
            .render_scene_shared(&b, &FrameEvalContext::default(), viewport)
            .unwrap();
        assert!(b2.reused_idle_frame);
        assert!(Arc::ptr_eq(&b1.pixels, &b2.pixels));

        // A small change to A after B drew last is damage against A's frame,
        // but the retained CPU surface holds B: the result must still be A's
        // scene exactly as a fresh renderer draws it.
        let a_changed = monitor_scene(1, [0.0, 0.0, 1.0, 1.0]);
        renderer.set_render_target_key(10);
        let a3 = renderer
            .render_scene_shared(&a_changed, &FrameEvalContext::default(), viewport)
            .unwrap();
        assert!(!a3.reused_idle_frame);
        let mut fresh =
            SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
        let reference = fresh
            .render_scene(&a_changed, &FrameEvalContext::default(), viewport)
            .unwrap();
        assert_eq!(*a3.pixels, reference.pixels);

        // A setting one target drew with changes only that target's next frame.
        renderer.set_background(ColorRgba([0.0, 0.0, 0.0, 0.0]));
        renderer.set_render_target_key(20);
        assert!(
            !renderer
                .render_scene_shared(&b, &FrameEvalContext::default(), viewport)
                .unwrap()
                .reused_idle_frame
        );
        renderer.set_background(ColorRgba::BLACK);
        renderer.set_render_target_key(10);
        assert!(
            renderer
                .render_scene_shared(&a_changed, &FrameEvalContext::default(), viewport)
                .unwrap()
                .reused_idle_frame
        );

        renderer.forget_render_target(20);
        assert_eq!(renderer.render_target_count(), 1);
        for key in 0..(MAX_RENDER_TARGETS as u64 + 4) {
            renderer.set_render_target_key(100 + key);
            renderer
                .render_scene_shared(&a, &FrameEvalContext::default(), [8, 8])
                .unwrap();
        }
        assert_eq!(renderer.render_target_count(), MAX_RENDER_TARGETS);
    }

    #[test]
    fn a_surface_change_redraws_only_the_targets_that_show_it() {
        let mut renderer = cpu_default();
        let shows = single_node_scene(
            1,
            external_surface_node(
                1,
                SurfaceId(700),
                RectF::new(0.0, 0.0, 4.0, 4.0),
                RectF::new(0.0, 0.0, 1.0, 1.0),
                1.0,
            )
            .kind,
        );
        let other = monitor_scene(2, [1.0, 0.0, 0.0, 1.0]);
        renderer
            .register_external_surface(
                SurfaceId(700),
                1,
                1,
                vec![0, 255, 0, 255],
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();
        let ctx = FrameEvalContext::default();
        renderer.set_render_target_key(1);
        renderer.render_scene(&shows, &ctx, [8, 8]).unwrap();
        renderer.set_render_target_key(2);
        renderer.render_scene(&other, &ctx, [8, 8]).unwrap();

        renderer
            .register_external_surface(
                SurfaceId(700),
                1,
                1,
                vec![0, 0, 255, 255],
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();
        renderer.set_render_target_key(2);
        assert!(
            renderer
                .render_scene(&other, &ctx, [8, 8])
                .unwrap()
                .reused_idle_frame
        );
        renderer.set_render_target_key(1);
        let redrawn = renderer.render_scene(&shows, &ctx, [8, 8]).unwrap();
        assert!(!redrawn.reused_idle_frame);
        assert_eq!(px(&redrawn.pixels, 8, 1, 1), [0, 0, 255, 255]);
    }

    fn raster_scene(scene_id: u64, resource_id: u64) -> SceneTree {
        single_node_scene(
            scene_id,
            NodeKind::Image {
                bounds: RectF::new(2.0, 2.0, 4.0, 4.0),
                source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                resource_id: ResourceId(resource_id),
                tint: ColorRgba::WHITE,
                sampling: seeddesk_scene::ImageSampling::ExactBox,
            },
        )
    }

    #[track_caller]
    fn assert_close(actual: [u8; 4], expected: [u8; 4], what: &str) {
        assert_pixel_close(actual, expected, 1, what);
    }

    /// Guards against double-premultiplication darkening: premultiplied `[64, 0, 0, 128]`
    /// composites via `src + dst * (1 - a)` while straight bytes scale by alpha;
    /// registering/removing an image redraws only targets showing it.
    fn premultiplied_raster_images_composite_exactly(tier: RenderTier) {
        let mut renderer = renderer_on(tier, SceneRendererConfig::default());
        let pixels = [64u8, 0, 0, 128].repeat(16);
        renderer
            .register_raster_image(ResourceId(7), 4, 4, &pixels, true)
            .unwrap();
        renderer
            .register_raster_image(ResourceId(8), 4, 4, &pixels, false)
            .unwrap();
        let ctx = FrameEvalContext::default();
        let premultiplied = raster_scene(1, 7);
        let straight = raster_scene(2, 8);

        for (key, background, expected) in [
            (1, ColorRgba::WHITE, [191, 127, 127, 255]),
            (2, ColorRgba::BLACK, [64, 0, 0, 255]),
        ] {
            renderer.set_render_target_key(key);
            renderer.set_background(background);
            let frame = renderer.render_scene(&premultiplied, &ctx, [8, 8]).unwrap();
            assert_close(px(&frame.pixels, 8, 3, 3), expected, "premultiplied");
            assert_eq!(
                px(&frame.pixels, 8, 0, 0),
                [background.0[0], background.0[1], background.0[2], 1.0].map(|c| (c * 255.0) as u8)
            );
        }
        // Straight alpha 128 scales 64 by about a half over black.
        renderer.set_render_target_key(3);
        let frame = renderer.render_scene(&straight, &ctx, [8, 8]).unwrap();
        assert_close(px(&frame.pixels, 8, 3, 3), [32, 0, 0, 255], "straight");

        // Replacing image 8 leaves target 2 (showing image 7) idle and redraws 3.
        renderer
            .register_raster_image(ResourceId(8), 4, 4, &[0u8, 0, 128, 128].repeat(16), true)
            .unwrap();
        renderer.set_render_target_key(2);
        assert!(
            renderer
                .render_scene(&premultiplied, &ctx, [8, 8])
                .unwrap()
                .reused_idle_frame
        );
        renderer.set_render_target_key(3);
        let frame = renderer.render_scene(&straight, &ctx, [8, 8]).unwrap();
        assert!(!frame.reused_idle_frame);
        assert_close(px(&frame.pixels, 8, 3, 3), [0, 0, 128, 255], "replaced");

        // Removing image 7 redraws target 2 without it and leaves 3 idle.
        assert!(renderer.remove_image(ResourceId(7)));
        assert!(!renderer.remove_image(ResourceId(7)));
        assert!(renderer.atlas().peek_image(ResourceId(7)).is_none());
        renderer.set_render_target_key(3);
        assert!(
            renderer
                .render_scene(&straight, &ctx, [8, 8])
                .unwrap()
                .reused_idle_frame
        );
        renderer.set_render_target_key(2);
        let frame = renderer.render_scene(&premultiplied, &ctx, [8, 8]).unwrap();
        assert!(!frame.reused_idle_frame);
        assert_eq!(px(&frame.pixels, 8, 3, 3), [0, 0, 0, 255]);
    }

    /// A refused raster image leaves the picture tiles alone, since no
    /// picture changed; a registered one, or a refused replacement that
    /// dropped the previous pixels, invalidates them.
    #[test]
    fn a_refused_raster_image_keeps_the_picture_tiles() {
        use crate::tiles::TileKey;

        let mut renderer =
            SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
        let key = TileKey {
            node_id: NodeId(1),
            content_fingerprint: 100,
            scale_percent: 100,
        };
        let cache_tile = |renderer: &mut SceneRenderer| {
            assert!(renderer
                .tile_cache_mut()
                .insert_rgba8(key, [0, 0], 4, 2, vec![1u8; 32]));
        };
        cache_tile(&mut renderer);

        let wrong_length = [0u8; 12];
        assert!(renderer
            .register_raster_image(ResourceId(7), 2, 2, &wrong_length, false)
            .is_err());
        assert!(renderer.tile_cache().contains(key));
        let stats = renderer.tile_cache().stats();
        assert_eq!((stats.entry_count, stats.invalidations), (1, 0));

        let pixels = [255u8, 0, 0, 255].repeat(4);
        renderer
            .register_raster_image(ResourceId(7), 2, 2, &pixels, false)
            .unwrap();
        assert!(!renderer.tile_cache().contains(key));

        // A refused replacement leaves the image unregistered, so tiles that
        // may show it go too.
        cache_tile(&mut renderer);
        assert!(renderer
            .register_raster_image(ResourceId(7), 2, 2, &wrong_length, false)
            .is_err());
        assert!(renderer.atlas().peek_image(ResourceId(7)).is_none());
        assert!(!renderer.tile_cache().contains(key));
    }

    #[test]
    fn premultiplied_raster_images_composite_exactly_on_the_cpu_tier() {
        premultiplied_raster_images_composite_exactly(RenderTier::Cpu);
    }

    #[test]
    fn premultiplied_raster_images_composite_exactly_on_vulkan() {
        premultiplied_raster_images_composite_exactly(RenderTier::Vulkan);
    }

    #[test]
    fn a_target_redraws_when_it_draws_at_another_scale() {
        let mut renderer =
            SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
        let tree = monitor_scene(1, [1.0, 0.0, 0.0, 1.0]);
        let other = monitor_scene(2, [0.0, 1.0, 0.0, 1.0]);
        let ctx = FrameEvalContext::default();
        let draw = |renderer: &mut SceneRenderer, key: u64, tree: &SceneTree| {
            renderer.set_render_target_key(key);
            renderer.render_scene(tree, &ctx, [16, 16]).unwrap()
        };
        renderer.set_scale_percent(150);
        assert_eq!(renderer.scale_percent(), 150);
        assert!(!draw(&mut renderer, 1, &tree).reused_idle_frame);
        renderer.set_scale_percent(100);
        assert!(!draw(&mut renderer, 2, &other).reused_idle_frame);
        assert!(draw(&mut renderer, 2, &other).reused_idle_frame);
        // Target 1 last drew at 150 %: at 100 % it redraws, then idles.
        assert!(!draw(&mut renderer, 1, &tree).reused_idle_frame);
        assert!(draw(&mut renderer, 1, &tree).reused_idle_frame);
        renderer.set_scale_percent(0);
        assert_eq!(renderer.scale_percent(), 1);
    }

    /// Guards HiDPI at 200% (2x root transform): glyphs must use the 200% bitmap 1:1 on physical
    /// pixels (never a stretched 100% bitmap),
    /// and vectors must rasterize at 200% under keys separate from 100%.
    fn hidpi_glyphs_and_vectors_rasterize_at_the_output_scale(tier: RenderTier) {
        use seeddesk_scene::{FillRule, PositionedGlyph, VectorFill, VectorPathCommand};

        use crate::atlas::GlyphKey;

        let mut renderer = SceneRenderer::with_tier(
            tier,
            SceneRendererConfig {
                allow_software_vulkan: true,
                ..SceneRendererConfig::default()
            },
        )
        .unwrap();
        // The 100 % bitmap is a solid 4x4 block; the 200 % one, of twice the
        // pixel size, has one-pixel vertical bars.
        let solid = [255u8; 4 * 4 * 4];
        let mut bars = vec![0u8; 8 * 8 * 4];
        for (index, texel) in bars.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if index % 2 == 0 {
                *texel = [255, 255, 255, 255];
            }
        }
        let key = |scale_percent| GlyphKey::at_scale(7, 65, 8.0, 1.0, scale_percent);
        assert_ne!(key(100), key(200));
        renderer
            .atlas_mut()
            .insert_glyph(key(100), 4, 4, &solid)
            .unwrap();
        renderer
            .atlas_mut()
            .insert_glyph(key(200), 8, 8, &bars)
            .unwrap();

        let commands = vec![
            VectorPathCommand::MoveTo { x: 10.0, y: 1.0 },
            VectorPathCommand::LineTo { x: 14.0, y: 1.0 },
            VectorPathCommand::LineTo { x: 12.0, y: 5.0 },
            VectorPathCommand::Close,
        ];
        let fill = Some(VectorFill::Solid(ColorRgba([0.0, 0.0, 1.0, 1.0])));
        let mut tree = SceneTree::new(SceneId(1));
        tree.upsert_node(SceneNode::new(
            NodeId(2),
            NodeKind::GlyphRun {
                bounds: RectF::new(1.0, 1.0, 4.0, 4.0),
                origin: [1.0, 1.0],
                color: ColorRgba([0.0, 1.0, 0.0, 1.0]),
                font_id: 7,
                font_size_px: 8.0,
                glyphs: vec![PositionedGlyph {
                    glyph_id: 65,
                    x: 0.0,
                    y: 0.0,
                    advance: 4.0,
                }],
                shown_line: None,
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(3),
            NodeKind::VectorPath {
                bounds: RectF::new(10.0, 1.0, 4.0, 4.0),
                commands: commands.clone(),
                fill,
                stroke: None,
                fill_rule: FillRule::NonZero,
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::Group {
                transform: Transform3D::scale(2.0, 2.0, 1.0),
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Dynamic,
                children: vec![NodeId(2), NodeId(3)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();

        renderer.set_scale_percent(200);
        let frame = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [32, 16])
            .unwrap();
        let px = |x: usize, y: usize| {
            let index = (y * 32 + x) * 4;
            [
                frame.pixels[index],
                frame.pixels[index + 1],
                frame.pixels[index + 2],
                frame.pixels[index + 3],
            ]
        };
        // The glyph covers physical (2, 2)..(10, 10) in one-pixel bars.
        for x in 2..10 {
            let expected = if x % 2 == 0 {
                [0, 255, 0, 255]
            } else {
                [0, 0, 0, 255]
            };
            assert_eq!(px(x, 5), expected, "{tier:?} glyph pixel ({x}, 5)");
        }
        assert_eq!(px(10, 5), [0, 0, 0, 255]);

        // The frame rasterized the vector at 200 %, at twice 100 %'s size.
        let mut stats = crate::vector::VectorCacheStats::default();
        let (at_200, local_200) = crate::vector::cache_scene_vector(
            renderer.atlas_mut(),
            &commands,
            fill,
            None,
            FillRule::NonZero,
            200,
            &mut stats,
        )
        .unwrap();
        assert!(at_200.hit, "{tier:?} drew the vector at another scale");
        let (at_100, local_100) = crate::vector::cache_scene_vector(
            renderer.atlas_mut(),
            &commands,
            fill,
            None,
            FillRule::NonZero,
            100,
            &mut stats,
        )
        .unwrap();
        assert!(!at_100.hit);
        assert_ne!(at_200.key, at_100.key);
        assert_eq!(at_200.key.scale_percent, 200);
        assert!(at_200.region.width >= 2 * at_100.region.width - 2);
        assert!(at_200.region.height >= 2 * at_100.region.height - 2);
        // Both cover the same logical rectangle, give or take padding.
        assert!((local_200.width - local_100.width).abs() <= 1.0);
    }

    /// Guards fractional-scale (150%) 1:1 sampling: a 40px raster with edges perturbed by rounding
    /// error around pixel boundaries
    /// samples every texel onto exactly 40 physical pixels with no shifted, stretched, or repeated
    /// edge row/column.
    fn exact_box_rasters_sample_one_to_one_at_a_fractional_scale(tier: RenderTier) {
        const SIZE: u32 = 40;
        let mut renderer = SceneRenderer::with_tier(
            tier,
            SceneRendererConfig {
                allow_software_vulkan: true,
                ..SceneRendererConfig::default()
            },
        )
        .unwrap();
        let texel = |x: u32, y: u32| [(x * 6) as u8, (y * 6) as u8, 128, 255];
        let mut pixels = Vec::with_capacity((SIZE * SIZE * 4) as usize);
        for y in 0..SIZE {
            for x in 0..SIZE {
                pixels.extend_from_slice(&texel(x, y));
            }
        }
        renderer
            .register_raster_image(ResourceId(9), SIZE, SIZE, &pixels, false)
            .unwrap();

        // Physical edges just inside, then just outside, the boundaries
        // 10..50 and 60..100 across, 2..42 down.
        let placements = [
            (NodeId(2), [10.0001_f32, 2.0001, 49.9999, 41.9999], [10, 2]),
            (NodeId(3), [59.9999_f32, 1.9999, 100.0001, 42.0001], [60, 2]),
        ];
        let mut tree = SceneTree::new(SceneId(1));
        for (id, [left, top, right, bottom], _) in placements {
            let logical = |v: f32| v / 1.5;
            tree.upsert_node(SceneNode::new(
                id,
                NodeKind::Image {
                    bounds: RectF::new(
                        logical(left),
                        logical(top),
                        logical(right) - logical(left),
                        logical(bottom) - logical(top),
                    ),
                    source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                    resource_id: ResourceId(9),
                    tint: ColorRgba::WHITE,
                    sampling: seeddesk_scene::ImageSampling::ExactBox,
                },
            ))
            .unwrap();
        }
        tree.upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::Group {
                transform: Transform3D::scale(1.5, 1.5, 1.0),
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Dynamic,
                children: vec![NodeId(2), NodeId(3)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();

        renderer.set_scale_percent(150);
        renderer.set_background(ColorRgba::BLACK);
        let width = 112;
        let frame = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [width, 48])
            .unwrap();
        for (_, _, [x0, y0]) in placements {
            for y in 0..SIZE {
                for x in 0..SIZE {
                    assert_close(
                        px(&frame.pixels, width, x0 + x, y0 + y),
                        texel(x, y),
                        &format!("{tier:?} texel ({x}, {y}) at ({}, {})", x0 + x, y0 + y),
                    );
                }
            }
            // Nothing smears past the 40 pixels on any side.
            for i in 0..SIZE {
                for (x, y) in [
                    (x0 - 1, y0 + i),
                    (x0 + SIZE, y0 + i),
                    (x0 + i, y0 - 1),
                    (x0 + i, y0 + SIZE),
                ] {
                    assert_eq!(
                        px(&frame.pixels, width, x, y),
                        [0, 0, 0, 255],
                        "{tier:?} outside pixel ({x}, {y})"
                    );
                }
            }
        }
    }

    #[test]
    fn exact_box_rasters_sample_one_to_one_at_a_fractional_scale_on_the_cpu_tier() {
        exact_box_rasters_sample_one_to_one_at_a_fractional_scale(RenderTier::Cpu);
    }

    #[test]
    fn exact_box_rasters_sample_one_to_one_at_a_fractional_scale_on_vulkan() {
        exact_box_rasters_sample_one_to_one_at_a_fractional_scale(RenderTier::Vulkan);
    }

    #[test]
    fn hidpi_glyphs_and_vectors_rasterize_at_the_output_scale_on_the_cpu_tier() {
        hidpi_glyphs_and_vectors_rasterize_at_the_output_scale(RenderTier::Cpu);
    }

    #[test]
    fn hidpi_glyphs_and_vectors_rasterize_at_the_output_scale_on_vulkan() {
        hidpi_glyphs_and_vectors_rasterize_at_the_output_scale(RenderTier::Vulkan);
    }

    #[test]
    fn cpu_tier_reports_no_shared_vulkan_device_and_rejects_gpu_target_render() {
        let mut cpu = cpu_default();
        assert!(cpu.shared_vulkan_device().is_none());
        assert!(cpu.shared_vulkan_queue().is_none());
        assert!(!cpu.has_external_gpu_texture(SurfaceId(77)));
        cpu.unregister_external_surface(SurfaceId(77));

        let (device, _queue) = open_shared_software_vulkan("seeddesk engine shared test device");
        let (_tex, view) = create_wgpu_texture(
            &device,
            8,
            8,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
            "cpu-reject-target",
        );
        let mut enc = device.create_command_encoder(&Default::default());
        let tree = SceneTree::new(SceneId(1003));
        assert!(crate::test_support::render_scene_to_gpu_target(
            &mut cpu,
            &tree,
            &FrameEvalContext::default(),
            [8, 8],
            &view,
            wgpu::TextureFormat::Rgba8Unorm,
            &mut enc,
        )
        .is_err());
    }
}
