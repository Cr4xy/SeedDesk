use super::*;
#[path = "rendering/managed.rs"]
pub(super) mod managed;
use managed::SceneTexture;
#[path = "rendering/client_shm_damage.rs"]
pub(in crate::compositor) mod client_shm_damage;
#[path = "rendering/color_encoding.rs"]
pub(super) mod color_encoding;
#[path = "rendering/cursor_lut.rs"]
pub(in crate::compositor) mod cursor_lut;
#[path = "rendering/daemon_host.rs"]
pub(in crate::compositor) mod daemon_host;
#[path = "rendering/daemon_upload.rs"]
pub(in crate::compositor) mod daemon_upload;
#[path = "rendering/linear.rs"]
pub(super) mod linear;
#[path = "rendering/render_mode.rs"]
pub(in crate::compositor) mod render_mode;

#[path = "rendering/gpu.rs"]
mod gpu;
pub(super) use gpu::*;
#[path = "rendering/color.rs"]
mod color;
pub(super) use color::*;
#[path = "rendering/bend.rs"]
mod bend;
pub(super) use bend::*;
#[path = "rendering/art_parts.rs"]
mod art_parts;
#[path = "rendering/shell_boxes.rs"]
mod shell_boxes;
use crate::desktop_protocol::{LayerLevel, ParticleLayer};
use art_parts::*;
use shell_boxes::*;
use smithay::backend::renderer::gles::GlesPixelProgram;

pub(super) const SUPPORTED_FORMATS: &[Fourcc] = &[Fourcc::Argb8888, Fourcc::Xrgb8888];
/// The pixel format a screen capture is rendered into and read back as. Its
/// bytes arrive in memory as red, green, blue, alpha, which is the order every
/// image encoder in this repository expects.
pub(super) const SUPPORTED_CAPTURE_FORMAT: Fourcc = Fourcc::Abgr8888;
/// GLES 2 default mediump texture coordinates lose sub-pixel precision on large displays; use highp
/// for pixel-grid shell art.
const RETAINED_SHELL_TEXTURE_SHADER: &str = r#"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;
varying float v_shade;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

void main() {
    vec4 color = texture2D(tex, v_coords);

#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0) * alpha;
#else
    color = color * alpha;
#endif

    // A bent run's shading, toward black or white; nothing unbent.
    if (v_shade != 0.0)
        color.rgb = mix(color.rgb, vec3(v_shade < 0.0 ? color.a : 0.0), abs(v_shade));

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}"#;

/// The name a capture reaching across displays is recorded under, where a
/// capture of one screen records that screen's own name. It is the desktop
/// itself that was copied, and no display can claim the picture.
pub(super) const SPANNING_CAPTURE_NAME: &str = "desktop";
pub(super) type Allocator = GbmAllocator<DrmDeviceFd>;
pub(super) type Exporter = GbmFramebufferExporter<DrmDeviceFd>;
pub(super) type ManagedOutput = DrmOutput<Allocator, Exporter, FrameSubmission, DrmDeviceFd>;

/// Client presentation feedback owned by a queued KMS frame; `Drop` discards it exactly once across
/// queue failures, output removal, and session release when no page-flip completes.
#[derive(Debug)]
pub(super) struct FrameSubmission {
    pub(super) observation: Option<frame_observation::FrameObservationToken>,
    pub(super) output_color: Option<OutputColorSubmission>,
    pub(super) color_state_revision: u64,
    pub(super) source_domain: Option<Uuid>,
    /// The display ran with adaptive sync for this frame, so its refresh
    /// period is a ceiling rather than a fixed cadence.
    pub(super) variable_refresh: bool,
    pub(super) tearing: bool,
    presentation: OutputPresentationFeedback,
    feedbacks: u64,
    output_key: String,
    /// Held until page flip because Smithay signals buffer release when the last SurfaceBuffer
    /// clone drops.
    client_buffers: Vec<SurfaceBuffer>,
}

/// Single interpretation of a raw DRM vblank `u32` delta; prevents past divergence where
/// presentation sequence vs. cadence measurement disagreed on repeated or wrapped/reset counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RawVblankAdvance {
    Forward(u32),
    /// Repeated raw counter on a real flip: `wp_presentation` must still advance its frame number,
    /// but the counter is not tracking refreshes so cadence measurement must ignore it.
    Repeated,
    /// The counter went backwards far enough that no wrap explains it: a
    /// driver reset or a mode change restarted it. Nothing can be measured
    /// across that, only a new baseline taken.
    Restarted,
}

/// Classifies a 32-bit vblank counter delta via wrapping subtraction; deltas above `i32::MAX` (~5
/// months at 165 Hz) are treated as backward driver resets rather than wraps.
pub(super) const fn raw_vblank_advance(previous: u32, sequence: u32) -> RawVblankAdvance {
    match sequence.wrapping_sub(previous) {
        0 => RawVblankAdvance::Repeated,
        advance if advance <= i32::MAX as u32 => RawVblankAdvance::Forward(advance),
        _ => RawVblankAdvance::Restarted,
    }
}

/// Extends the kernel's 32-bit vblank counter to a monotonic 64-bit `wp_presentation` sequence;
/// missing metadata, repeated values, or counter resets advance by 1 (excluded from `FlipCadence`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PresentationSequence {
    last: Option<u64>,
    last_raw: Option<u32>,
}

impl PresentationSequence {
    pub(super) fn extend(&mut self, raw: Option<u32>) -> u64 {
        let Some(raw) = raw else {
            let extended = self.last.map_or(0, |last| last.saturating_add(1));
            self.last = Some(extended);
            // A later raw counter cannot be measured from one that preceded
            // these synthetic ticks without counting the same flips twice.
            self.last_raw = None;
            return extended;
        };
        let extended = match (self.last, self.last_raw) {
            (Some(last), Some(last_raw)) => {
                let advance = match raw_vblank_advance(last_raw, raw) {
                    RawVblankAdvance::Forward(advance) => u64::from(advance),
                    RawVblankAdvance::Repeated | RawVblankAdvance::Restarted => 1,
                };
                last.saturating_add(advance)
            }
            (Some(last), None) => last.saturating_add(1).max(u64::from(raw)),
            (None, _) => u64::from(raw),
        };
        self.last = Some(extended);
        self.last_raw = Some(raw);
        extended
    }
}

pub(super) fn presentation_event(
    metadata: Option<smithay::backend::drm::DrmEventMetadata>,
    fallback: SmithayTime<Monotonic>,
    sequence: u64,
) -> (SmithayTime<Monotonic>, u64, wp_presentation_feedback::Kind) {
    let mut flags =
        wp_presentation_feedback::Kind::Vsync | wp_presentation_feedback::Kind::HwCompletion;
    let time = match metadata {
        Some(metadata) => match metadata.time {
            smithay::backend::drm::DrmEventTime::Monotonic(time) => {
                flags |= wp_presentation_feedback::Kind::HwClock;
                SmithayTime::<Monotonic>::from(time)
            }
            smithay::backend::drm::DrmEventTime::Realtime(_) => fallback,
        },
        None => fallback,
    };
    (time, sequence, flags)
}

impl FrameSubmission {
    fn new(
        presentation: OutputPresentationFeedback,
        feedbacks: u64,
        output_key: String,
        client_buffers: Vec<SurfaceBuffer>,
    ) -> Self {
        Self {
            observation: None,
            output_color: None,
            color_state_revision: 0,
            source_domain: None,
            variable_refresh: false,
            tearing: false,
            presentation,
            feedbacks,
            output_key,
            client_buffers,
        }
    }

    /// Completes an explicitly rendered software frame. No hardware clock,
    /// scanout, or vblank is claimed by this test-owned presentation.
    #[cfg(test)]
    pub(super) fn presented_offscreen(mut self, sequence: u64) -> Vec<SurfaceBuffer> {
        self.presentation.presented(
            SmithayTime::<Monotonic>::from(crate::clock::behaviour_monotonic()),
            Refresh::Unknown,
            sequence,
            wp_presentation_feedback::Kind::empty(),
        );
        self.feedbacks = 0;
        std::mem::take(&mut self.client_buffers)
    }

    /// wp_presentation advertises CLOCK_MONOTONIC; never relabel kernel realtime timestamps as
    /// monotonic (sample receipt time and omit HW_CLOCK).
    pub(super) fn presented(
        mut self,
        metadata: Option<smithay::backend::drm::DrmEventMetadata>,
        sequence: u64,
        refresh: Duration,
    ) -> Vec<SurfaceBuffer> {
        let (time, sequence, mut flags) = presentation_event(
            metadata,
            SmithayTime::<Monotonic>::from(crate::clock::behaviour_monotonic()),
            sequence,
        );
        if self.tearing {
            flags.remove(wp_presentation_feedback::Kind::Vsync);
        }
        let refresh = if self.variable_refresh {
            Refresh::Variable(refresh)
        } else {
            Refresh::fixed(refresh)
        };
        self.presentation.presented(time, refresh, sequence, flags);
        performance::recorder().count(Counter::PresentationFeedbackPresented, self.feedbacks);
        record_output_count(
            &self.output_key,
            "presentation_feedback_presented",
            self.feedbacks,
        );
        self.feedbacks = 0;
        std::mem::take(&mut self.client_buffers)
    }
}

impl Drop for FrameSubmission {
    fn drop(&mut self) {
        if self.feedbacks == 0 {
            return;
        }
        performance::recorder().count(Counter::PresentationFeedbackDiscarded, self.feedbacks);
        record_output_count(
            &self.output_key,
            "presentation_feedback_discarded",
            self.feedbacks,
        );
    }
}

pub(super) fn record_output_count(output_key: &str, name: &str, amount: u64) {
    if amount == 0 {
        return;
    }
    performance::recorder().record_keyed(
        KeyedGroup::Output,
        &format!("{output_key}.{name}"),
        amount,
        0,
        0,
    );
}

pub(super) fn record_surface_counter(counter: Counter, output_key: Option<&str>) {
    performance::recorder().increment(counter);
    if let Some(output_key) = output_key {
        record_output_count(output_key, counter.name(), 1);
    }
}

render_elements! {
    pub(super) SeedDeskRenderElement<=GlesRenderer>;
    Window=WindowSurfaceRenderElement,
    Art=ShellArtRenderElement,
    Cursor=CursorPlaneRenderElement,
    Solid=SolidColorRenderElement,
    Gpu=GpuRenderElement,
    Presented=PresentedWindowElement,
    Layer=PresentedArtElement,
    Inlay=CropRenderElement<WindowSurfaceRenderElement>,
    Fitted=CropRenderElement<RescaleRenderElement<WindowSurfaceRenderElement>>,
    FittedOverlay=RescaleRenderElement<WindowSurfaceRenderElement>,
    Daemon=daemon_upload::DaemonFrameElement,
}

/// Client surface element timed during draw; pairing this with `ShellArtRenderElement` draw spans
/// lets frame profiling separate Smithay renderer bookkeeping from GPU drawing.
#[derive(Debug)]
pub struct WindowSurfaceRenderElement {
    surface: WaylandSurfaceRenderElement<GlesRenderer>,
    /// The filter this surface's pixels are sampled through when it is drawn
    /// scaled, and nothing to leave that to the renderer, which blends them.
    filter: Option<TextureFilter>,
    managed: Option<managed::ManagedSurface>,
    /// Suppresses declared opaque regions so client cursor surfaces never
    /// occlude or discard underlying surfaces whether drawn or withheld.
    no_opaque_regions: bool,
}

impl WindowSurfaceRenderElement {
    fn filtered(self, filter: Option<TextureFilter>) -> Self {
        Self { filter, ..self }
    }

    /// Draws via the effect's linear shader on the color-managed linear path or its standard shader
    /// elsewhere; solid-color or unimported surfaces fall back to unmodified drawing.
    pub(super) fn draw_through_effect(
        &self,
        frame: &mut <GlesRenderer as RendererSuper>::Frame<'_, '_>,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
        damage: &[SmithayRectangle<i32, Physical>],
        programs: &WindowEffectPrograms,
        uniforms: Vec<smithay::backend::renderer::gles::Uniform<'static>>,
    ) -> Result<(), <GlesRenderer as RendererSuper>::Error> {
        let _span = record_draw(damage);
        if let Some(managed::ManagedSurface::Texture(
            SceneTexture::Linear { working, context },
            _,
        )) = &self.managed
        {
            return context.pipeline.draw_working_through(
                &programs.linear,
                &uniforms,
                working,
                frame,
                src,
                dst,
                damage,
                self.surface.transform(),
                self.surface.alpha(),
            );
        }
        frame.override_default_tex_program(programs.encoded.clone(), uniforms);
        let drawn = RenderElement::<GlesRenderer>::draw(self, frame, src, dst, damage, &[]);
        frame.clear_tex_program_override();
        drawn
    }

    /// The size of the texture this surface is drawn from, in its texels,
    /// where it is drawn from one the default texture program samples.
    pub(super) fn texture_size(&self) -> Option<SmithaySize<i32, BufferCoord>> {
        use smithay::backend::renderer::Texture as _;
        if let Some(managed) = &self.managed {
            return match managed {
                managed::ManagedSurface::Texture(SceneTexture::Encoded { native, .. }, _) => {
                    Some(native.size())
                }
                managed::ManagedSurface::Texture(SceneTexture::Linear { working, .. }, _) => {
                    Some(working.size())
                }
                _ => None,
            };
        }
        match self.surface.texture() {
            smithay::backend::renderer::element::surface::WaylandSurfaceTexture::Texture(
                texture,
            ) => Some(texture.size()),
            smithay::backend::renderer::element::surface::WaylandSurfaceTexture::SolidColor(_) => {
                None
            }
        }
    }
}

impl From<WaylandSurfaceRenderElement<GlesRenderer>> for WindowSurfaceRenderElement {
    fn from(surface: WaylandSurfaceRenderElement<GlesRenderer>) -> Self {
        Self {
            surface,
            filter: None,
            managed: None,
            no_opaque_regions: false,
        }
    }
}

impl From<WaylandSurfaceRenderElement<GlesRenderer>> for SeedDeskRenderElement {
    fn from(surface: WaylandSurfaceRenderElement<GlesRenderer>) -> Self {
        Self::Window(surface.into())
    }
}

// Forward all Element methods including defaulted ones (e.g. transform), or wrapped surfaces scan
// out with wrong defaults.
impl Element for WindowSurfaceRenderElement {
    fn id(&self) -> &Id {
        self.surface.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.managed
            .as_ref()
            .and_then(managed::ManagedSurface::commit)
            .unwrap_or_else(|| self.surface.current_commit())
    }

    fn location(&self, scale: SmithayScale<f64>) -> SmithayPoint<i32, Physical> {
        self.surface.location(scale)
    }

    fn src(&self) -> SmithayRectangle<f64, BufferCoord> {
        self.surface.src()
    }

    fn transform(&self) -> Transform {
        self.surface.transform()
    }

    fn geometry(&self, scale: SmithayScale<f64>) -> SmithayRectangle<i32, Physical> {
        self.surface.geometry(scale)
    }

    fn damage_since(
        &self,
        scale: SmithayScale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if let Some(managed) = &self.managed {
            if commit == Some(self.current_commit()) {
                return DamageSet::default();
            }
            if let Some(native) = managed.native_damage_commit(commit) {
                return self.surface.damage_since(scale, Some(native));
            }
            return DamageSet::from_slice(&[SmithayRectangle::from_size(
                self.geometry(scale).size,
            )]);
        }
        self.surface.damage_since(scale, commit)
    }

    fn opaque_regions(&self, scale: SmithayScale<f64>) -> OpaqueRegions<i32, Physical> {
        if self.no_opaque_regions {
            return OpaqueRegions::default();
        }
        self.surface.opaque_regions(scale)
    }

    fn alpha(&self) -> f32 {
        self.surface.alpha()
    }

    fn kind(&self) -> Kind {
        self.surface.kind()
    }
}

impl RenderElement<GlesRenderer> for WindowSurfaceRenderElement {
    fn draw(
        &self,
        frame: &mut <GlesRenderer as RendererSuper>::Frame<'_, '_>,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
        damage: &[SmithayRectangle<i32, Physical>],
        opaque_regions: &[SmithayRectangle<i32, Physical>],
    ) -> Result<(), <GlesRenderer as RendererSuper>::Error> {
        gpu::timed(performance::GpuPass::Windows, || {
            let _span = record_draw(damage);
            if let Some(managed) = &self.managed {
                return match managed {
                    managed::ManagedSurface::Texture(texture, _) => texture.draw(
                        frame,
                        src,
                        dst,
                        damage,
                        opaque_regions,
                        self.surface.transform(),
                        self.surface.alpha(),
                        self.filter,
                    ),
                    managed::ManagedSurface::Solid(color, _) => frame.draw_solid(
                        dst,
                        damage,
                        smithay::backend::renderer::Color32F::from(*color) * self.surface.alpha(),
                    ),
                    managed::ManagedSurface::Unavailable => {
                        Err(smithay::backend::renderer::gles::GlesError::FramebufferBindingError)
                    }
                };
            }
            let draw = |frame: &mut <GlesRenderer as RendererSuper>::Frame<'_, '_>| {
                RenderElement::<GlesRenderer>::draw(
                    &self.surface,
                    frame,
                    src,
                    dst,
                    damage,
                    opaque_regions,
                )
            };
            match self.filter {
                Some(filter) => frame.with_texture_filter(filter, draw),
                None => draw(frame),
            }
        })
    }

    /// Return None when filtered or managed to opt out of direct scanout, since display planes use
    /// their own hardware filter.
    fn underlying_storage(&self, renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        if self.filter.is_some() || self.managed.is_some() {
            return None;
        }
        self.surface.underlying_storage(renderer)
    }
}

/// Preserve surface identity until committed nominal metadata has been attached.
/// Traversal matches Smithay's view-offset/visibility/painter order, including
/// synchronized subsurface current state. Import remains Smithay's native path.
pub(in crate::compositor) fn source_elements_from_surface_tree<
    E: From<WindowSurfaceRenderElement>,
>(
    renderer: &mut GlesRenderer,
    surface: &WlSurface,
    location: impl Into<SmithayPoint<i32, Physical>>,
    scale: impl Into<SmithayScale<f64>>,
    alpha: f32,
    kind: Kind,
) -> Vec<E> {
    use smithay::wayland::compositor::TraversalAction;
    let location = location.into();
    let scale = scale.into();
    if !managed::active() {
        let native: Vec<WindowSurfaceRenderElement> =
            render_elements_from_surface_tree(renderer, surface, location, scale, alpha, kind);
        return native.into_iter().map(E::from).collect();
    }
    let location = location.to_f64();
    let mut elements = Vec::new();
    compositor::with_surface_tree_downward(
        surface,
        location,
        |_, states, location| {
            let mut location = *location;
            if let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() {
                if let Some(view) = data.lock().unwrap().view() {
                    location += view.offset.to_f64().to_physical(scale);
                    return TraversalAction::DoChildren(location);
                }
            }
            TraversalAction::SkipChildren
        },
        |surface, states, location| {
            let mut location = *location;
            let view = states
                .data_map
                .get::<RendererSurfaceStateUserData>()
                .and_then(|data| data.lock().unwrap().view());
            if let Some(view) = view {
                location += view.offset.to_f64().to_physical(scale);
                // Smithay folds the alpha modifier into element opacity; decode intrinsic buffer
                // alpha only and apply opacity once on draw.
                match WaylandSurfaceRenderElement::from_surface(
                    renderer, surface, states, location, alpha, kind,
                ) {
                    Ok(Some(element)) => {
                        let mut wrapped = WindowSurfaceRenderElement::from(element);
                        if let Some(context) = managed::current() {
                            wrapped.managed = Some(
                                context
                                    .surface(renderer, surface, states, &wrapped.surface)
                                    .unwrap_or_else(|error| {
                                        managed::content_failed(&error);
                                        warn!(event="source_color_unavailable",%error);
                                        managed::ManagedSurface::Unavailable
                                    }),
                            );
                        }
                        elements.push(wrapped.into());
                    }
                    Ok(None) => {}
                    Err(error) => {
                        managed::content_failed(&error);
                        warn!(event="surface_import_failed",%error);
                    }
                }
            }
        },
        |_, _, _| true,
    );
    elements
}

#[must_use]
fn record_draw(damage: &[SmithayRectangle<i32, Physical>]) -> performance::DrawSpan {
    let recorder = performance::recorder();
    recorder.increment(Counter::RenderDraws);
    recorder.count(Counter::RenderPixelsDrawn, damage_pixels(damage));
    performance::draw_span()
}

/// Sums disjoint renderer damage areas in device pixels; clamps negative `Size` dimensions to zero
/// because Smithay only `debug_assert`s non-negativity and release builds would wrap to huge `u64`
/// values.
#[must_use]
pub(super) fn damage_pixels(damage: &[SmithayRectangle<i32, Physical>]) -> u64 {
    damage
        .iter()
        .map(|rectangle| {
            u64::try_from(rectangle.size.w)
                .unwrap_or(0)
                .saturating_mul(u64::try_from(rectangle.size.h).unwrap_or(0))
        })
        .sum()
}

/// Minimum device-pixel area (`1024`) to declare an opaque region (soundness only requires
/// under-approximating): filters out anti-aliased glyph runs (at most a few hundred pixels) while
/// keeping real shell surfaces.
const MIN_OCCLUDING_RUN_AREA: i64 = 1024;

/// Caps per-output opaque regions at `64` (allocated front-to-back) to bound damage-splitting work
/// on background elements so frame composition stays linear.
pub(super) const MAX_OCCLUDING_RUNS: usize = 64;

/// Minimum overlap area (`1024` device pixels) before a moved run splits into changed-edge bands
/// (up to 4 rects): avoids multiplying damage rects for small runs like the ~100-run cursor arrow.
const MIN_SPLIT_RUN_OVERLAP: i64 = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ShellRun {
    pub(super) rectangle: SmithayRectangle<i32, Physical>,
    pub(super) rgba: [u8; 4],
}

/// Immutable image placement in output device pixels; `solid_runs_before` indexes the filtered
/// per-output solid-run list (after omitting other displays) to preserve front-to-back order.
#[derive(Clone, Debug)]
pub(super) struct ShellRaster {
    pub(super) solid_runs_before: usize,
    pub(super) rectangle: SmithayRectangle<i32, Physical>,
    pub(super) image: Arc<RasterImage>,
}

impl PartialEq for ShellRaster {
    fn eq(&self, other: &Self) -> bool {
        self.solid_runs_before == other.solid_runs_before
            && self.rectangle == other.rectangle
            && self.image.id == other.image.id
    }
}

impl Eq for ShellRaster {}

/// Content-addressed raster cache bounds (`2048` textures, protocol limit + 64 MiB) intentionally
/// exceed one-state bounds to keep recent clocks/titles across frames without leaking GPU memory.
const MAX_CACHED_RASTER_TEXTURES: usize = 2048;
const MAX_CACHED_RASTER_TEXTURE_BYTES: usize =
    crate::desktop_protocol::MAX_DESKTOP_RASTER_BYTES + 64 * 1024 * 1024;

#[derive(Debug)]
struct CachedRasterTexture {
    texture: SceneTexture,
    bytes: usize,
    used_at: u64,
}

#[derive(Debug, Default)]
pub(super) struct RasterTextureCache {
    textures: HashMap<String, CachedRasterTexture>,
    bytes: usize,
    clock: u64,
    generation_assets: Vec<SceneTexture>,
    source_paths_prepared: bool,
    pub(super) gpu: GpuPrograms,
    pub(super) managed: managed::ManagedRenderer,
    pub(super) output_colors: OutputColorPrograms,
    /// One renderer-scoped program shared by every retained shell texture.
    /// A failed compilation is remembered too: those displays then use the
    /// existing direct-solid fallback instead of retrying every frame.
    retained_program: Option<GlesTexProgram>,
    retained_program_unavailable: bool,
}

pub(in crate::compositor) struct SourceResourceCheckpoint {
    managed: managed::ManagedCheckpoint,
    assets: Vec<SceneTexture>,
    paths_prepared: bool,
}

impl RasterTextureCache {
    pub(in crate::compositor) fn source_checkpoint(&self) -> SourceResourceCheckpoint {
        SourceResourceCheckpoint {
            managed: self.managed.checkpoint(),
            assets: self.generation_assets.clone(),
            paths_prepared: self.source_paths_prepared,
        }
    }
    pub(in crate::compositor) fn rollback_source_resources(
        &mut self,
        checkpoint: SourceResourceCheckpoint,
    ) {
        self.managed.rollback(checkpoint.managed);
        self.generation_assets = checkpoint.assets;
        self.source_paths_prepared = checkpoint.paths_prepared;
    }
    /// Cold upload and allocation admission for the exact candidate's shell
    /// partitions. Empty output layers cost no target; equal-grid candidates
    /// reuse native storage once accepted.
    pub(in crate::compositor) fn prepare_generation_sources(
        &mut self,
        renderer: &mut GlesRenderer,
        state: &DesktopState,
        grids: &[scene::OutputGrid],
    ) -> Result<()> {
        if !self.source_management_ready() {
            return Ok(());
        }
        let _scope = self.managed.enter(renderer)?;
        let mut assets = Vec::new();
        for raster in state
            .scene_rasters
            .iter()
            .chain(&state.background_rasters)
            .chain(&state.capture_scene_rasters)
            .chain(&state.appearance.unmagnified.rasters)
        {
            assets.push(self.texture(renderer, &raster.image)?);
        }
        let foreground = if state.appearance.scene_plane == ScenePlane::Exclusive {
            &[]
        } else {
            state.appearance.foreground.as_slice()
        };
        let mut sizes: Vec<(SmithaySize<i32, BufferCoord>, usize)> = Vec::new();
        for grid in grids {
            // Counted from the declared scene itself: composing art nothing
            // will draw would report its whole area as damage.
            let count = kept_textures(
                &state.scene,
                &state.scene_rasters,
                &state.appearance.gpu_scene.scene_boxes,
                &state.appearance.gpu_scene.scene_backdrops,
                &state.appearance.gpu_scene.scene_presentations,
                *grid,
            ) + kept_textures(
                &state.background,
                &state.background_rasters,
                &[],
                &[],
                &[],
                *grid,
            ) + kept_textures(foreground, &[], &[], &[], &[], *grid);
            let size = (grid.device_width, grid.device_height).into();
            if let Some((_, total)) = sizes.iter_mut().find(|(s, _)| *s == size) {
                *total += count;
            } else {
                sizes.push((size, count));
            }
        }
        self.managed.prepare_shell(renderer, &sizes)?;
        self.generation_assets = assets;
        self.source_paths_prepared = true;
        Ok(())
    }
    /// Cold readiness covers all native programs used by current physical,
    /// retained shell, public capture and encoded-domain effect paths. Scene
    /// grid admission is completed separately before an output is adopted.
    pub(in crate::compositor) fn prepare_source_management(
        &mut self,
        renderer: &mut GlesRenderer,
        scene: &GpuScene,
    ) -> Result<()> {
        let newly_ready = !self.managed.ready();
        self.managed.prepare(renderer)?;
        let _scope = self.managed.preparation_scope(renderer)?;
        self.gpu.prepare(
            renderer,
            scene,
            scene.effect.as_ref().map(|e| e.source.as_str()),
        )?;
        ensure!(
            self.retained_program(renderer)?.is_some(),
            "retained shell sampling is unavailable"
        );
        if newly_ready {
            self.textures.clear();
            self.bytes = 0;
        }
        self.managed.enable();
        Ok(())
    }
    pub(in crate::compositor) fn source_paths_ready(&self) -> bool {
        self.source_paths_prepared && self.managed.ready()
    }
    pub(in crate::compositor) fn source_management_ready(&self) -> bool {
        self.managed.ready()
    }
    pub(in crate::compositor) fn require_source_management(&mut self) -> bool {
        self.managed.require()
    }

    fn retained_program(&mut self, renderer: &mut GlesRenderer) -> Result<Option<GlesTexProgram>> {
        if let Some(program) = self.retained_program.as_ref() {
            return Ok(Some(program.clone()));
        }
        if self.retained_program_unavailable {
            return Ok(None);
        }
        match gpu::compiled(performance::GpuProgramKind::RetainedShell, || {
            renderer.compile_custom_texture_shader(RETAINED_SHELL_TEXTURE_SHADER, &[])
        }) {
            Ok(program) => {
                self.retained_program = Some(program.clone());
                Ok(Some(program))
            }
            Err(error) => {
                self.retained_program_unavailable = true;
                Err(error).context("compile the retained shell texture shader")
            }
        }
    }

    fn texture(
        &mut self,
        renderer: &mut GlesRenderer,
        image: &RasterImage,
    ) -> Result<SceneTexture> {
        self.clock = self.clock.wrapping_add(1);
        if self
            .textures
            .get(&image.id)
            .is_some_and(|cached| !cached.texture.matches_current_domain())
        {
            if let Some(removed) = self.textures.remove(&image.id) {
                self.bytes = self.bytes.saturating_sub(removed.bytes);
            }
        }
        if let Some(cached) = self.textures.get_mut(&image.id) {
            cached.used_at = self.clock;
            return Ok(cached.texture.clone());
        }
        let size = SmithaySize::<i32, BufferCoord>::from((
            i32::try_from(image.width).context("raster width fits the renderer")?,
            i32::try_from(image.height).context("raster height fits the renderer")?,
        ));
        let mut uploaded = managed::upload_srgb(renderer, &image.pixels, size);
        while uploaded.is_err() && !self.textures.is_empty() {
            let oldest = self
                .textures
                .iter()
                .min_by_key(|(_, cached)| cached.used_at)
                .map(|(id, _)| id.clone())
                .unwrap();
            let before = managed::retained_payload();
            if let Some(removed) = self.textures.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(removed.bytes);
            }
            if managed::retained_payload() < before {
                uploaded = managed::upload_srgb(renderer, &image.pixels, size);
            }
        }
        let texture = uploaded.context("upload and decode a generation raster image")?;
        let bytes = texture.bytes();
        self.bytes = self.bytes.saturating_add(bytes);
        self.textures.insert(
            image.id.clone(),
            CachedRasterTexture {
                texture: texture.clone(),
                bytes,
                used_at: self.clock,
            },
        );
        while self.textures.len() > MAX_CACHED_RASTER_TEXTURES
            || self.bytes > MAX_CACHED_RASTER_TEXTURE_BYTES
        {
            let Some(oldest) = self
                .textures
                .iter()
                .min_by_key(|(_, cached)| cached.used_at)
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            if let Some(removed) = self.textures.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(removed.bytes);
            }
        }
        Ok(texture)
    }

    pub(super) fn discard(&mut self, image_ids: &[String]) {
        for image_id in image_ids {
            if let Some(removed) = self.textures.remove(image_id) {
                self.bytes = self.bytes.saturating_sub(removed.bytes);
            }
        }
    }
}

/// Caps shell damage to `32` rects per output: GPU overfill from merging gaps is cheap, whereas
/// many rects multiply single-threaded Smithay sorting, scissoring, buffer-age tracking, and
/// occlusion cutting.
pub(super) const MAX_SCENE_DAMAGE_RECTS: usize = 32;

/// Coalesces damage into at most `MAX_SCENE_DAMAGE_RECTS` (over-reporting is sound); regions may
/// overlap, so callers that paint from them must call `Self::merge_overlaps` first.
#[derive(Debug, Default)]
pub(super) struct DamageRegions {
    regions: Vec<SmithayRectangle<i32, Physical>>,
    /// The region the last rectangle went into. Runs arrive in the scene's own
    /// order, which is the order a generation lays out a line of text, so the
    /// next rectangle almost always belongs with the previous one.
    recent: usize,
}

impl DamageRegions {
    fn clear(&mut self) {
        self.regions.clear();
        self.recent = 0;
    }

    /// Adds or merges a damage rect; drops non-positive `Size` rects because Smithay only
    /// `debug_assert`s non-negativity and merging negative sizes would drag a region past its
    /// origin.
    pub(super) fn add(&mut self, rectangle: SmithayRectangle<i32, Physical>) {
        if rectangle.size.w <= 0 || rectangle.size.h <= 0 {
            return;
        }
        let area = region_area(rectangle);
        if let Some(recent) = self.regions.get(self.recent).copied() {
            if merge_cost(recent, rectangle) <= area {
                self.regions[self.recent] = recent.merge(rectangle);
                return;
            }
        }
        let cheapest = self
            .regions
            .iter()
            .enumerate()
            .min_by_key(|(_, region)| merge_cost(**region, rectangle));
        if let Some((index, region)) = cheapest.map(|(index, region)| (index, *region)) {
            if merge_cost(region, rectangle) <= area || self.regions.len() >= MAX_SCENE_DAMAGE_RECTS
            {
                self.regions[index] = region.merge(rectangle);
                self.recent = index;
                return;
            }
        }
        self.recent = self.regions.len();
        self.regions.push(rectangle);
    }

    /// Repainting through overlapping damage rects double-blends translucent anti-aliased runs in
    /// retained textures; coalesce into disjoint regions first.
    pub(super) fn merge_overlaps(&mut self) {
        // Repeats until fixed point because merging two boxes can make the union overlap an
        // earlier-skipped region; bounded by region count since each merge removes one.
        let mut merging = true;
        while merging {
            merging = false;
            let mut index = 0;
            while index < self.regions.len() {
                let mut region = self.regions[index];
                let mut other = index + 1;
                while other < self.regions.len() {
                    if region.overlaps(self.regions[other]) {
                        region = region.merge(self.regions[other]);
                        // The region swapped into `other` has not been compared
                        // against this one yet, so the index stays where it is.
                        self.regions.swap_remove(other);
                        merging = true;
                    } else {
                        other += 1;
                    }
                }
                self.regions[index] = region;
                index += 1;
            }
        }
        // Which region the last rectangle went into no longer means anything
        // once the list has been reshaped under it.
        self.recent = 0;
    }

    pub(super) fn clip_to(&mut self, bounds: SmithayRectangle<i32, Physical>) {
        self.regions
            .retain_mut(|region| match region.intersection(bounds) {
                Some(inside) => {
                    *region = inside;
                    true
                }
                None => false,
            });
        self.recent = 0;
    }

    fn is_empty(&self) -> bool {
        self.regions.is_empty()
    }

    pub(super) fn as_slice(&self) -> &[SmithayRectangle<i32, Physical>] {
        &self.regions
    }
}

/// Extra pixel area added by merging `rectangle` into `region`; uses saturating math so an
/// overflowing union is never treated as a cheap merge.
fn merge_cost(
    region: SmithayRectangle<i32, Physical>,
    rectangle: SmithayRectangle<i32, Physical>,
) -> i64 {
    region_area(region.merge(rectangle))
        .saturating_sub(region_area(region))
        .saturating_sub(region_area(rectangle))
        .max(0)
}

fn region_area(rectangle: SmithayRectangle<i32, Physical>) -> i64 {
    device_area(rectangle.size.w.max(0), rectangle.size.h.max(0))
}

/// Records run damage: identical-rect color changes emit once; identical-color moves with `>=
/// MIN_SPLIT_RUN_OVERLAP` overlap emit only non-overlapping bands (e.g. snipping veil edge drags
/// avoid full-screen repaints).
pub(super) fn add_run_change(changed: &mut DamageRegions, before: ShellRun, after: ShellRun) {
    if before.rectangle == after.rectangle {
        changed.add(before.rectangle);
        return;
    }
    if before.rgba == after.rgba {
        if let Some(both) = before
            .rectangle
            .intersection(after.rectangle)
            .filter(|both| region_area(*both) >= MIN_SPLIT_RUN_OVERLAP)
        {
            for rectangle in outside(before.rectangle, both)
                .into_iter()
                .chain(outside(after.rectangle, both))
            {
                changed.add(rectangle);
            }
            return;
        }
    }
    changed.add(before.rectangle);
    changed.add(after.rectangle);
}

fn add_raster_change(changed: &mut DamageRegions, before: &ShellRaster, after: &ShellRaster) {
    changed.add(before.rectangle);
    if before.rectangle != after.rectangle {
        changed.add(after.rectangle);
    }
}

/// Returns the 4 outer bands of `rectangle` not covered by `inside` (precondition: `inside` is
/// wholly within `rectangle`); empty bands are dropped by `DamageRegions::add`.
pub(super) fn outside(
    rectangle: SmithayRectangle<i32, Physical>,
    inside: SmithayRectangle<i32, Physical>,
) -> [SmithayRectangle<i32, Physical>; 4] {
    let band = |x: i32, y: i32, right: i32, bottom: i32| {
        SmithayRectangle::new(
            SmithayPoint::<i32, Physical>::from((x, y)),
            SmithaySize::<i32, Physical>::from((
                right.saturating_sub(x).max(0),
                bottom.saturating_sub(y).max(0),
            )),
        )
    };
    let left = rectangle.loc.x;
    let top = rectangle.loc.y;
    let right = left.saturating_add(rectangle.size.w);
    let bottom = top.saturating_add(rectangle.size.h);
    let inside_left = inside.loc.x;
    let inside_top = inside.loc.y;
    let inside_right = inside_left.saturating_add(inside.size.w);
    let inside_bottom = inside_top.saturating_add(inside.size.h);
    [
        band(left, top, right, inside_top),
        band(left, inside_bottom, right, bottom),
        band(left, inside_top, inside_left, inside_bottom),
        band(inside_right, inside_top, right, inside_bottom),
    ]
}

/// Identifies which shell art layer `ShellArtState` holds; batched identically and separated so
/// cursor motion metrics do not swamp desktop repaint metrics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellArtRole {
    Scene,
    Cursor,
    /// A raster-only held frame used while an offscreen crop is composed.
    HeldDesktop,
    /// Generation art drawn unmagnified over a magnified display.
    Unmagnified,
}

/// Retained per-output, per-role shell state across frames; collapsing cursor/scene runs into one
/// renderer element avoids Smithay's per-element culling, caching, and cursor scanout/FB export
/// overhead.
#[derive(Debug)]
pub(super) struct ShellArtState {
    id: Id,
    role: ShellArtRole,
    pub(super) damage: DamageBag<i32, Physical>,
    /// Shared via `Arc` to avoid copying thousands of runs on every frame handed to the renderer.
    pub(super) runs: Arc<[ShellRun]>,
    /// Immutable images interleaved with `runs` by each placement's insertion
    /// point. Kept separately so solid runs retain their compact, copyable
    /// representation and image bytes are shared by address.
    pub(super) rasters: Arc<[ShellRaster]>,
    /// The list the next scene is built into, kept so that composing a frame
    /// allocates nothing. Always empty between frames.
    pending: Vec<ShellRun>,
    pending_rasters: Vec<ShellRaster>,
    boxes: Arc<[ShellBox]>,
    declared_boxes: Vec<crate::desktop_protocol::SceneBox>,
    pending_boxes: Vec<ShellBox>,
    box_program: Option<GlesPixelProgram>,
    declared_backdrops: Vec<crate::desktop_protocol::SceneBackdrop>,
    declared_presentations: Vec<crate::desktop_protocol::ScenePresentation>,
    /// Part of the cache key even if the generation has not repainted.
    hidden_decorations: Vec<[u32; 2]>,
    /// Art split into per-texture layers at each backdrop (for blur) and animated presentation run,
    /// front to back; `self` retains only the art in front of the first cut (empty when uncut).
    layers: Vec<ArtLayer>,
    /// Device-local uploads aligned with `rasters`. A missing entry is an
    /// upload failure and falls back to drawing the image's pixels as solids.
    raster_textures: Arc<[Option<SceneTexture>]>,
    /// The rectangles the current runs differ from the previous ones in,
    /// coalesced. Kept so the merging allocates nothing per frame either.
    pub(super) changed: DamageRegions,
    painted: Option<PaintedArt>,
    /// Cache key `(composition_rev, raster_base_rev, output_grid)` avoiding recomposition on
    /// matching frames; `None` initially and for `Cursor` (driven by pointer state, not broker
    /// compositions).
    composed: Option<(u64, Option<u64>, scene::OutputGrid)>,
    /// True when a full-output immutable raster base makes the retained texture opaque despite
    /// translucent shell art; changes rebuild the texture whole rather than splicing partial
    /// damage.
    opaque_output_base: bool,
}

/// One partition behind an output's first cut: either art behind a backdrop (caching its blur until
/// background changes), an independently presented run, or art behind such a run up to the next
/// cut.
#[derive(Debug)]
pub(super) struct ArtLayer {
    pub(super) backdrop: Option<crate::desktop_protocol::SceneBackdrop>,
    pub(super) art: ShellArtState,
    pub(super) blur: BackdropCache,
    pub(super) presentation: Option<crate::desktop_protocol::ScenePresentation>,
}

/// Display-sized cached texture for one role's shell composition; changed solids/rasters render
/// into it once so frames sample a single textured quad regardless of primitive count.
#[derive(Debug)]
struct PaintedArt {
    texture: SceneTexture,
    /// Samples this exact-size device-pixel texture without reducing its
    /// coordinate precision to the renderer's default fragment precision.
    program: GlesTexProgram,
    /// What the texture was allocated for. A display that changes mode or
    /// render scale needs another one, and until it exists nothing may sample
    /// this.
    size: SmithaySize<i32, BufferCoord>,
    /// Where the texture no longer agrees with the runs. Accumulated from the
    /// same comparison that damages the display, because they are the same
    /// question asked of two surfaces.
    stale: DamageRegions,
}

/// Clip regions to texture bounds before clearing: GLES clamps negative origins to 0 without
/// shrinking size, over-clearing past the far edge.
pub(super) fn prepare_texture_repaint_damage(
    stale: &mut DamageRegions,
    size: SmithaySize<i32, Physical>,
    immutable_output_base: bool,
) {
    if immutable_output_base && !stale.is_empty() {
        stale.clear();
        stale.add(SmithayRectangle::from_size(size));
    } else {
        stale.merge_overlaps();
        stale.clip_to(SmithayRectangle::from_size(size));
    }
}

impl ShellArtState {
    fn new(role: ShellArtRole) -> Self {
        Self {
            id: Id::new(),
            role,
            damage: DamageBag::default(),
            runs: Arc::from(Vec::new()),
            rasters: Arc::from(Vec::new()),
            pending: Vec::new(),
            pending_rasters: Vec::new(),
            boxes: Arc::from(Vec::new()),
            declared_boxes: Vec::new(),
            pending_boxes: Vec::new(),
            box_program: None,
            declared_backdrops: Vec::new(),
            declared_presentations: Vec::new(),
            hidden_decorations: Vec::new(),
            layers: Vec::new(),
            raster_textures: Arc::from(Vec::new()),
            changed: DamageRegions::default(),
            painted: None,
            composed: None,
            opaque_output_base: false,
        }
    }

    pub(super) fn scene() -> Self {
        Self::new(ShellArtRole::Scene)
    }

    pub(super) fn cursor() -> Self {
        Self::new(ShellArtRole::Cursor)
    }

    pub(super) fn held_desktop() -> Self {
        Self::new(ShellArtRole::HeldDesktop)
    }

    pub(super) fn unmagnified() -> Self {
        Self::new(ShellArtRole::Unmagnified)
    }

    /// True only for `Scene`: `Cursor` (~100 runs vs. tens of thousands) moves every frame, so a
    /// per-output display-sized texture would be redrawn as often as sampled just for an arrow.
    pub(super) const fn keeps_a_texture(&self) -> bool {
        matches!(self.role, ShellArtRole::Scene)
    }

    /// Whether this role draws anything; retained textures are cleared during the preceding
    /// repaint, so an empty state leaves nothing on the output.
    pub(super) fn draws_anything(&self) -> bool {
        !self.runs.is_empty() || !self.rasters.is_empty() || !self.boxes.is_empty()
    }

    /// Composes output runs and records changed regions (adopt is order-sensitive, so swapped runs
    /// damage both rects rather than risking stale art); skips work when revision and grid match.
    pub(super) fn refresh(
        &mut self,
        scene: &[SolidSceneElement],
        rasters: &[RasterSceneElement],
        revision: u64,
        grid: scene::OutputGrid,
    ) {
        self.refresh_with_optional_raster_base(scene, rasters, revision, None, &[], &[], &[], grid);
    }

    /// Composes generation art over an immutable raster base into one retained texture so one
    /// damage history blends base and translucent overlay together when restoring damaged regions.
    pub(super) fn refresh_with_raster_base(
        &mut self,
        scene: &[SolidSceneElement],
        rasters: &[RasterSceneElement],
        revision: u64,
        base_rasters: &[RasterSceneElement],
        base_revision: u64,
        grid: scene::OutputGrid,
    ) {
        self.refresh_with_optional_raster_base(
            scene,
            rasters,
            revision,
            Some((base_rasters, base_revision)),
            &[],
            &[],
            &[],
            grid,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn refresh_with_optional_raster_base(
        &mut self,
        scene: &[SolidSceneElement],
        rasters: &[RasterSceneElement],
        revision: u64,
        base: Option<(&[RasterSceneElement], u64)>,
        boxes: &[crate::desktop_protocol::SceneBox],
        backdrops: &[crate::desktop_protocol::SceneBackdrop],
        presentations: &[crate::desktop_protocol::ScenePresentation],
        grid: scene::OutputGrid,
    ) {
        let base_revision = base.map(|(_, revision)| revision);
        if self.composed == Some((revision, base_revision, grid))
            && self.declared_boxes.as_slice() == boxes
            && self.declared_backdrops.as_slice() == backdrops
        {
            if self.declared_presentations.as_slice() == presentations {
                return;
            }
            // A run moving along its track presents the same art at another
            // place every frame: its layer is handed the new presentation and
            // nothing is composed again.
            if self.declared_presentations.len() == presentations.len()
                && self
                    .declared_presentations
                    .iter()
                    .zip(presentations)
                    .all(|(was, is)| was.solid_elements == is.solid_elements)
            {
                for layer in &mut self.layers {
                    let Some(standing) = layer.presentation.as_mut() else {
                        continue;
                    };
                    if let Some(moved) = presentations
                        .iter()
                        .find(|moved| moved.solid_elements == standing.solid_elements)
                    {
                        standing.clone_from(moved);
                    }
                }
                self.declared_presentations = presentations.to_vec();
                return;
            }
        }
        // Keep solid indices intact for raster and layer indices.
        let declared_boxes = boxes;
        let mut masked;
        let mut kept_boxes;
        let (scene, boxes) = if self.hidden_decorations.is_empty() {
            (scene, boxes)
        } else {
            masked = scene.to_vec();
            for &[start, end] in &self.hidden_decorations {
                if let Some(run) = masked.get_mut(start as usize..end as usize) {
                    for solid in run {
                        // A zero-width rectangle inside the display still
                        // rounds up to one device pixel on the scene grid.
                        solid.rgba = [0; 4];
                    }
                }
            }
            kept_boxes = boxes.to_vec();
            kept_boxes.retain(|placed| {
                !self
                    .hidden_decorations
                    .iter()
                    .any(|&[start, end]| (start..end).contains(&placed.solid_elements_before))
            });
            (masked.as_slice(), kept_boxes.as_slice())
        };
        let placed = placed_backdrops(backdrops, grid);
        let presented = presented_runs(presentations, scene, grid);
        if placed.is_empty() && presented.is_empty() {
            self.layers.clear();
            self.compose(scene, rasters, base, boxes, grid);
        } else {
            self.compose_layers(scene, rasters, base, boxes, &placed, &presented, grid);
        }
        self.declared_boxes = declared_boxes.to_vec();
        self.declared_backdrops = backdrops.to_vec();
        self.declared_presentations = presentations.to_vec();
        self.composed = Some((revision, base_revision, grid));
    }

    /// Cuts the art at every backdrop placed on this output and at both ends
    /// of every run presented apart: what stands in front of the first cut
    /// stays here, and each part behind it, as far as the next cut, goes to a
    /// layer of its own. A raster at a backdrop's insertion point stands in
    /// front of it and a box behind it, as the protocol orders them. A
    /// presented run holds its solids and the rasters and boxes strictly
    /// inside them; one at its start stands in front of it and one at its
    /// end behind it. At one insertion point a run's end comes first, then a
    /// backdrop, then a run's start.
    #[allow(clippy::too_many_arguments)]
    fn compose_layers(
        &mut self,
        scene: &[SolidSceneElement],
        rasters: &[RasterSceneElement],
        base: Option<(&[RasterSceneElement], u64)>,
        boxes: &[crate::desktop_protocol::SceneBox],
        placed: &[&crate::desktop_protocol::SceneBackdrop],
        presented: &[&crate::desktop_protocol::ScenePresentation],
        grid: scene::OutputGrid,
    ) {
        let cuts = cut_art(scene.len(), placed, presented);
        self.layers.truncate(cuts.len());
        for (index, (_, cut)) in cuts.iter().enumerate() {
            if self.layers.len() == index {
                self.layers.push(ArtLayer {
                    backdrop: None,
                    art: Self::new(ShellArtRole::Scene),
                    blur: BackdropCache::default(),
                    presentation: None,
                });
            }
            let layer = &mut self.layers[index];
            layer.backdrop = match cut {
                Cut::Backdrop(backdrop) => Some((*backdrop).clone()),
                _ => None,
            };
            layer.presentation = match cut {
                Cut::Starts(presentation) => Some((*presentation).clone()),
                _ => None,
            };
        }
        for part in 0..=cuts.len() {
            let bounds = ArtPart::between(&cuts, part);
            let start = bounds.start;
            let solids = bounds.solids(scene);
            let part_rasters = rasters
                .iter()
                .filter(|raster| bounds.holds_raster(raster.solid_elements_before as usize))
                .map(|raster| RasterSceneElement {
                    solid_elements_before: raster.solid_elements_before - start as u32,
                    ..raster.clone()
                })
                .collect::<Vec<_>>();
            let part_boxes = boxes
                .iter()
                .filter(|placement| bounds.holds_box(placement.solid_elements_before as usize))
                .map(|placement| crate::desktop_protocol::SceneBox {
                    solid_elements_before: placement.solid_elements_before - start as u32,
                    ..placement.clone()
                })
                .collect::<Vec<_>>();
            // Every run's end is a cut behind its start, so the deepest part
            // is never presented and the held picture stands still in it.
            let deepest = bounds.end.is_none();
            let art = if part == 0 {
                &mut *self
            } else {
                &mut self.layers[part - 1].art
            };
            art.compose(
                solids,
                &part_rasters,
                base.filter(|_| deepest),
                &part_boxes,
                grid,
            );
        }
    }

    /// The parts of this output's art behind its first cut, front to back.
    pub(super) fn layers(&self) -> &[ArtLayer] {
        &self.layers
    }

    fn layers_mut(&mut self) -> &mut [ArtLayer] {
        &mut self.layers
    }

    fn bounds(&self, grid: scene::OutputGrid) -> Option<SmithayRectangle<i32, Physical>> {
        let output = SmithayRectangle::<i32, Physical>::from_size(SmithaySize::from((
            grid.device_width,
            grid.device_height,
        )));
        self.runs
            .iter()
            .map(|run| run.rectangle)
            .chain(self.rasters.iter().map(|raster| raster.rectangle))
            .chain(self.boxes.iter().map(ShellBox::bounds))
            .filter_map(|rectangle| rectangle.intersection(output))
            .reduce(|union, rectangle| union.merge(rectangle))
    }

    /// Forgets the blur every backdrop placed here keeps, so the next frame
    /// blurs what stands behind each again: what keeping it saves, measured.
    #[cfg(test)]
    pub(super) fn forget_kept_blurs(&mut self) {
        for layer in &mut self.layers {
            layer.blur = BackdropCache::default();
        }
    }

    fn compose(
        &mut self,
        scene: &[SolidSceneElement],
        rasters: &[RasterSceneElement],
        base: Option<(&[RasterSceneElement], u64)>,
        boxes: &[crate::desktop_protocol::SceneBox],
        grid: scene::OutputGrid,
    ) {
        self.pending.clear();
        self.pending_rasters.clear();
        collect_scene_art(
            scene,
            rasters,
            grid,
            &mut self.pending,
            &mut self.pending_rasters,
        );
        self.pending_boxes = collect_boxes(scene, boxes, grid);
        let base_start = self.pending_rasters.len();
        if let Some((base_rasters, _)) = base {
            // Passing &[] as solids to collect_scene_art appends base rasters after all foreground
            // art in pending_rasters without copying or rewriting either protocol list.
            collect_scene_art(
                &[],
                base_rasters,
                grid,
                &mut self.pending,
                &mut self.pending_rasters,
            );
        }
        self.opaque_output_base = self.pending_rasters[base_start..]
            .iter()
            .any(|raster| raster_covers_output(raster, grid));
        self.adopt();
    }

    /// [`refresh`](Self::refresh) with a composition this state has certainly
    /// not seen, which is what every caller that is testing what a *changed*
    /// scene composes to wants to say.
    #[cfg(test)]
    pub(super) fn refresh_recomposed(
        &mut self,
        scene: &[SolidSceneElement],
        grid: scene::OutputGrid,
    ) {
        let next = self
            .composed
            .map_or(0, |(revision, _, _)| revision.wrapping_add(1));
        self.refresh(scene, &[], next, grid);
    }

    #[cfg(test)]
    pub(super) fn refresh_recomposed_with_rasters(
        &mut self,
        scene: &[SolidSceneElement],
        rasters: &[RasterSceneElement],
        grid: scene::OutputGrid,
    ) {
        let next = self
            .composed
            .map_or(0, |(revision, _, _)| revision.wrapping_add(1));
        self.refresh(scene, rasters, next, grid);
    }

    /// Composes the declared cursor at pointer only on the hotspot's display; leaving this output
    /// yields empty runs so the damage diff erases the old cursor.
    pub(super) fn refresh_cursor(
        &mut self,
        pointer: crate::model::Point,
        grid: scene::OutputGrid,
        cursor: &[CursorSpan],
    ) {
        self.pending.clear();
        self.pending_rasters.clear();
        collect_cursor_runs(pointer, grid, cursor, &mut self.pending);
        self.adopt();
    }

    /// Adopts pending runs after trimming matching prefixes and suffixes so mid-list insertions do
    /// not damage unchanged trailing runs; unchanged end runs keep painter's order and differing
    /// middle runs repaint in the returned damage.
    fn adopt(&mut self) {
        let recorder = performance::recorder();
        self.changed.clear();
        let shared = self.runs.len().min(self.pending.len());
        let matching_prefix = self
            .runs
            .iter()
            .zip(self.pending.iter())
            .take_while(|(before, after)| before == after)
            .count();
        // Bounded by what the prefix left, so two lists that agree everywhere
        // never claim the same run at both ends.
        let matching_suffix = self
            .runs
            .iter()
            .rev()
            .zip(self.pending.iter().rev())
            .take_while(|(before, after)| before == after)
            .count()
            .min(shared - matching_prefix);
        let before = &self.runs[matching_prefix..self.runs.len() - matching_suffix];
        let after = &self.pending[matching_prefix..self.pending.len() - matching_suffix];
        let paired = before.len().min(after.len());
        let mut runs_changed = 0_u64;
        for (before, after) in before[..paired].iter().zip(&after[..paired]) {
            if before != after {
                runs_changed += 1;
                add_run_change(&mut self.changed, *before, *after);
            }
        }
        for run in before[paired..].iter().chain(&after[paired..]) {
            runs_changed += 1;
            self.changed.add(run.rectangle);
        }
        let old_runs_len = self.runs.len();
        let new_runs_len = self.pending.len();
        let same_slot = |old_before: usize, new_before: usize| -> bool {
            let old_behind = old_runs_len.saturating_sub(old_before);
            let new_behind = new_runs_len.saturating_sub(new_before);
            (old_before == new_before && old_before <= matching_prefix)
                || (old_behind == new_behind && old_behind <= matching_suffix)
        };
        let raster_unchanged = |before: &ShellRaster, after: &ShellRaster| -> bool {
            before.rectangle == after.rectangle
                && before.image.id == after.image.id
                && same_slot(before.solid_runs_before, after.solid_runs_before)
        };
        let shared = self.rasters.len().min(self.pending_rasters.len());
        let raster_prefix = self
            .rasters
            .iter()
            .zip(self.pending_rasters.iter())
            .take_while(|(before, after)| raster_unchanged(before, after))
            .count();
        let raster_suffix = self
            .rasters
            .iter()
            .rev()
            .zip(self.pending_rasters.iter().rev())
            .take_while(|(before, after)| raster_unchanged(before, after))
            .count()
            .min(shared - raster_prefix);
        let before = &self.rasters[raster_prefix..self.rasters.len() - raster_suffix];
        let after =
            &self.pending_rasters[raster_prefix..self.pending_rasters.len() - raster_suffix];
        let paired = before.len().min(after.len());
        for (before, after) in before[..paired].iter().zip(&after[..paired]) {
            if !raster_unchanged(before, after) {
                runs_changed += 1;
                add_raster_change(&mut self.changed, before, after);
            }
        }
        for raster in before[paired..].iter().chain(&after[paired..]) {
            runs_changed += 1;
            self.changed.add(raster.rectangle);
        }
        let box_unchanged = |before: &ShellBox, after: &ShellBox| -> bool {
            before.value == after.value
                && before.grid == after.grid
                && before.clip == after.clip
                && same_slot(before.solid_runs_before, after.solid_runs_before)
        };
        let shared_boxes = self.boxes.len().min(self.pending_boxes.len());
        let box_prefix = self
            .boxes
            .iter()
            .zip(self.pending_boxes.iter())
            .take_while(|(before, after)| box_unchanged(before, after))
            .count();
        let box_suffix = self
            .boxes
            .iter()
            .rev()
            .zip(self.pending_boxes.iter().rev())
            .take_while(|(before, after)| box_unchanged(before, after))
            .count()
            .min(shared_boxes - box_prefix);
        let before_boxes = &self.boxes[box_prefix..self.boxes.len() - box_suffix];
        let after_boxes = &self.pending_boxes[box_prefix..self.pending_boxes.len() - box_suffix];
        let paired_boxes = before_boxes.len().min(after_boxes.len());
        for (before, after) in before_boxes[..paired_boxes]
            .iter()
            .zip(&after_boxes[..paired_boxes])
        {
            if !box_unchanged(before, after) {
                runs_changed += 1;
                let before_bounds = before.bounds();
                let after_bounds = after.bounds();
                self.changed.add(before_bounds);
                if after_bounds != before_bounds {
                    self.changed.add(after_bounds);
                }
            }
        }
        for value in before_boxes[paired_boxes..]
            .iter()
            .chain(&after_boxes[paired_boxes..])
        {
            runs_changed += 1;
            self.changed.add(value.bounds());
        }
        let (changed, rects, pixels) = match self.role {
            ShellArtRole::Scene => (
                Counter::SceneRunsChanged,
                Counter::SceneDamageRects,
                Counter::SceneDamagePixels,
            ),
            ShellArtRole::Cursor => (
                Counter::CursorRunsChanged,
                Counter::CursorDamageRects,
                Counter::CursorDamagePixels,
            ),
            ShellArtRole::HeldDesktop | ShellArtRole::Unmagnified => (
                Counter::SceneRunsChanged,
                Counter::SceneDamageRects,
                Counter::SceneDamagePixels,
            ),
        };
        recorder.count(changed, runs_changed);
        recorder.count(rects, self.changed.as_slice().len() as u64);
        recorder.count(pixels, damage_pixels(self.changed.as_slice()));
        // Only add non-empty damage: DamageBag::add advances the commit counter, which would make
        // every unchanged event repaint already-drawn art.
        if !self.changed.is_empty() {
            self.damage.add(self.changed.as_slice().iter().copied());
            // Mark the retained texture stale by the same damage; redrawing waits for the frame
            // path, which alone holds the renderer.
            if let Some(painted) = self.painted.as_mut() {
                for region in self.changed.as_slice() {
                    painted.stale.add(*region);
                }
            }
        }
        // `pending` keeps its capacity across frames, so composing a scene
        // reuses one buffer and only the shared list every frame hands the
        // renderer is allocated.
        self.runs = Arc::from(self.pending.as_slice());
        let raster_images_changed = self.rasters.len() != self.pending_rasters.len()
            || self
                .rasters
                .iter()
                .zip(&self.pending_rasters)
                .any(|(before, after)| before.image.id != after.image.id);
        if raster_images_changed {
            self.raster_textures = Arc::from(Vec::new());
        }
        self.rasters = Arc::from(self.pending_rasters.as_slice());
        self.boxes = Arc::from(self.pending_boxes.as_slice());
        self.pending_boxes.clear();
        self.pending.clear();
        self.pending_rasters.clear();
    }

    /// The software harness requires the real retained path to be available;
    /// a direct-solid fallback cannot qualify retained-texture regressions.
    #[cfg(test)]
    pub(super) fn retained_texture_ready(&self) -> bool {
        (!self.draws_anything()
            || !self.keeps_a_texture()
            || self
                .painted
                .as_ref()
                .is_some_and(|painted| painted.stale.is_empty()))
            && self
                .layers
                .iter()
                .all(|layer| layer.art.retained_texture_ready())
    }

    /// Updates this role's retained texture for stale regions from the frame path; on failure it
    /// leaves the texture untouched so callers fall back to drawing runs directly.
    pub(super) fn repaint(
        &mut self,
        renderer: &mut GlesRenderer,
        raster_cache: &mut RasterTextureCache,
        grid: scene::OutputGrid,
    ) -> Result<()> {
        let own = self.repaint_own(renderer, raster_cache, grid);
        // A layer that cannot keep a texture draws its runs directly, as
        // this state does.
        for layer in &mut self.layers {
            if let Err(error) = layer.art.repaint_own(renderer, raster_cache, grid) {
                managed::content_failed(&error);
                eprintln!("shell_art_texture_unavailable role=layer error={error:#}");
            }
        }
        own
    }

    fn repaint_own(
        &mut self,
        renderer: &mut GlesRenderer,
        raster_cache: &mut RasterTextureCache,
        grid: scene::OutputGrid,
    ) -> Result<()> {
        self.ensure_raster_textures(renderer, raster_cache);
        self.box_program = raster_cache.gpu.box_program();
        if !self.keeps_a_texture() {
            return Ok(());
        }
        let size = SmithaySize::<i32, BufferCoord>::from((grid.device_width, grid.device_height));
        if size.w <= 0 || size.h <= 0 {
            self.painted = None;
            return Ok(());
        }
        // Release full-display textures (tens of MB per role per display) when empty rather than
        // keeping transparent buffers; refilling reallocates and repaints anyway (see
        // shell_art_element).
        if !self.draws_anything() {
            self.painted = None;
            return Ok(());
        }
        // A display that changed mode or render scale needs another texture,
        // and the whole of the new one is stale: nothing in it was ever drawn.
        if !self
            .painted
            .as_ref()
            .is_some_and(|painted| painted.size == size && painted.texture.matches_current_domain())
        {
            let Some(program) = raster_cache.retained_program(renderer)? else {
                // Do not fall back to default-precision shader if compilation fails; it visibly
                // loses small details.
                self.painted = None;
                return Ok(());
            };
            let texture = managed::allocate_shell(renderer, size)
                .context("allocate a texture to keep one display's shell art in")?;
            let mut stale = DamageRegions::default();
            stale.add(SmithayRectangle::from_size(
                SmithaySize::<i32, Physical>::from((size.w, size.h)),
            ));
            self.painted = Some(PaintedArt {
                texture,
                program,
                size,
                stale,
            });
        }
        let painted = self.painted.as_mut().expect("a texture was just ensured");
        if painted.stale.is_empty() {
            return Ok(());
        }
        let _measured = performance::span(Phase::ShellRepaint);
        let recorder = performance::recorder();
        // Stale regions must be disjoint so translucent runs do not double-blend over themselves.
        prepare_texture_repaint_damage(
            &mut painted.stale,
            SmithaySize::<i32, Physical>::from((size.w, size.h)),
            self.opaque_output_base,
        );
        let mut framebuffer = renderer
            .bind(painted.texture.native_mut())
            .context("bind one display's shell art texture")?;
        let mut frame = renderer
            .render(
                &mut framebuffer,
                SmithaySize::<i32, Physical>::from((size.w, size.h)),
                Transform::Normal,
            )
            .context("start drawing into one display's shell art texture")?;
        let stale = painted.stale.as_slice();
        // The stale region is replaced rather than drawn over: what was there
        // is the art that changed, and a run that shrank has to stop covering
        // what it no longer reaches.
        frame
            .clear(smithay::backend::renderer::Color32F::TRANSPARENT, stale)
            .context("clear the stale part of one display's shell art")?;
        let painted_result = paint_shell_art_gles(
            ShellGlesArt {
                runs: &self.runs,
                rasters: &self.rasters,
                textures: &self.raster_textures,
                boxes: &self.boxes,
                box_program: self.box_program.as_ref(),
            },
            &mut frame,
            ShellPaintMap::identity(),
            stale,
            recorder,
        );
        let finished = frame.finish();
        painted_result.context("draw one display's shell art into its texture")?;
        // Drop sync point without waiting: same GL context orders draw before sampling; waiting
        // stalls.
        drop(finished.context("finish drawing into one display's shell art texture")?);
        painted.stale.clear();
        Ok(())
    }

    fn ensure_raster_textures(
        &mut self,
        renderer: &mut GlesRenderer,
        raster_cache: &mut RasterTextureCache,
    ) {
        if self.raster_textures.len() == self.rasters.len()
            && self.raster_textures.iter().all(|texture| {
                texture
                    .as_ref()
                    .is_some_and(SceneTexture::matches_current_domain)
            })
        {
            return;
        }
        let textures = self
            .rasters
            .iter()
            .map(
                |raster| match raster_cache.texture(renderer, &raster.image) {
                    Ok(texture) => Some(texture),
                    Err(error) => {
                        managed::content_failed(&error);
                        eprintln!("shell_raster_texture_unavailable error={error:#}");
                        None
                    }
                },
            )
            .collect::<Vec<_>>();
        self.raster_textures = Arc::from(textures);
    }

    /// Builds the output's single element with full-output geometry so damage, opaque regions, and
    /// draw rects stay in output coordinates; check draws_anything first because a full-output
    /// element on an empty role is not free.
    pub(super) fn element(
        &self,
        grid: scene::OutputGrid,
        occlusion_budget: &mut usize,
    ) -> ShellArtRenderElement {
        let opaque = if self.opaque_output_base && *occlusion_budget > 0 {
            vec![SmithayRectangle::from_size(
                SmithaySize::<i32, Physical>::from((grid.device_width, grid.device_height)),
            )]
        } else {
            self.runs
                .iter()
                .filter(|run| {
                    run.rgba[3] == u8::MAX
                        && device_area(run.rectangle.size.w, run.rectangle.size.h)
                            >= MIN_OCCLUDING_RUN_AREA
                })
                .take(*occlusion_budget)
                .map(|run| run.rectangle)
                .collect::<Vec<_>>()
        };
        *occlusion_budget -= opaque.len();
        ShellArtRenderElement {
            id: self.id.clone(),
            role: self.role,
            damage: self.damage.snapshot(),
            geometry: SmithayRectangle::from_size(SmithaySize::<i32, Physical>::from((
                grid.device_width,
                grid.device_height,
            ))),
            runs: self.runs.clone(),
            rasters: self.rasters.clone(),
            raster_textures: self.raster_textures.clone(),
            boxes: self.boxes.clone(),
            box_program: self.box_program.clone(),
            // Only show painted when its size, domain, and stale.is_empty() match; otherwise a
            // failed repaint or mode change would show outdated art instead of falling back to
            // direct runs.
            painted: self
                .painted
                .as_ref()
                .filter(|painted| {
                    painted.stale.is_empty()
                        && painted.size
                            == SmithaySize::<i32, BufferCoord>::from((
                                grid.device_width,
                                grid.device_height,
                            ))
                })
                .map(|painted| RetainedShellTexture {
                    texture: painted.texture.clone(),
                    program: painted.program.clone(),
                }),
            opaque,
        }
    }
}

fn raster_covers_output(raster: &ShellRaster, grid: scene::OutputGrid) -> bool {
    raster.rectangle.loc.x <= 0
        && raster.rectangle.loc.y <= 0
        && i64::from(raster.rectangle.loc.x) + i64::from(raster.rectangle.size.w)
            >= i64::from(grid.device_width)
        && i64::from(raster.rectangle.loc.y) + i64::from(raster.rectangle.size.h)
            >= i64::from(grid.device_height)
}

#[derive(Debug)]
pub struct ShellArtRenderElement {
    id: Id,
    role: ShellArtRole,
    damage: DamageSnapshot<i32, Physical>,
    geometry: SmithayRectangle<i32, Physical>,
    pub(super) runs: Arc<[ShellRun]>,
    rasters: Arc<[ShellRaster]>,
    raster_textures: Arc<[Option<SceneTexture>]>,
    boxes: Arc<[ShellBox]>,
    box_program: Option<GlesPixelProgram>,
    /// Retained texture sampled as one quad instead of thousands of draws; None for cursors or
    /// allocation fallback, where runs are drawn directly.
    pub(super) painted: Option<RetainedShellTexture>,
    opaque: Vec<SmithayRectangle<i32, Physical>>,
}

/// The already-painted shell and the renderer-scoped program that preserves
/// its device-pixel coordinates when it is sampled into a display frame.
#[derive(Debug, Clone)]
pub(super) struct RetainedShellTexture {
    texture: SceneTexture,
    program: GlesTexProgram,
}

impl ShellArtRenderElement {
    #[cfg(test)]
    pub(super) fn forgo_retained_texture(&mut self) {
        self.painted = None;
    }

    /// Iterates runs in back-to-front paint order, reversing the generation's front-to-back scene
    /// order.
    #[cfg(test)]
    pub(super) fn painters_order(&self) -> impl Iterator<Item = &ShellRun> {
        self.runs.iter().rev()
    }
}

impl Element for ShellArtRenderElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.damage.current_commit()
    }

    fn src(&self) -> SmithayRectangle<f64, BufferCoord> {
        SmithayRectangle::from_size(
            SmithaySize::<i32, BufferCoord>::from((self.geometry.size.w, self.geometry.size.h))
                .to_f64(),
        )
    }

    fn geometry(&self, _scale: SmithayScale<f64>) -> SmithayRectangle<i32, Physical> {
        self.geometry
    }

    fn damage_since(
        &self,
        _scale: SmithayScale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        // Recorded here because damage_since runs on every frame right after planning and buffer
        // bind.
        performance::frame_planned();
        // A commit too old to answer for means the renderer cannot know what
        // survived, so the whole output is declared damaged rather than a
        // region that might leave stale art behind.
        self.damage.damage_since(commit).unwrap_or_else(|| {
            DamageSet::from_slice(&[SmithayRectangle::from_size(self.geometry.size)])
        })
    }

    fn opaque_regions(&self, _scale: SmithayScale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::from_slice(&self.opaque)
    }
}

impl ShellArtRenderElement {
    /// Records frame damage (after renderer shaping and buffer-age damage); only the scene element
    /// calls this because the cursor covers the same output and would double-count.
    fn record_frame_damage(
        &self,
        damage: &[SmithayRectangle<i32, Physical>],
        recorder: &performance::Recorder,
    ) {
        if self.role != ShellArtRole::Scene {
            return;
        }
        let pixels = damage_pixels(damage);
        recorder.count(Counter::FrameDamageRects, damage.len() as u64);
        recorder.count(Counter::FrameDamagePixels, pixels);
        // A frame repainting its whole display is the one shape no counter
        // of runs, rects, or elements explains: it costs what the display
        // is large, whatever changed on it.
        if pixels >= region_area(self.geometry) as u64 {
            recorder.increment(Counter::FramesFullRepaint);
        }
    }

    /// Draws runs directly without a retained texture (fallback path), generic over R: Renderer so
    /// tests can verify batching with a recording renderer.
    #[cfg(test)]
    pub(super) fn draw_runs<R: Renderer>(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
        damage: &[SmithayRectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        let _span = performance::draw_span();
        let recorder = performance::recorder();
        self.record_frame_damage(damage, recorder);
        paint_shell_art_cpu::<R>(
            &self.runs,
            &self.rasters,
            &self.boxes,
            frame,
            ShellPaintMap::new(src, dst),
            damage,
            recorder,
        )
    }
}

impl RenderElement<GlesRenderer> for ShellArtRenderElement {
    fn draw(
        &self,
        frame: &mut <GlesRenderer as RendererSuper>::Frame<'_, '_>,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
        damage: &[SmithayRectangle<i32, Physical>],
        opaque_regions: &[SmithayRectangle<i32, Physical>],
    ) -> Result<(), <GlesRenderer as RendererSuper>::Error> {
        gpu::timed(performance::GpuPass::Shell, || {
            let Some(painted) = self.painted.as_ref() else {
                let _span = performance::draw_span();
                let recorder = performance::recorder();
                self.record_frame_damage(damage, recorder);
                return paint_shell_art_gles(
                    ShellGlesArt {
                        runs: &self.runs,
                        rasters: &self.rasters,
                        textures: &self.raster_textures,
                        boxes: &self.boxes,
                        box_program: self.box_program.as_ref(),
                    },
                    frame,
                    ShellPaintMap::new(src, dst),
                    damage,
                    recorder,
                );
            };
            let _span = performance::draw_span();
            let recorder = performance::recorder();
            self.record_frame_damage(damage, recorder);
            recorder.increment(Counter::RenderDraws);
            recorder.count(Counter::RenderPixelsDrawn, damage_pixels(damage));
            if let SceneTexture::Encoded { native, .. } = &painted.texture {
                frame.render_texture_from_to(
                    native,
                    src,
                    dst,
                    damage,
                    opaque_regions,
                    Transform::Normal,
                    1.0,
                    Some(&painted.program),
                    &[],
                )
            } else {
                painted.texture.draw(
                    frame,
                    src,
                    dst,
                    damage,
                    opaque_regions,
                    Transform::Normal,
                    1.0,
                    None,
                )
            }
        })
    }
}

/// Smithay allocates KMS cursor plane buffers in Argb8888 ([B, G, R, A] in memory, reverse of
/// SUPPORTED_CAPTURE_FORMAT) and only copies memory when formats match.
const CURSOR_PLANE_FORMAT: Fourcc = Fourcc::Argb8888;

/// Pre-blends cursor coverage spans into one hotspot-relative premultiplied image so KMS cursor
/// planes (requiring one small cursor element) or single-quad fallback can move it without
/// recomposing on motion.
#[derive(Debug)]
pub(super) struct CursorPlaneState<Texture = SceneTexture> {
    /// The largest image this display's cursor plane holds, or `None` for a
    /// display without one and for every offscreen composition, neither of
    /// which has a plane to hand an image to.
    plane: Option<SmithaySize<i32, Physical>>,
    /// Keep ID stable across moves so Smithay repositions the plane instead of re-rendering.
    id: Id,
    damage: DamageBag<i32, Physical>,
    /// Cached (spans, grid) for raw_rgba; both hits and plane-size refusals are remembered so an
    /// oversized cursor is measured only once.
    composed: Option<(Vec<CursorSpan>, scene::OutputGrid)>,
    /// Untransformed premultiplied RGBA8 bitmap composed from `composed`, kept
    /// so output color LUT changes can re-transform the cursor without
    /// re-blending coverage spans.
    raw_rgba: Option<ComposedCursor>,
    /// Output color transform fingerprint currently uploaded in `image`.
    applied_color_key: Option<cursor_lut::OutputColorKey>,
    image: Option<CursorPlaneImage<Texture>>,
}

#[derive(Debug)]
struct CursorPlaneImage<Texture> {
    /// The image's own top-left corner, relative to the device pixel the
    /// pointer is on.
    offset: SmithayPoint<i32, Physical>,
    size: SmithaySize<i32, BufferCoord>,
    /// Blended pixels copied into the cursor plane buffer; Smithay checks memory storage before
    /// allocating, avoiding a wasted buffer and exported framebuffer per frame on refusal.
    buffer: MemoryBuffer,
    texture: Texture,
}

#[derive(Debug)]
pub(super) struct ComposedCursor {
    offset: SmithayPoint<i32, Physical>,
    size: SmithaySize<i32, BufferCoord>,
    pixels: Vec<u8>,
}

impl<Texture: Clone> CursorPlaneState<Texture> {
    pub(super) fn on_plane(plane: SmithaySize<i32, Physical>) -> Self {
        Self::new(Some(plane))
    }

    pub(super) fn composited() -> Self {
        Self::new(None)
    }

    fn new(plane: Option<SmithaySize<i32, Physical>>) -> Self {
        Self {
            plane,
            id: Id::new(),
            damage: DamageBag::default(),
            composed: None,
            raw_rgba: None,
            applied_color_key: None,
            image: None,
        }
    }

    /// Composes and uploads the cursor, returning whether it took over from shell art; on refusal
    /// (no plane, empty/oversized cursor, or upload failure), shell art continues drawing it.
    fn refresh_with(
        &mut self,
        grid: scene::OutputGrid,
        cursor: &[CursorSpan],
        upload: impl FnOnce(&ComposedCursor) -> Option<Texture>,
    ) -> bool {
        let Some(plane) = self.plane.filter(|_| !cursor.is_empty()) else {
            self.composed = None;
            self.raw_rgba = None;
            self.applied_color_key = None;
            self.image = None;
            return false;
        };
        if self
            .composed
            .as_ref()
            .is_some_and(|(composed, on)| composed == cursor && *on == grid)
            && self.applied_color_key.is_none()
        {
            return self.image.is_some();
        }
        self.composed = Some((cursor.to_vec(), grid));
        self.raw_rgba = compose_cursor_rgba(grid, cursor, plane);
        self.applied_color_key = None;
        self.image = self.raw_rgba.as_ref().and_then(|raw| {
            let bgra = ComposedCursor {
                offset: raw.offset,
                size: raw.size,
                pixels: rgba8_to_bgra8(&raw.pixels),
            };
            let texture = upload(&bgra)?;
            // Damage the image so its commit counter advances, signaling both the cursor plane
            // buffer and fallback texture to replace pixels rather than only move.
            self.damage.add([SmithayRectangle::from_size(
                SmithaySize::<i32, Physical>::from((bgra.size.w, bgra.size.h)),
            )]);
            Some(CursorPlaneImage {
                offset: bgra.offset,
                size: bgra.size,
                buffer: MemoryBuffer::from_slice(&bgra.pixels, CURSOR_PLANE_FORMAT, bgra.size),
                texture,
            })
        });
        self.image.is_some()
    }

    /// Composes premultiplied RGBA8 once and applies cursor_lut::CursorLutCache (0-LSB identity
    /// fast path when unmanaged) only when bitmap or color key changes, avoiding upload/damage on
    /// pointer-motion cache hits.
    fn refresh_with_color_and_upload(
        &mut self,
        grid: scene::OutputGrid,
        cursor: &[CursorSpan],
        pointer: crate::model::Point,
        cursor_lut: &mut cursor_lut::CursorLutCache,
        color: &cursor_lut::OutputCursorColor,
        upload: impl FnOnce(&ComposedCursor) -> Option<Texture>,
    ) -> bool {
        let Some(plane) = self.plane.filter(|_| !cursor.is_empty()) else {
            self.composed = None;
            self.raw_rgba = None;
            self.applied_color_key = None;
            self.image = None;
            return false;
        };
        if !self
            .composed
            .as_ref()
            .is_some_and(|(composed, on)| composed == cursor && *on == grid)
        {
            self.composed = Some((cursor.to_vec(), grid));
            self.raw_rgba = compose_cursor_rgba(grid, cursor, plane);
            self.applied_color_key = None;
        }
        let Some(raw) = self.raw_rgba.as_ref() else {
            self.image = None;
            self.applied_color_key = None;
            return false;
        };
        let (Ok(width), Ok(height)) = (u32::try_from(raw.size.w), u32::try_from(raw.size.h)) else {
            self.image = None;
            self.applied_color_key = None;
            return false;
        };
        let color_key = color.key();
        let transformed = match cursor_lut.transform_cursor_at_pointer(
            width,
            height,
            &raw.pixels,
            color,
            pointer.x.round() as i32,
            pointer.y.round() as i32,
        ) {
            Ok(result) => result,
            Err(error) => {
                tracing::warn!(
                    event = "cursor_lut_transform_fallback",
                    width,
                    height,
                    error = %format_args!("{error:#}"),
                    "hardware cursor LUT transform refused cursor; falling back to composited spans"
                );
                self.image = None;
                self.applied_color_key = None;
                return false;
            }
        };
        if !transformed.cursor_plane_dirty
            && self.image.is_some()
            && self.applied_color_key == Some(color_key)
        {
            return true;
        }
        let bgra = ComposedCursor {
            offset: raw.offset,
            size: raw.size,
            pixels: rgba8_to_bgra8(transformed.pixels),
        };
        let Some(texture) = upload(&bgra) else {
            self.image = None;
            self.applied_color_key = None;
            return false;
        };
        self.damage.add([SmithayRectangle::from_size(
            SmithaySize::<i32, Physical>::from((bgra.size.w, bgra.size.h)),
        )]);
        self.image = Some(CursorPlaneImage {
            offset: bgra.offset,
            size: bgra.size,
            buffer: MemoryBuffer::from_slice(&bgra.pixels, CURSOR_PLANE_FORMAT, bgra.size),
            texture,
        });
        self.applied_color_key = Some(color_key);
        true
    }

    /// The element this display hands over for its pointer, placed at
    /// `pointer`, or `None` when the pointer is not on this display or the
    /// shell art is drawing the arrow instead.
    pub(super) fn element(
        &self,
        pointer: crate::model::Point,
        grid: scene::OutputGrid,
    ) -> Option<CursorPlaneRenderElement<Texture>> {
        let image = self.image.as_ref()?;
        let (hotspot_x, hotspot_y) = scene::cursor_hotspot(pointer, grid)?;
        let location = SmithayPoint::<i32, Physical>::from((
            i32::try_from(hotspot_x).ok()?.checked_add(image.offset.x)?,
            i32::try_from(hotspot_y).ok()?.checked_add(image.offset.y)?,
        ));
        Some(CursorPlaneRenderElement {
            id: self.id.clone(),
            damage: self.damage.snapshot(),
            geometry: SmithayRectangle::new(
                location,
                SmithaySize::<i32, Physical>::from((image.size.w, image.size.h)),
            ),
            buffer: image.buffer.clone(),
            texture: image.texture.clone(),
        })
    }
}

impl CursorPlaneState<SceneTexture> {
    fn upload_cursor_texture(
        renderer: &mut GlesRenderer,
        composed: &ComposedCursor,
    ) -> Option<SceneTexture> {
        let charge = managed::process_budget()
            .charge(composed.pixels.len())
            .ok()?;
        match renderer.import_memory(&composed.pixels, CURSOR_PLANE_FORMAT, composed.size, false) {
            Ok(texture) => Some(SceneTexture::Encoded {
                native: texture,
                _charge: charge,
            }),
            Err(error) => {
                // Log upload failure and return None so shell art still draws the cursor spans
                // instead of hiding the pointer.
                eprintln!("cursor_plane_texture_unavailable error={error:#}");
                None
            }
        }
    }

    pub(super) fn refresh(
        &mut self,
        renderer: &mut GlesRenderer,
        grid: scene::OutputGrid,
        cursor: &[CursorSpan],
    ) -> bool {
        self.refresh_with(grid, cursor, |composed| {
            Self::upload_cursor_texture(renderer, composed)
        })
    }

    /// Refreshes the KMS hardware cursor plane image through `cursor_lut`,
    /// applying the output's 3x3 matrix and 1D transfer/calibration LUTs on
    /// CPU only when the cursor bitmap or output color transform changes.
    pub(super) fn refresh_with_lut(
        &mut self,
        renderer: &mut GlesRenderer,
        grid: scene::OutputGrid,
        cursor: &[CursorSpan],
        pointer: crate::model::Point,
        cursor_lut: &mut cursor_lut::CursorLutCache,
        color: &cursor_lut::OutputCursorColor,
    ) -> bool {
        self.refresh_with_color_and_upload(grid, cursor, pointer, cursor_lut, color, |composed| {
            Self::upload_cursor_texture(renderer, composed)
        })
    }
}

#[cfg(test)]
impl CursorPlaneState<()> {
    /// Test-only refresh_with skipping GPU upload, since cursor planes only use the blended
    /// image/offset and no test renderer holds textures.
    pub(super) fn refresh_composition(
        &mut self,
        grid: scene::OutputGrid,
        cursor: &[CursorSpan],
    ) -> bool {
        self.refresh_with(grid, cursor, |_| Some(()))
    }

    /// [`refresh_with_color_and_upload`](CursorPlaneState::refresh_with_color_and_upload)
    /// without a GPU upload, for deterministic hardware cursor LUT tests.
    pub(super) fn refresh_composition_with_lut(
        &mut self,
        grid: scene::OutputGrid,
        cursor: &[CursorSpan],
        pointer: crate::model::Point,
        cursor_lut: &mut cursor_lut::CursorLutCache,
        color: &cursor_lut::OutputCursorColor,
    ) -> bool {
        self.refresh_with_color_and_upload(grid, cursor, pointer, cursor_lut, color, |_| Some(()))
    }

    pub(super) fn composed_pixels(&self) -> Option<&[u8]> {
        self.image.as_ref().map(|image| &*image.buffer)
    }

    /// Current commit counter for the cursor plane buffer (advances only when
    /// cursor pixels are re-uploaded, never on pure pointer-motion cache hits).
    pub(super) fn commit_counter(&self) -> CommitCounter {
        self.damage.snapshot().current_commit()
    }
}

/// Blends cursor spans into premultiplied RGBA8, measuring the bounding box before allocating so a
/// cursor larger than plane returns None with zero allocation.
fn compose_cursor_rgba(
    grid: scene::OutputGrid,
    cursor: &[CursorSpan],
    plane: SmithaySize<i32, Physical>,
) -> Option<ComposedCursor> {
    let (left, top, right, bottom) = cursor
        .iter()
        .filter_map(|span| scene::cursor_span_edges(grid, *span))
        .reduce(|held, span| {
            (
                held.0.min(span.0),
                held.1.min(span.1),
                held.2.max(span.2),
                held.3.max(span.3),
            )
        })?;
    let width = i32::try_from(right - left).ok()?;
    let height = i32::try_from(bottom - top).ok()?;
    if width > plane.w || height > plane.h {
        return None;
    }
    let size = SmithaySize::<i32, BufferCoord>::from((width, height));
    let stride = width as usize * 4;
    let mut pixels = vec![0_u8; stride * height as usize];
    // Blend back-to-front (matching paint_shell_art_gles); every span lies inside the pre-measured
    // box so writes cannot exceed the image.
    for span in cursor.iter().rev() {
        let Some((span_left, span_top, span_right, span_bottom)) =
            scene::cursor_span_edges(grid, *span)
        else {
            continue;
        };
        for row in (span_top - top)..(span_bottom - top) {
            let row = row as usize * stride;
            for column in (span_left - left)..(span_right - left) {
                let offset = row + column as usize * 4;
                blend_cursor_pixel_rgba(&mut pixels[offset..offset + 4], span.rgba);
            }
        }
    }
    Some(ComposedCursor {
        offset: SmithayPoint::<i32, Physical>::from((
            i32::try_from(left).ok()?,
            i32::try_from(top).ok()?,
        )),
        size,
        pixels,
    })
}

/// Composites one premultiplied RGBA8 cursor span over one premultiplied RGBA8
/// pixel in source channel order (`[R, G, B, A]`).
fn blend_cursor_pixel_rgba(destination: &mut [u8], source: [u8; 4]) {
    let inverse = u16::from(255 - source[3]);
    let over = |source: u8, under: u8| {
        (u16::from(source) + (u16::from(under) * inverse + 127) / 255) as u8
    };
    destination[0] = over(source[0], destination[0]);
    destination[1] = over(source[1], destination[1]);
    destination[2] = over(source[2], destination[2]);
    destination[3] = over(source[3], destination[3]);
}

/// Converts tightly packed RGBA8 pixels into [`CURSOR_PLANE_FORMAT`]
/// (`Fourcc::Argb8888`, `[B, G, R, A]` in memory).
fn rgba8_to_bgra8(rgba: &[u8]) -> Vec<u8> {
    let mut bgra = Vec::with_capacity(rgba.len());
    let (pixels, remainder) = rgba.as_chunks::<4>();
    debug_assert!(remainder.is_empty());
    for &[r, g, b, a] in pixels {
        bgra.extend_from_slice(&[b, g, r, a]);
    }
    bgra
}

#[derive(Debug)]
pub(super) struct CursorPlaneRenderElement<Texture = SceneTexture> {
    id: Id,
    damage: DamageSnapshot<i32, Physical>,
    geometry: SmithayRectangle<i32, Physical>,
    buffer: MemoryBuffer,
    texture: Texture,
}

impl<Texture> CursorPlaneRenderElement<Texture> {
    /// Exposes CPU memory a cursor plane copies before allocating, kept separate from
    /// RenderElement::underlying_storage which is for fallback texture drawing.
    pub(super) fn plane_memory(&self) -> UnderlyingStorage<'_> {
        UnderlyingStorage::Memory(&self.buffer)
    }

    /// Where the image stands on the display in device pixels, and its
    /// tightly packed [`CURSOR_PLANE_FORMAT`] pixels, for a cursor plane the
    /// broker fills itself while the render daemon draws the frame.
    pub(super) fn plane_pixels(&self) -> (SmithayRectangle<i32, Physical>, &[u8]) {
        (self.geometry, &self.buffer)
    }
}

impl<Texture: std::fmt::Debug> Element for CursorPlaneRenderElement<Texture> {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.damage.current_commit()
    }

    fn src(&self) -> SmithayRectangle<f64, BufferCoord> {
        // Must return the unmoved, unscaled image size: Smithay copies an element onto the KMS
        // cursor plane only when src equals destination.
        SmithayRectangle::from_size(
            SmithaySize::<i32, BufferCoord>::from((self.geometry.size.w, self.geometry.size.h))
                .to_f64(),
        )
    }

    fn geometry(&self, _scale: SmithayScale<f64>) -> SmithayRectangle<i32, Physical> {
        self.geometry
    }

    fn damage_since(
        &self,
        _scale: SmithayScale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        // Cursor position changes are tracked externally from geometry; internal damage only
        // reports recomposed pixels or a commit too old for the bag.
        self.damage.damage_since(commit).unwrap_or_else(|| {
            DamageSet::from_slice(&[SmithayRectangle::from_size(self.geometry.size)])
        })
    }

    /// The arrow is anti-aliased throughout, so it hides nothing behind it.
    fn opaque_regions(&self, _scale: SmithayScale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::default()
    }

    fn kind(&self) -> Kind {
        Kind::Cursor
    }
}

impl RenderElement<GlesRenderer> for CursorPlaneRenderElement {
    fn draw(
        &self,
        frame: &mut <GlesRenderer as RendererSuper>::Frame<'_, '_>,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
        damage: &[SmithayRectangle<i32, Physical>],
        opaque_regions: &[SmithayRectangle<i32, Physical>],
    ) -> Result<(), <GlesRenderer as RendererSuper>::Error> {
        // Fallback when the cursor plane is refused (none free, fitted/rotated frame, or
        // edge-clipped) or offscreen; draws the pre-blended cursor as one quad.
        let _span = performance::draw_span();
        let recorder = performance::recorder();
        recorder.increment(Counter::RenderDraws);
        recorder.count(Counter::RenderPixelsDrawn, damage_pixels(damage));
        self.texture.draw(
            frame,
            src,
            dst,
            damage,
            opaque_regions,
            Transform::Normal,
            1.0,
            None,
        )
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        Some(self.plane_memory())
    }
}

enum ShellPaintPrimitive<'a> {
    Solid(&'a ShellRun),
    Raster(usize, &'a ShellRaster),
    Box(&'a ShellBox),
}

/// Visits a solid-and-raster composition in painter's order without building
/// a combined list. Both protocol lists are front to back; painting reverses
/// that order, including raster placements sharing one insertion point.
fn visit_shell_painters_order<E>(
    runs: &[ShellRun],
    rasters: &[ShellRaster],
    mut visit: impl FnMut(ShellPaintPrimitive<'_>) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    let mut solid_end = runs.len();
    let mut raster_end = rasters.len();
    while raster_end > 0 {
        let insertion = rasters[raster_end - 1].solid_runs_before.min(solid_end);
        for run in runs[insertion..solid_end].iter().rev() {
            visit(ShellPaintPrimitive::Solid(run))?;
        }
        let mut raster_start = raster_end - 1;
        while raster_start > 0
            && rasters[raster_start - 1].solid_runs_before
                == rasters[raster_end - 1].solid_runs_before
        {
            raster_start -= 1;
        }
        for index in (raster_start..raster_end).rev() {
            visit(ShellPaintPrimitive::Raster(index, &rasters[index]))?;
        }
        solid_end = insertion;
        raster_end = raster_start;
    }
    for run in runs[..solid_end].iter().rev() {
        visit(ShellPaintPrimitive::Solid(run))?;
    }
    Ok(())
}

/// Applies RenderElement crop, translate, and scale to solid runs; without it, a fitted cursor
/// paints outside its declared damage and leaves stale pixels on mirrored outputs.
#[derive(Clone, Copy)]
struct ShellPaintMap {
    source: SmithayPoint<f64, BufferCoord>,
    destination: SmithayPoint<i32, Physical>,
    scale: (f64, f64),
}

impl ShellPaintMap {
    fn identity() -> Self {
        Self {
            source: (0.0, 0.0).into(),
            destination: (0, 0).into(),
            scale: (1.0, 1.0),
        }
    }

    fn new(src: SmithayRectangle<f64, BufferCoord>, dst: SmithayRectangle<i32, Physical>) -> Self {
        Self {
            source: src.loc,
            destination: dst.loc,
            scale: (
                f64::from(dst.size.w) / src.size.w,
                f64::from(dst.size.h) / src.size.h,
            ),
        }
    }

    fn rectangle(
        self,
        rectangle: SmithayRectangle<i32, Physical>,
    ) -> SmithayRectangle<i32, Physical> {
        if self.source == (0.0, 0.0).into() && self.scale == (1.0, 1.0) {
            return SmithayRectangle::new(rectangle.loc + self.destination, rectangle.size);
        }
        let x = |value: i32| ((f64::from(value) - self.source.x) * self.scale.0).round() as i32;
        let y = |value: i32| ((f64::from(value) - self.source.y) * self.scale.1).round() as i32;
        let left = x(rectangle.loc.x);
        let top = y(rectangle.loc.y);
        SmithayRectangle::new(
            self.destination + SmithayPoint::from((left, top)),
            (
                x(rectangle.loc.x + rectangle.size.w) - left,
                y(rectangle.loc.y + rectangle.size.h) - top,
            )
                .into(),
        )
    }
}

#[cfg(test)]
fn paint_shell_art_cpu<R: Renderer>(
    runs: &[ShellRun],
    rasters: &[ShellRaster],
    boxes: &[ShellBox],
    frame: &mut R::Frame<'_, '_>,
    mapping: ShellPaintMap,
    damage: &[SmithayRectangle<i32, Physical>],
    recorder: &performance::Recorder,
) -> Result<(), R::Error> {
    if rasters.is_empty() && boxes.is_empty() {
        return paint_runs::<R>(runs.iter().rev(), frame, mapping, damage, recorder);
    }
    let placed = |region: &SmithayRectangle<i32, Physical>| {
        SmithayRectangle::new(region.loc + mapping.destination, region.size)
    };
    let Some(bounds) = damage.iter().map(placed).reduce(SmithayRectangle::merge) else {
        return Ok(());
    };
    let mut batch = SolidBatch::default();
    visit_with_boxes(runs, rasters, boxes, |primitive| match primitive {
        ShellPaintPrimitive::Solid(run) => {
            let rectangle = mapping.rectangle(run.rectangle);
            if !rectangle.overlaps(bounds) {
                return Ok(());
            }
            if !batch.holds(run.rgba) {
                draw_solid_batch::<R>(&mut batch, frame, recorder)?;
                batch.open(run.rgba);
            }
            batch.push(rectangle, damage.iter().map(placed));
            Ok(())
        }
        ShellPaintPrimitive::Box(value) => {
            draw_solid_batch::<R>(&mut batch, frame, recorder)?;
            paint_box_cpu::<R>(value, frame, mapping, damage, recorder)
        }
        ShellPaintPrimitive::Raster(_, raster) => {
            draw_solid_batch::<R>(&mut batch, frame, recorder)?;
            paint_raster_as_solids::<R>(raster, frame, mapping, damage, recorder)
        }
    })?;
    draw_solid_batch::<R>(&mut batch, frame, recorder)
}

struct ShellGlesArt<'a> {
    runs: &'a [ShellRun],
    rasters: &'a [ShellRaster],
    textures: &'a [Option<SceneTexture>],
    boxes: &'a [ShellBox],
    box_program: Option<&'a GlesPixelProgram>,
}

fn paint_shell_art_gles(
    art: ShellGlesArt<'_>,
    frame: &mut <GlesRenderer as RendererSuper>::Frame<'_, '_>,
    mapping: ShellPaintMap,
    damage: &[SmithayRectangle<i32, Physical>],
    recorder: &performance::Recorder,
) -> Result<(), <GlesRenderer as RendererSuper>::Error> {
    let ShellGlesArt {
        runs,
        rasters,
        textures,
        boxes,
        box_program,
    } = art;
    if rasters.is_empty() && boxes.is_empty() {
        return paint_runs::<GlesRenderer>(runs.iter().rev(), frame, mapping, damage, recorder);
    }
    let placed = |region: &SmithayRectangle<i32, Physical>| {
        SmithayRectangle::new(region.loc + mapping.destination, region.size)
    };
    let Some(bounds) = damage.iter().map(placed).reduce(SmithayRectangle::merge) else {
        return Ok(());
    };
    let mut batch = SolidBatch::default();
    visit_with_boxes(runs, rasters, boxes, |primitive| match primitive {
        ShellPaintPrimitive::Solid(run) => {
            let rectangle = mapping.rectangle(run.rectangle);
            if !rectangle.overlaps(bounds) {
                return Ok(());
            }
            if !batch.holds(run.rgba) {
                draw_solid_batch::<GlesRenderer>(&mut batch, frame, recorder)?;
                batch.open(run.rgba);
            }
            batch.push(rectangle, damage.iter().map(placed));
            Ok(())
        }
        ShellPaintPrimitive::Box(value) => {
            draw_solid_batch::<GlesRenderer>(&mut batch, frame, recorder)?;
            paint_box(
                value,
                box_program.expect("accepted shaped boxes have a prepared shader"),
                frame,
                mapping,
                damage,
            )
        }
        ShellPaintPrimitive::Raster(index, raster) => {
            draw_solid_batch::<GlesRenderer>(&mut batch, frame, recorder)?;
            if let Some(texture) = textures.get(index).and_then(Option::as_ref) {
                paint_raster_texture(raster, texture, frame, mapping, damage, recorder)
            } else {
                paint_raster_as_solids::<GlesRenderer>(raster, frame, mapping, damage, recorder)
            }
        }
    })?;
    draw_solid_batch::<GlesRenderer>(&mut batch, frame, recorder)
}

/// Input damage is disjoint; do not coalesce results, as a bounding box may include uncleared
/// pixels.
pub(super) fn raster_texture_damage(
    destination: SmithayRectangle<i32, Physical>,
    damage_origin: SmithayPoint<i32, Physical>,
    damage: &[SmithayRectangle<i32, Physical>],
) -> Vec<SmithayRectangle<i32, Physical>> {
    damage
        .iter()
        .filter_map(|region| {
            let placed = SmithayRectangle::new(region.loc + damage_origin, region.size);
            placed.intersection(destination).map(|mut intersection| {
                intersection.loc -= destination.loc;
                intersection
            })
        })
        .collect()
}

fn paint_raster_texture(
    raster: &ShellRaster,
    texture: &SceneTexture,
    frame: &mut <GlesRenderer as RendererSuper>::Frame<'_, '_>,
    mapping: ShellPaintMap,
    damage: &[SmithayRectangle<i32, Physical>],
    recorder: &performance::Recorder,
) -> Result<(), <GlesRenderer as RendererSuper>::Error> {
    let destination = mapping.rectangle(raster.rectangle);
    let reached = raster_texture_damage(destination, mapping.destination, damage);
    if reached.is_empty() {
        return Ok(());
    }
    recorder.increment(Counter::RenderDraws);
    recorder.count(Counter::RenderPixelsDrawn, damage_pixels(&reached));
    texture.draw(
        frame,
        SmithayRectangle::from_size(texture.size().to_f64()),
        destination,
        &reached,
        &[],
        Transform::Normal,
        1.0,
        None,
    )
}

/// Correctness fallback for a renderer that could not import one image. It is
/// deliberately slow but bounded by the protocol's image and scene limits;
/// the normal path above samples one cached texture in one draw.
fn paint_raster_as_solids<R: Renderer>(
    raster: &ShellRaster,
    frame: &mut R::Frame<'_, '_>,
    mapping: ShellPaintMap,
    damage: &[SmithayRectangle<i32, Physical>],
    recorder: &performance::Recorder,
) -> Result<(), R::Error> {
    let destination = mapping.rectangle(raster.rectangle);
    if destination.size.w <= 0 || destination.size.h <= 0 {
        return Ok(());
    }
    let placed = |region: &SmithayRectangle<i32, Physical>| {
        SmithayRectangle::new(region.loc + mapping.destination, region.size)
    };
    let source_width = usize::try_from(raster.image.width).expect("validated raster width");
    let source_height = usize::try_from(raster.image.height).expect("validated raster height");
    let destination_width = usize::try_from(destination.size.w).expect("positive raster width");
    let destination_height = usize::try_from(destination.size.h).expect("positive raster height");
    let mut batch = SolidBatch::default();
    for y in 0..destination_height {
        let source_y = y * source_height / destination_height;
        let mut x = 0;
        while x < destination_width {
            let source_x = x * source_width / destination_width;
            let offset = (source_y * source_width + source_x) * 4;
            let rgba: [u8; 4] = raster.image.pixels[offset..offset + 4]
                .try_into()
                .expect("one validated RGBA pixel");
            let mut end = x + 1;
            while end < destination_width {
                let next_x = end * source_width / destination_width;
                let next_offset = (source_y * source_width + next_x) * 4;
                if raster.image.pixels[next_offset..next_offset + 4] != rgba {
                    break;
                }
                end += 1;
            }
            if rgba[3] != 0 {
                if !batch.holds(rgba) {
                    draw_solid_batch::<R>(&mut batch, frame, recorder)?;
                    batch.open(rgba);
                }
                batch.push(
                    SmithayRectangle::new(
                        destination.loc
                            + SmithayPoint::<i32, Physical>::from((
                                i32::try_from(x).expect("bounded raster x fits i32"),
                                i32::try_from(y).expect("bounded raster y fits i32"),
                            )),
                        SmithaySize::<i32, Physical>::from((
                            i32::try_from(end - x).expect("bounded raster run fits i32"),
                            1,
                        )),
                    ),
                    damage.iter().map(placed),
                );
            }
            x = end;
        }
    }
    draw_solid_batch::<R>(&mut batch, frame, recorder)
}

/// Shared draw path for both cached role textures and direct-frame fallback (when no texture is
/// kept or allocation failed), ensuring identical batching.
fn paint_runs<'a, R: Renderer>(
    runs: impl Iterator<Item = &'a ShellRun>,
    frame: &mut R::Frame<'_, '_>,
    mapping: ShellPaintMap,
    damage: &[SmithayRectangle<i32, Physical>],
    recorder: &performance::Recorder,
) -> Result<(), R::Error> {
    // Damage arrives relative to the element's own origin, and a run is
    // placed in the output's pixels, so one meets the other through the
    // element's destination.
    let placed = |region: &SmithayRectangle<i32, Physical>| {
        SmithayRectangle::new(region.loc + mapping.destination, region.size)
    };
    let Some(bounds) = damage.iter().map(placed).reduce(SmithayRectangle::merge) else {
        return Ok(());
    };
    // Anti-aliased text emits many adjacent same-color runs and per-draw cost dominates per-rect
    // cost, so batch only consecutive same-color runs to preserve painter's order.
    let mut batch = SolidBatch::default();
    for run in runs {
        // Almost every run of a scene lies outside the region one event
        // changed, so a run meets the whole damage list only once the one
        // rectangle enclosing it says the damage can reach it at all.
        let rectangle = mapping.rectangle(run.rectangle);
        if !rectangle.overlaps(bounds) {
            continue;
        }
        if !batch.holds(run.rgba) {
            draw_solid_batch::<R>(&mut batch, frame, recorder)?;
            batch.open(run.rgba);
        }
        batch.push(rectangle, damage.iter().map(placed));
    }
    draw_solid_batch::<R>(&mut batch, frame, recorder)
}

/// Accumulates consecutive same-color runs into one `draw_solid` box because per-draw cost
/// dominates; must flush on color changes to preserve painter's order.
#[derive(Default)]
struct SolidBatch {
    rgba: Option<[u8; 4]>,
    /// What to fill, in the output's own pixels until the batch is closed and
    /// they are moved into the destination box's.
    rectangles: Vec<SmithayRectangle<i32, Physical>>,
    bounds: Option<SmithayRectangle<i32, Physical>>,
}

impl SolidBatch {
    fn holds(&self, rgba: [u8; 4]) -> bool {
        self.rgba == Some(rgba)
    }

    fn open(&mut self, rgba: [u8; 4]) {
        self.rgba = Some(rgba);
    }

    fn push(
        &mut self,
        rectangle: SmithayRectangle<i32, Physical>,
        damage: impl Iterator<Item = SmithayRectangle<i32, Physical>>,
    ) {
        for region in damage {
            let Some(hit) = region.intersection(rectangle) else {
                continue;
            };
            self.bounds = Some(match self.bounds {
                Some(bounds) => bounds.merge(hit),
                None => hit,
            });
            self.rectangles.push(hit);
        }
    }

    /// Closes the batch and states what to draw, with the rectangles moved into
    /// the destination box's own coordinates. `None` when nothing was reached.
    fn close(&mut self) -> Option<([u8; 4], SmithayRectangle<i32, Physical>)> {
        let closed = self.rgba.take().zip(self.bounds.take());
        let Some((rgba, bounds)) = closed else {
            self.rectangles.clear();
            return None;
        };
        for rectangle in &mut self.rectangles {
            rectangle.loc -= bounds.loc;
        }
        Some((rgba, bounds))
    }

    fn drawn(&mut self) {
        self.rectangles.clear();
    }
}

fn draw_solid_batch<R: Renderer>(
    batch: &mut SolidBatch,
    frame: &mut R::Frame<'_, '_>,
    recorder: &performance::Recorder,
) -> Result<(), R::Error> {
    let Some((rgba, bounds)) = batch.close() else {
        return Ok(());
    };
    recorder.increment(Counter::RenderDraws);
    recorder.count(Counter::RenderPixelsDrawn, damage_pixels(&batch.rectangles));
    let result = frame.draw_solid(
        bounds,
        &batch.rectangles,
        managed::shell_premultiplied(rgba).into(),
    );
    batch.drawn();
    result
}

/// Per-output page-flip state kept separate from DRM handles for testability. At most one flip may
/// be in flight per output; intervening damage is deferred until vblank.
#[derive(Clone, Copy, Debug)]
pub(super) struct FlipState {
    awaiting_flip: bool,
    dirty: bool,
    /// Monotonic flip generation preventing a stale empty-frame timer from draining callbacks
    /// requested after a real flip.
    callback_generation: u64,
    pub(super) damage_revision: u64,
    idle_callback_generation: Option<u64>,
}

impl FlipState {
    pub(super) const fn new() -> Self {
        Self {
            awaiting_flip: false,
            dirty: true,
            callback_generation: 0,
            damage_revision: 0,
            idle_callback_generation: None,
        }
    }

    pub(super) const fn damaged(&mut self) {
        self.damage_revision = self.damage_revision.wrapping_add(1);
        self.dirty = true;
    }

    pub(super) const fn may_render(self) -> bool {
        !self.awaiting_flip && self.dirty
    }

    pub(super) const fn is_awaiting_flip(self) -> bool {
        self.awaiting_flip
    }

    /// A frame was composited. `queued` is false when it carried no damage and
    /// therefore produces no vblank.
    pub(super) const fn rendered(&mut self, queued: bool) {
        self.dirty = false;
        self.awaiting_flip = queued;
    }

    /// Records the real callback clock tick and retires an earlier empty-frame
    /// timer. Returns whether there was such a timer, for diagnostics.
    pub(super) const fn flip_completed(&mut self) -> bool {
        self.awaiting_flip = false;
        self.callback_generation = self.callback_generation.wrapping_add(1);
        self.idle_callback_generation.take().is_some()
    }

    /// Claims a stand-in wake-up timer for no-damage commits, which produce no vblank and would
    /// otherwise stall Wayland clients awaiting frame callbacks until unrelated output damage.
    /// Fires once per run of empty frames because one pending timer answers all subsequent ones.
    pub(super) const fn claim_idle_frame_callbacks(&mut self) -> Option<u64> {
        if self.idle_callback_generation.is_some() {
            return None;
        }
        let generation = self.callback_generation;
        self.idle_callback_generation = Some(generation);
        Some(generation)
    }

    /// Releases exactly the timer claim `generation` names. A stale timer from
    /// before a real flip cannot clear a newer empty frame's claim.
    pub(super) fn release_idle_frame_callbacks(&mut self, generation: u64) -> bool {
        if self.idle_callback_generation != Some(generation) {
            return false;
        }
        self.idle_callback_generation = None;
        true
    }

    /// VT release drops any in-flight flip's vblank in the kernel, so abandon the wait and force a
    /// redraw on resume.
    pub(super) const fn session_released(&mut self) -> bool {
        let abandoned = self.awaiting_flip;
        self.awaiting_flip = false;
        self.dirty = true;
        self.callback_generation = self.callback_generation.wrapping_add(1);
        self.idle_callback_generation = None;
        abandoned
    }
}

/// Validates the kernel vblank counter against monotonic timestamps because some drivers repeat
/// values or count flips instead of refreshes.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct FlipCadence {
    /// The vblank the previous presented frame completed on, as the kernel
    /// reported it. `None` before the first flip and after anything that
    /// breaks the count — a released session, a lost flip, a counter reset.
    previous: Option<u32>,
    /// Whether damage was already waiting when that flip completed.
    previous_pending: bool,
    /// When the kernel says that flip's vblank happened, and when the broker
    /// got round to handling its event. Two different clocks answering two
    /// different questions: see [`VblankReading`].
    previous_completed: Option<Duration>,
    previous_handled: Option<Duration>,
    /// What the counter has claimed, and what the clock says really passed,
    /// over the intervals checked since the last verdict.
    counted_refreshes: u64,
    elapsed_refreshes: u64,
    checked_intervals: u64,
    /// Whether this counter has ever repeated a value across two page flips.
    /// One occurrence settles the question for good: no argument makes two
    /// flips complete on one refresh.
    repeats_values: bool,
    /// Whether the counter counts refreshes. `None` until enough intervals
    /// have been checked to say — an absent answer, which is why a display
    /// publishes no cadence until its counter has earned one.
    counts_refreshes: Option<bool>,
}

/// Window size (64 intervals) for judging whether the vblank counter counts refreshes: tolerates
/// single odd intervals while settling within 1-2s.
/// Reset fresh each window so earlier 1:1 presentation cannot mask a per-flip counter later.
pub(super) const COUNTER_CHECK_INTERVALS: u64 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct VblankReading {
    /// The kernel's wrapping vblank counter, when the event carried one.
    pub(super) sequence: Option<u32>,
    /// Kernel monotonic timestamp at the vblank itself; used to validate the counter because it is
    /// unaffected by broker scheduling/load delays.
    /// `None` if omitted or on an incompatible clock.
    pub(super) completed: Option<Duration>,
    /// Broker monotonic timestamp when the event was handled, capturing broker stalls in perceived
    /// frame wait time.
    pub(super) handled: Duration,
    pub(super) refresh: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FlipInterval {
    /// Refresh periods elapsed per the display's vblank counter (1 = presented every refresh).
    /// `None` rather than 0 when the counter does not count refreshes or is not yet proven.
    pub(super) periods: Option<u64>,
    /// How many of those refreshes passed with a frame already waiting. Zero
    /// whenever `periods` is absent — a refresh nothing counted cannot be one
    /// the desktop is accused of missing.
    pub(super) missed: u64,
    /// How long the gap took on the broker's own clock. Always measured: it
    /// needs nothing from the display but the flip itself, which is what makes
    /// it the answer for a display whose counter cannot be believed.
    pub(super) elapsed: Duration,
    /// Whether a frame was already waiting when the earlier flip completed, so
    /// `elapsed` is a wait somebody had rather than a display that had nothing
    /// to show.
    pub(super) awaited: bool,
}

impl FlipCadence {
    /// Records a completed flip and returns the closed interval if counting was continuous.
    /// `pending` is whether another frame is already owed now.
    pub(super) fn presented(
        &mut self,
        reading: VblankReading,
        pending: bool,
    ) -> Option<FlipInterval> {
        let advance = self
            .previous
            .zip(reading.sequence)
            .map(|(previous, sequence)| raw_vblank_advance(previous, sequence));
        // What the counter is doing is settled before anything is measured
        // from it, so a reading can never be published and then disowned.
        if let Some(advance) = advance {
            self.check_counter(advance, reading);
        }
        let periods = match advance {
            Some(RawVblankAdvance::Forward(forward)) if self.counts_refreshes == Some(true) => {
                Some(u64::from(forward))
            }
            _ => None,
        };
        let interval = self.previous_handled.map(|handled| FlipInterval {
            periods,
            missed: match periods {
                // Only the refreshes between the two frames can have been
                // missed; the one this frame is on is the one it reached.
                Some(periods) if self.previous_pending => periods - 1,
                _ => 0,
            },
            elapsed: reading.handled.saturating_sub(handled),
            awaited: self.previous_pending,
        });
        // Always update `previous*` so a counter reset only drops the straddling interval while
        // keeping the new baseline and continuous clock tracking.
        self.previous = reading.sequence;
        self.previous_pending = pending;
        self.previous_completed = reading.completed;
        self.previous_handled = Some(reading.handled);
        interval
    }

    /// Resets continuity (e.g. VT switch loses the in-flight vblank), while preserving
    /// `counts_refreshes`/`repeats_values` because counter behavior is a driver property.
    pub(super) fn interrupted(&mut self) {
        self.previous = None;
        self.previous_pending = false;
        self.previous_completed = None;
        self.previous_handled = None;
    }

    /// Compares counter advance against kernel vblank timestamps over a window to distinguish
    /// per-refresh counters from per-flip counters (which only match while presenting every
    /// refresh).
    fn check_counter(&mut self, advance: RawVblankAdvance, reading: VblankReading) {
        if matches!(advance, RawVblankAdvance::Repeated) {
            self.repeats_values = true;
            self.counts_refreshes = Some(false);
        }
        let (RawVblankAdvance::Forward(forward), Some(previous)) =
            (advance, self.previous_completed)
        else {
            return;
        };
        let Some(completed) = reading.completed else {
            return;
        };
        let Some(elapsed) = refreshes_in(completed.saturating_sub(previous), reading.refresh)
        else {
            return;
        };
        self.counted_refreshes = self.counted_refreshes.saturating_add(u64::from(forward));
        self.elapsed_refreshes = self.elapsed_refreshes.saturating_add(elapsed);
        self.checked_intervals = self.checked_intervals.saturating_add(1);
        if self.checked_intervals < COUNTER_CHECK_INTERVALS {
            return;
        }
        // Allow 1 refresh + 12.5% slack in both directions for millihertz mode rounding and clock
        // drift.
        let tolerance = 1 + self.elapsed_refreshes / 8;
        let counts = self.counted_refreshes.abs_diff(self.elapsed_refreshes) <= tolerance;
        self.counts_refreshes = Some(counts && !self.repeats_values);
        self.counted_refreshes = 0;
        self.elapsed_refreshes = 0;
        self.checked_intervals = 0;
    }
}

/// How many of a display's refreshes an elapsed time covers, to the nearest
/// whole one. `None` when the display declares no refresh period, which leaves
/// its counter unchecked rather than checked against nothing.
fn refreshes_in(elapsed: Duration, refresh: Duration) -> Option<u64> {
    let refresh = u64::try_from(refresh.as_nanos())
        .ok()
        .filter(|refresh| *refresh > 0)?;
    let elapsed = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
    Some(elapsed.saturating_add(refresh / 2) / refresh)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrameCallbackCause {
    PageFlip,
    IdleTimer,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct FrameCallbackReport {
    pub(super) callbacks: u64,
    pub(super) trees: u64,
    pub(super) cross_output_suppressed: u64,
}

pub(super) fn pending_frame_callbacks(surface: &WlSurface) -> u64 {
    let mut pending = 0_u64;
    with_surfaces_surface_tree(surface, |_, states| {
        pending = pending.saturating_add(
            states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .len() as u64,
        );
    });
    pending
}

fn pending_presentation_feedback(surface: &WlSurface) -> u64 {
    let mut pending = 0_u64;
    with_surfaces_surface_tree(surface, |_, states| {
        pending = pending.saturating_add(
            states
                .cached_state
                .get::<PresentationFeedbackCachedState>()
                .current()
                .callbacks
                .len() as u64,
        );
    });
    pending
}

/// Discards feedback on hidden surfaces so a later unrelated commit cannot report unseen content as
/// presented.
fn collect_presentation_tree(
    surface: &WlSurface,
    output: &Output,
    states: &RenderElementStates,
    presented: &mut OutputPresentationFeedback,
    empty_flags: bool,
) -> u64 {
    let before = pending_presentation_feedback(surface);
    take_presentation_feedback_surface_tree(
        surface,
        presented,
        |candidate, _| {
            states
                .element_was_presented(candidate)
                .then(|| output.clone())
        },
        |candidate, _| {
            if empty_flags {
                wp_presentation_feedback::Kind::empty()
            } else {
                surface_presentation_feedback_flags_from_states(candidate, states)
            }
        },
    );
    let after_presented = pending_presentation_feedback(surface);
    let presented_count = before.saturating_sub(after_presented);

    if after_presented != 0 {
        let mut discarded = OutputPresentationFeedback::new(output);
        take_presentation_feedback_surface_tree(
            surface,
            &mut discarded,
            |_, _| Some(output.clone()),
            |_, _| wp_presentation_feedback::Kind::empty(),
        );
        // Dropping the container emits `discarded` for every callback it took.
        let discarded_count =
            after_presented.saturating_sub(pending_presentation_feedback(surface));
        performance::recorder().count(Counter::PresentationFeedbackDiscarded, discarded_count);
        let output_key = performance::normalized_key(&output.name());
        record_output_count(
            &output_key,
            "presentation_feedback_discarded",
            discarded_count,
        );
    }

    presented_count
}

/// Retaining SurfaceBuffer clones keeps buffers alive until the next flip; dropping the final clone
/// emits wl_buffer.release and syncobj signals.
fn collect_presented_buffers(
    surface: &WlSurface,
    states: &RenderElementStates,
    buffers: &mut Vec<SurfaceBuffer>,
) {
    with_surfaces_surface_tree(surface, |candidate, surface_states| {
        if !states.element_was_presented(candidate) {
            return;
        }
        let Some(renderer_state) = surface_states
            .data_map
            .get::<RendererSurfaceStateUserData>()
        else {
            return;
        };
        if let Some(buffer) = renderer_state.lock().unwrap().buffer().cloned() {
            buffers.push(buffer);
        }
    });
}

pub(super) fn collect_output_presentation(
    output: &Output,
    windows: &[WindowSnapshot],
    inlays: &[InlaySnapshot],
    client_cursor_surface: Option<&ClientCursorSurfaceSnapshot>,
    client_dnd_icon: Option<&ClientDndIconSnapshot>,
    states: &RenderElementStates,
) -> FrameSubmission {
    let mut presentation = OutputPresentationFeedback::new(output);
    let mut feedbacks = 0_u64;
    let mut client_buffers = Vec::new();
    for window in windows {
        collect_presented_buffers(&window.surface, states, &mut client_buffers);
        for popup in &window.popups {
            collect_presented_buffers(&popup.surface, states, &mut client_buffers);
        }
        if window.callback_output.as_ref() != Some(output) {
            continue;
        }
        feedbacks = feedbacks.saturating_add(collect_presentation_tree(
            &window.surface,
            output,
            states,
            &mut presentation,
            false,
        ));
        for popup in &window.popups {
            feedbacks = feedbacks.saturating_add(collect_presentation_tree(
                &popup.surface,
                output,
                states,
                &mut presentation,
                false,
            ));
        }
    }
    for inlay in inlays {
        collect_presented_buffers(&inlay.surface, states, &mut client_buffers);
        if inlay.callback_output.as_ref() == Some(output) {
            feedbacks = feedbacks.saturating_add(collect_presentation_tree(
                &inlay.surface,
                output,
                states,
                &mut presentation,
                false,
            ));
        }
    }
    if let Some(cursor) = client_cursor_surface {
        collect_presented_buffers(&cursor.surface, states, &mut client_buffers);
        if cursor.callback_output.as_ref() == Some(output) {
            feedbacks = feedbacks.saturating_add(collect_presentation_tree(
                &cursor.surface,
                output,
                states,
                &mut presentation,
                true,
            ));
        }
    }
    if let Some(icon) = client_dnd_icon {
        collect_presented_buffers(&icon.surface, states, &mut client_buffers);
        if icon.callback_output.as_ref() == Some(output) {
            feedbacks = feedbacks.saturating_add(collect_presentation_tree(
                &icon.surface,
                output,
                states,
                &mut presentation,
                false,
            ));
        }
    }
    FrameSubmission::new(
        presentation,
        feedbacks,
        performance::normalized_key(&output.name()),
        client_buffers,
    )
}

pub(super) fn abandon_in_flight_frame<E>(
    flip: &mut FlipState,
    consume_pending: impl FnOnce() -> std::result::Result<(), E>,
) -> std::result::Result<bool, E> {
    let abandoned = flip.awaiting_flip;
    let result = if abandoned {
        consume_pending().map(|()| true)
    } else {
        Ok(false)
    };
    // Clear the broker-side ownership even when Smithay reports an error. The
    // caller resets the swapchain after this helper, so neither layer retains
    // a frame that can never receive a vblank.
    flip.session_released();
    result
}

pub(super) fn abandon_surface_frame(surface: &mut SurfaceRuntime) {
    surface.frame_observation.invalidate();
    // A queued render daemon frame will never flip either; the next frame
    // re-proves the scanout custody it held.
    if let Some(state) = surface.daemon_scanout_mut() {
        state.abandon();
    }
    let (managed, flip) = surface.kms();
    let result = abandon_in_flight_frame(flip, || managed.frame_submitted().map(|_| ()));
    // `frame_submitted` consumes Smithay's pending_frame. Reset only after
    // that consumption; reset_buffers alone does not clear pending_frame.
    managed.reset_buffers();
    // The next flip cannot be measured from one this display never completed,
    // and the refreshes in between belong to whoever held the VT.
    surface.flip_cadence.interrupted();
    match result {
        Ok(true) => {
            info!(event = "in_flight_flip_abandoned", output = %surface.output.name());
        }
        Ok(false) => {}
        Err(error) => {
            warn!(
                event = "abandoned_flip_release_failed",
                output = %surface.output.name(),
                %error
            );
        }
    }
}

/// Everything one frame is composed from, other than the display it is being
/// composed for. A scanned-out frame and a captured one differ only in which
/// buffers they draw through, so both state the composition the same way.
pub(super) struct FrameComposition<'a> {
    pub(super) gpu_scene: &'a GpuScene,
    pub(super) public_capture: bool,
    pub(super) background_rgba: [u8; 4],
    pub(super) pointer: crate::model::Point,
    pub(super) cursor: &'a [CursorSpan],
    /// The current pointer client's drawable cursor surface when generation
    /// policy selected it. Absent keeps the mandatory span fallback.
    pub(super) client_cursor_surface: Option<&'a ClientCursorSurfaceSnapshot>,
    /// What stays of `cursor` when a client's cursor surface stands in for
    /// it: the pointer's companion alone, so the creature beside a program's
    /// own pointer is still drawn. Empty for a capture, which never shows it.
    pub(super) companion: &'a [CursorSpan],
    /// The optional client-provided core Wayland drag icon. It follows the
    /// pointer but remains a normal client surface tree, with its own damage,
    /// buffers, scale, and frame callbacks.
    pub(super) client_dnd_icon: Option<&'a ClientDndIconSnapshot>,
    /// Mutable per-display state: cursor spans are placed onto this display's device grid during
    /// composition to track cursor damage.
    pub(super) cursor_art: &'a mut ShellArtState,
    /// Blends spans into one hardware cursor-plane image, superseding `cursor_art` when composed;
    /// offscreen captures have no plane so they always draw spans.
    pub(super) cursor_plane: &'a mut CursorPlaneState,
    /// Optional per-output hardware cursor CPU color-LUT cache and active
    /// output color transform (`OutputBacking::Kms` only).
    pub(super) cursor_lut: Option<(
        &'a mut cursor_lut::CursorLutCache,
        cursor_lut::OutputCursorColor,
    )>,
    pub(super) foreground_art: &'a mut ShellArtState,
    pub(super) foreground: &'a [SolidSceneElement],
    pub(super) foreground_revision: u64,
    pub(super) overlay_art: &'a mut ShellArtState,
    pub(super) decorative_overlay: &'a crate::desktop_protocol::DecorativeOverlay,
    pub(super) overlay_revision: u64,
    /// Broker-owned fallback overlay composed on top of the shell when
    /// automatic desktop recovery stopped and manual reload is needed.
    /// Absent during normal operation, captures, and locked sessions.
    pub(super) broker_notice: Option<(&'a [RasterSceneElement], u64)>,
    pub(super) scene: &'a [SolidSceneElement],
    pub(super) scene_rasters: &'a [RasterSceneElement],
    /// Monotonic revision bumped whenever the broker adopts a new scene, letting displays detect
    /// unchanged art without walking elements.
    pub(super) scene_revision: u64,
    /// Whether this scene is a modal plane above every client-provided
    /// surface, rather than ordinary shell chrome below inlays and the
    /// frontmost window's popups.
    pub(super) scene_plane: ScenePlane,
    /// Per-display retained scene art, kept separate from `background_art` (on opposite sides of
    /// windows) so shell chrome repaints do not damage the desktop behind stationary windows.
    pub(super) scene_art: &'a mut ShellArtState,
    /// The client surfaces the shell set into its own art, front to back.
    pub(super) inlays: &'a [InlaySnapshot],
    pub(super) background: &'a [SolidSceneElement],
    pub(super) background_rasters: &'a [RasterSceneElement],
    pub(super) background_revision: u64,
    pub(super) background_art: &'a mut ShellArtState,
    /// Retained desktop background shader state and broker elapsed time; `None` when effects are
    /// disabled or an exclusive plane is active.
    pub(super) background_layer: Option<(&'a mut BackgroundLayer, std::time::Duration)>,
    pub(super) windows: &'a [WindowSnapshot],
    /// A retained broker-owned still replacing the live client/background
    /// planes, while present. The generation scene and cursor remain live.
    pub(super) held_desktop: Option<HeldFrameComposition<'a>>,
    /// The particles alive as this frame is presented, front to back:
    /// nothing for a capture, a lock or credential plane, or while the
    /// person has turned screen effects off for the session.
    pub(super) particles: &'a [crate::desktop_protocol::Particle],
}

pub(super) struct HeldFrameComposition<'a> {
    pub(super) rasters: &'a [RasterSceneElement],
    pub(super) revision: u64,
}

/// Omit empty roles; a full-output transparent element blocks overlay planes and direct scanout.
pub(super) fn shell_art_element(
    art: &ShellArtState,
    grid: scene::OutputGrid,
    occlusion_budget: &mut usize,
) -> Option<ShellArtRenderElement> {
    art.draws_anything()
        .then(|| art.element(grid, occlusion_budget))
}

/// Device-grid placement for a fitted window (whole pixels for black client area and inner picture,
/// plus rescale factor).
/// Each edge is rounded independently so adjacent windows or displays meet seamlessly at one pixel.
struct FittedGrid {
    viewport: SmithayRectangle<i32, Physical>,
    picture: SmithayRectangle<i32, Physical>,
    /// Where the surface's own corner lands before the rescale, which is the
    /// point the rescale holds still.
    surface_origin: SmithayPoint<i32, Physical>,
    factor: SmithayScale<f64>,
}

impl FittedGrid {
    fn new(picture: &ContentPicture, origin: Rect, scale: f64) -> Self {
        let x = |value: f64| ((value - f64::from(origin.x)) * scale).round() as i32;
        let y = |value: f64| ((value - f64::from(origin.y)) * scale).round() as i32;
        let edges = |left: i32, top: i32, right: i32, bottom: i32| {
            SmithayRectangle::<i32, Physical>::new(
                (left, top).into(),
                ((right - left).max(0), (bottom - top).max(0)).into(),
            )
        };
        let viewport = picture.viewport;
        let viewport = edges(
            x(f64::from(viewport.x)),
            y(f64::from(viewport.y)),
            x(f64::from(viewport.right())),
            y(f64::from(viewport.bottom())),
        );
        let shown = edges(
            x(picture.x),
            y(picture.y),
            x(picture.x + picture.width),
            y(picture.y + picture.height),
        );
        let factor = SmithayScale::from((
            f64::from(shown.size.w) / (f64::from(picture.source.width) * scale),
            f64::from(shown.size.h) / (f64::from(picture.source.height) * scale),
        ));
        let surface_origin = SmithayPoint::from((
            shown.loc.x - (f64::from(picture.source.x) * scale * factor.x).round() as i32,
            shown.loc.y - (f64::from(picture.source.y) * scale * factor.y).round() as i32,
        ));
        Self {
            viewport,
            picture: shown,
            surface_origin,
            factor,
        }
    }
}

fn fitted_filter(scaling: ContentScaling) -> Option<TextureFilter> {
    match scaling {
        ContentScaling::Smooth => None,
        ContentScaling::Pixelated => Some(TextureFilter::Nearest),
    }
}

/// Front-to-back surface elements for a window (shared by scanout and capture). Fitted windows
/// rescale around the surface corner (plane-eligible only when smooth), crop to the picture, and
/// pad with opaque black.
fn untransformed_window_surface_elements(
    renderer: &mut GlesRenderer,
    window: &WindowSnapshot,
    origin: Rect,
    scale: f64,
) -> Vec<SeedDeskRenderElement> {
    let Some(fitted) = window.fitted.as_ref() else {
        return source_elements_from_surface_tree(
            renderer,
            &window.surface,
            SmithayPoint::<i32, Physical>::from((
                (f64::from(window.origin.x - origin.x) * scale).round() as i32,
                (f64::from(window.origin.y - origin.y) * scale).round() as i32,
            )),
            scale,
            window
                .visual
                .as_ref()
                .map_or(1.0, |value| f32::from(value.opacity) / 1000.0),
            Kind::Unspecified,
        );
    };
    let grid = FittedGrid::new(&fitted.picture, origin, scale);
    let mut elements = Vec::new();
    if !grid.picture.is_empty() {
        elements.extend(
            source_elements_from_surface_tree::<WindowSurfaceRenderElement>(
                renderer,
                &window.surface,
                grid.surface_origin,
                scale,
                window
                    .visual
                    .as_ref()
                    .map_or(1.0, |value| f32::from(value.opacity) / 1000.0),
                Kind::Unspecified,
            )
            .into_iter()
            .map(|element| {
                RescaleRenderElement::from_element(
                    element.filtered(fitted_filter(fitted.scaling)),
                    grid.surface_origin,
                    grid.factor,
                )
            })
            .filter_map(|element| CropRenderElement::from_element(element, scale, grid.picture))
            .map(SeedDeskRenderElement::Fitted),
        );
    }
    if !grid.viewport.is_empty() {
        elements.push(SeedDeskRenderElement::Solid(SolidColorRenderElement::new(
            fitted.letterbox.clone(),
            grid.viewport,
            CommitCounter::default(),
            [
                0.0_f32,
                0.0,
                0.0,
                window
                    .visual
                    .as_ref()
                    .map_or(1.0, |value| f32::from(value.opacity) / 1000.0),
            ],
            Kind::Unspecified,
        )));
    }
    elements
}

/// Draws a window's floating popup or X11 menu on one device grid. For fitted windows, scales
/// around the parent's corner with the same filter, but does not crop to the picture so menus can
/// overhang.
fn untransformed_window_popup_elements(
    renderer: &mut GlesRenderer,
    window: &WindowSnapshot,
    popup: &PopupSnapshot,
    origin: Rect,
    scale: f64,
) -> Vec<SeedDeskRenderElement> {
    let Some(fitted) = window.fitted.as_ref() else {
        return source_elements_from_surface_tree(
            renderer,
            &popup.surface,
            SmithayPoint::<i32, Physical>::from((
                (f64::from(popup.origin.x - origin.x) * scale).round() as i32,
                (f64::from(popup.origin.y - origin.y) * scale).round() as i32,
            )),
            scale,
            window
                .visual
                .as_ref()
                .map_or(1.0, |value| f32::from(value.opacity) / 1000.0),
            Kind::Unspecified,
        );
    };
    let grid = FittedGrid::new(&fitted.picture, origin, scale);
    let offset = popup.origin - window.placement.anchor;
    let location = SmithayPoint::<i32, Physical>::from((
        grid.surface_origin.x + (f64::from(offset.x) * scale).round() as i32,
        grid.surface_origin.y + (f64::from(offset.y) * scale).round() as i32,
    ));
    source_elements_from_surface_tree::<WindowSurfaceRenderElement>(
        renderer,
        &popup.surface,
        location,
        scale,
        window
            .visual
            .as_ref()
            .map_or(1.0, |value| f32::from(value.opacity) / 1000.0),
        Kind::Unspecified,
    )
    .into_iter()
    .map(|element| {
        SeedDeskRenderElement::FittedOverlay(RescaleRenderElement::from_element(
            element.filtered(fitted_filter(fitted.scaling)),
            grid.surface_origin,
            grid.factor,
        ))
    })
    .collect()
}

/// The screen magnifier: the amount and optional source rectangle declared by
/// the generation. Resource fitting is generic; which target to follow stays
/// in generation policy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Magnifier {
    pub(super) percent: u32,
    pub(super) pointer: crate::model::Point,
    anchor: Option<Rect>,
}

impl Magnifier {
    pub(super) fn new(zoom_percent: Option<u32>, pointer: crate::model::Point) -> Self {
        Self {
            percent: zoom_percent
                .unwrap_or(100)
                .clamp(100, crate::desktop_protocol::MAX_ZOOM_PERCENT),
            pointer,
            anchor: None,
        }
    }

    /// Centers magnification on a valid anchor rect; outputs not containing it stay unmagnified and
    /// input coordinates never change. Empty/invalid rects fall back to pointer tracking.
    pub(super) fn with_anchor(mut self, anchor: Option<Rect>) -> Self {
        self.anchor = anchor.filter(|area| area.width > 0 && area.height > 0);
        self
    }

    /// Source viewport in device pixels for `grid`: the whole output unless magnified under the
    /// pointer/anchor, mapped so the pointer's fraction across the display matches the viewport and
    /// reaches each edge together.
    pub(super) fn viewport(self, grid: scene::OutputGrid) -> SmithayRectangle<i32, Physical> {
        let whole = SmithayRectangle::from_size((grid.device_width, grid.device_height).into());
        let rectangle = grid.rectangle;
        let (anchor_x, anchor_y) = self
            .anchor
            .map_or((self.pointer.x, self.pointer.y), |area| {
                (
                    f64::from(area.x) + f64::from(area.width) / 2.0,
                    f64::from(area.y) + f64::from(area.height) / 2.0,
                )
            });
        let inside = anchor_x >= f64::from(rectangle.x)
            && anchor_y >= f64::from(rectangle.y)
            && anchor_x < f64::from(rectangle.x) + f64::from(rectangle.width)
            && anchor_y < f64::from(rectangle.y) + f64::from(rectangle.height);
        if self.percent <= 100 || !inside || grid.device_width < 1 || grid.device_height < 1 {
            return whole;
        }
        let shown = 100.0 / f64::from(self.percent);
        let width =
            ((f64::from(grid.device_width) * shown).round() as i32).clamp(1, grid.device_width);
        let height =
            ((f64::from(grid.device_height) * shown).round() as i32).clamp(1, grid.device_height);
        let scale = f64::from(grid.scale_percent) / 100.0;
        let across = (anchor_x - f64::from(rectangle.x)) * scale;
        let down = (anchor_y - f64::from(rectangle.y)) * scale;
        let (x, y) = if self.anchor.is_some() {
            (
                across - f64::from(width) / 2.0,
                down - f64::from(height) / 2.0,
            )
        } else {
            (across * (1.0 - shown), down * (1.0 - shown))
        };
        let x = (x.round() as i32).clamp(0, grid.device_width - width);
        let y = (y.round() as i32).clamp(0, grid.device_height - height);
        SmithayRectangle::new((x, y).into(), (width, height).into())
    }

    pub(super) fn magnifies(self, grid: scene::OutputGrid) -> bool {
        let viewport = self.viewport(grid);
        viewport.size.w < grid.device_width || viewport.size.h < grid.device_height
    }
}

/// Zero occlusion budget prevents client presentation feedback from inferring privacy indicators
/// above.
pub(super) fn unmagnified_element(
    renderer: &mut GlesRenderer,
    raster_cache: &mut RasterTextureCache,
    art: &mut ShellArtState,
    shown: &crate::desktop_protocol::UnmagnifiedArt,
    revision: u64,
    grid: scene::OutputGrid,
    magnifier: Magnifier,
) -> Option<ShellArtRenderElement> {
    if shown.is_empty() || !magnifier.magnifies(grid) {
        return None;
    }
    art.refresh(&shown.elements, &shown.rasters, revision, grid);
    if let Err(error) = art.repaint(renderer, raster_cache, grid) {
        managed::content_failed(&error);
        eprintln!("shell_art_texture_unavailable role=unmagnified error={error:#}");
    }
    shell_art_element(art, grid, &mut 0)
}

/// Clips the source picture before fitting it to a connector's upright grid.
/// Both device-backed presentation and the software harness use this operation.
pub(super) fn fit_output_elements(
    surface: &mut SurfaceRuntime,
    unmagnified: Option<ShellArtRenderElement>,
    mut elements: Vec<SeedDeskRenderElement>,
    grid: scene::OutputGrid,
    background_rgba: [u8; 4],
    magnifier: Magnifier,
) -> Vec<impl RenderElement<GlesRenderer>> {
    if surface.mirror_of.is_some() {
        // The clear color is part of the source picture too. Keep it in
        // the fitted composition while the physical output clears black.
        // This buffer retains its damage identity across cursor-only frames.
        surface.mirror_background.update(
            (grid.device_width, grid.device_height),
            managed::shell_rgba(background_rgba),
        );
        elements.push(
            SolidColorRenderElement::from_buffer(
                &surface.mirror_background,
                (0, 0),
                1.0,
                1.0,
                Kind::Unspecified,
            )
            .into(),
        );
    }
    // Clip source elements before fitting so edge-crossing windows cannot leak into letterbox bars
    // (and magnified viewports shift to origin first).
    // Unmagnified art fits over the whole picture in front of everything else to stay crisp.
    let native = surface.mode.size();
    let target = surface
        .orientation
        .size(i32::from(native.0), i32::from(native.1));
    let source_scale = f64::from(grid.scale_percent) / 100.0;
    let fit = |elements: Vec<SeedDeskRenderElement>, viewport: SmithayRectangle<i32, Physical>| {
        let reference = SmithayRectangle::from_size(viewport.size);
        let elements = elements
            .into_iter()
            .filter_map(move |element| {
                CropRenderElement::from_element(element, source_scale, viewport)
            })
            .map(move |element| {
                smithay::backend::renderer::element::utils::RelocateRenderElement::from_element(
                    element,
                    SmithayPoint::<i32, Physical>::from((-viewport.loc.x, -viewport.loc.y)),
                    smithay::backend::renderer::element::utils::Relocate::Relative,
                )
            });
        smithay::backend::renderer::element::utils::constrain_render_elements(
            elements,
            (0, 0),
            SmithayRectangle::from_size(target.into()),
            reference,
            smithay::backend::renderer::element::utils::ConstrainScaleBehavior::Fit,
            smithay::backend::renderer::element::utils::ConstrainAlign::CENTER,
            source_scale,
        )
    };
    let whole = SmithayRectangle::from_size((grid.device_width, grid.device_height).into());
    let mut fitted: Vec<_> = unmagnified
        .map(|element| fit(vec![SeedDeskRenderElement::from(element)], whole))
        .into_iter()
        .flatten()
        .collect();
    fitted.extend(fit(elements, magnifier.viewport(grid)));
    fitted
}

/// Emits an inlay's surface tree cropped to its shell-allocated box, preventing oversized client
/// buffers from painting across the shell.
fn push_inlay_elements(
    elements: &mut Vec<SeedDeskRenderElement>,
    renderer: &mut GlesRenderer,
    inlay: &InlaySnapshot,
    origin: Rect,
    scale: f64,
) {
    if !rectangles_intersect(inlay.rectangle, origin) {
        return;
    }
    let physical = |x: i32, y: i32| {
        SmithayPoint::<i32, Physical>::from((
            (f64::from(x) * scale).round() as i32,
            (f64::from(y) * scale).round() as i32,
        ))
    };
    let location = physical(inlay.rectangle.x - origin.x, inlay.rectangle.y - origin.y);
    let crop = SmithayRectangle::<i32, Physical>::new(
        location,
        SmithaySize::from((
            (f64::from(inlay.rectangle.width) * scale).round() as i32,
            (f64::from(inlay.rectangle.height) * scale).round() as i32,
        )),
    );
    elements.extend(
        source_elements_from_surface_tree::<WindowSurfaceRenderElement>(
            renderer,
            &inlay.surface,
            location,
            scale,
            1.0,
            Kind::Unspecified,
        )
        .into_iter()
        .filter_map(|element| CropRenderElement::from_element(element, scale, crop))
        .map(SeedDeskRenderElement::from),
    );
}

/// Pointer subset of `FrameComposition` needed even when the render daemon draws the rest.
/// Frame stacking invariant: frontmost popups/inlays sit above ordinary shell scenes (reversed only
/// for modal scenes) matching hit-testing; window rects are logical while shell art is in scanout
/// pixels.
pub(super) struct PointerComposition<'a> {
    pub(super) pointer: crate::model::Point,
    pub(super) cursor: &'a [CursorSpan],
    pub(super) client_cursor_surface: Option<&'a ClientCursorSurfaceSnapshot>,
    /// What is drawn instead of `cursor` when the client's surface is: the
    /// pointer's companion alone ([`FrameComposition::companion`]).
    pub(super) companion: &'a [CursorSpan],
    pub(super) cursor_art: &'a mut ShellArtState,
    pub(super) cursor_plane: &'a mut CursorPlaneState,
    pub(super) cursor_lut: Option<(
        &'a mut cursor_lut::CursorLutCache,
        cursor_lut::OutputCursorColor,
    )>,
}

/// Front-to-back pointer elements: client cursor surface, single-image cursor-plane arrow, or
/// fallback spans. Placed foremost and spends `occlusion_budget` first.
pub(super) fn pointer_elements(
    renderer: &mut GlesRenderer,
    grid: scene::OutputGrid,
    composition: PointerComposition<'_>,
    occlusion_budget: &mut usize,
) -> Vec<SeedDeskRenderElement> {
    let PointerComposition {
        pointer,
        cursor,
        client_cursor_surface,
        companion,
        cursor_art,
        cursor_plane,
        cursor_lut,
    } = composition;
    let origin = grid.rectangle;
    let scale = f64::from(grid.scale_percent) / 100.0;
    let physical = |x: i32, y: i32| {
        SmithayPoint::<i32, Physical>::from((
            (f64::from(x) * scale).round() as i32,
            (f64::from(y) * scale).round() as i32,
        ))
    };
    let client_cursor_surface = client_cursor_surface.filter(|cursor| {
        cursor.surface.is_alive()
            && grid.rectangle.contains(pointer)
            && rectangles_intersect(cursor.rectangle, origin)
    });
    let client_cursor_elements = client_cursor_surface.and_then(|cursor| {
        let (alpha, kind) = if cursor.withheld {
            (0.0, Kind::Unspecified)
        } else {
            (1.0, Kind::Cursor)
        };
        let mut elements: Vec<WindowSurfaceRenderElement> = source_elements_from_surface_tree(
            renderer,
            &cursor.surface,
            physical(cursor.origin.x - origin.x, cursor.origin.y - origin.y),
            scale,
            alpha,
            kind,
        );
        for element in &mut elements {
            element.no_opaque_regions = true;
        }
        let elements: Vec<SeedDeskRenderElement> = elements
            .into_iter()
            .map(SeedDeskRenderElement::from)
            .collect();
        (!elements.is_empty()).then_some(elements)
    });
    let draws_client_cursor = client_cursor_elements.is_some()
        && !client_cursor_surface.is_some_and(|cursor| cursor.withheld);
    // A client's own pointer replaces the generation's, but not the creature
    // keeping it company, which stands behind it.
    let declared_cursor: &[CursorSpan] = if draws_client_cursor {
        companion
    } else {
        cursor
    };
    // Batch spans instead of marking runs `Kind::Cursor`, which would allocate/discard a scanout
    // buffer and FB per anti-aliased run (~100/frame).
    // When `cursor_plane` supplies one composite arrow image, the spans stand down to avoid
    // double-drawing.
    let planed_cursor = if managed::active() {
        cursor_plane.refresh(renderer, grid, &[]);
        false
    } else if let Some((cache, color)) = cursor_lut {
        cursor_plane.refresh_with_lut(renderer, grid, declared_cursor, pointer, cache, &color)
    } else {
        cursor_plane.refresh(renderer, grid, declared_cursor)
    };
    cursor_art.refresh_cursor(
        pointer,
        grid,
        if planed_cursor { &[] } else { declared_cursor },
    );
    let mut elements = client_cursor_elements.unwrap_or_default();
    // Client cursors use `Kind::Cursor` for hardware cursor-plane scanout, falling back to
    // generation spans if empty/late/unimportable.
    // Pre-composed arrow elements likewise enable atomic plane-only moves (or single-quad fallback
    // if rejected).
    if planed_cursor {
        if let Some(element) = cursor_plane.element(pointer, grid) {
            elements.push(SeedDeskRenderElement::from(element));
        }
    }
    // Omit front shell-art elements when empty so a blank full-output rect does not block client
    // windows from hardware overlay planes (see `shell_art_element`).
    elements.extend(
        shell_art_element(cursor_art, grid, occlusion_budget).map(SeedDeskRenderElement::from),
    );
    elements
}

pub(super) fn frame_elements(
    renderer: &mut GlesRenderer,
    raster_cache: &mut RasterTextureCache,
    grid: scene::OutputGrid,
    composition: FrameComposition<'_>,
) -> Vec<SeedDeskRenderElement> {
    let FrameComposition {
        gpu_scene,
        public_capture,
        background_rgba,
        pointer,
        cursor,
        client_cursor_surface,
        companion,
        client_dnd_icon,
        cursor_art,
        cursor_plane,
        cursor_lut,
        foreground_art,
        foreground,
        foreground_revision,
        overlay_art,
        decorative_overlay,
        overlay_revision,
        broker_notice,
        scene,
        scene_rasters,
        scene_revision,
        scene_plane,
        scene_art,
        inlays,
        background,
        background_rasters,
        background_revision,
        background_art,
        background_layer,
        windows,
        held_desktop,
        particles,
    } = composition;
    // Security: on `ScenePlane::Exclusive` (lock/trusted sheets), drop all client windows, inlays,
    // and DnD icons rather than covering them (matching `RenderDaemonHost::set_frame_surfaces`) so
    // zoom, mirror, rotation, or overlays cannot leak them.
    let (windows, inlays, client_dnd_icon) = if scene_plane == ScenePlane::Exclusive {
        (&[][..], &[][..], None)
    } else {
        (windows, inlays, client_dnd_icon)
    };
    let origin = grid.rectangle;
    let scale = f64::from(grid.scale_percent) / 100.0;
    let physical = |x: i32, y: i32| {
        SmithayPoint::<i32, Physical>::from((
            (f64::from(x) * scale).round() as i32,
            (f64::from(y) * scale).round() as i32,
        ))
    };
    // The cursor and the scene share one occlusion budget, because they stand
    // in one front-to-back list: what the cursor spends is spent for the scene
    // behind it too.
    let mut occlusion_budget = MAX_OCCLUDING_RUNS;
    let pointer_elements = pointer_elements(
        renderer,
        grid,
        PointerComposition {
            pointer,
            cursor,
            client_cursor_surface,
            companion,
            cursor_art,
            cursor_plane,
            cursor_lut,
        },
        &mut occlusion_budget,
    );
    let (boxes, backdrops, presentations) = if public_capture {
        (
            &gpu_scene.capture_boxes,
            &gpu_scene.capture_backdrops,
            &gpu_scene.capture_presentations,
        )
    } else {
        (
            &gpu_scene.scene_boxes,
            &gpu_scene.scene_backdrops,
            &gpu_scene.scene_presentations,
        )
    };
    let repository_theme = gpu_scene
        .theme_hint
        .as_ref()
        .is_some_and(crate::desktop_protocol::ActiveThemeHint::is_repository_theme);
    let private_input = repository_theme
        && (!presentations.is_empty()
            || !gpu_scene.scene_decorations.is_empty()
            || !decorative_overlay.is_empty())
        && windows.iter().any(|window| window.private_input);
    let hidden = if !public_capture && private_input {
        gpu_scene.scene_decorations.as_slice()
    } else {
        &[]
    };
    if scene_art.hidden_decorations != hidden {
        scene_art.hidden_decorations.clear();
        scene_art.hidden_decorations.extend_from_slice(hidden);
        scene_art.composed = None;
    }
    // Flatten the matching chrome in the same frame as the windows.
    // Preserve the placement of ordinary runs and the original scene
    // for subsequent frames, including when the revision stays the same.
    let mut presentations = Cow::Borrowed(presentations.as_slice());
    if private_input
        && presentations
            .iter()
            .any(|run| run.deform.is_some() || run.effect.is_some())
    {
        for run in presentations.to_mut() {
            run.deform = None;
            run.effect = None;
        }
    }
    let presentations = presentations.as_ref();
    if let Some(held) = held_desktop.as_ref() {
        if boxes.is_empty() && backdrops.is_empty() && presentations.is_empty() {
            scene_art.refresh_with_raster_base(
                scene,
                scene_rasters,
                scene_revision,
                held.rasters,
                held.revision,
                grid,
            );
        } else {
            // A backdrop over the held picture cuts its composition: the
            // picture stands in the deepest layer, behind every backdrop.
            scene_art.refresh_with_optional_raster_base(
                scene,
                scene_rasters,
                scene_revision,
                Some((held.rasters, held.revision)),
                boxes,
                backdrops,
                presentations,
                grid,
            );
        }
    } else {
        scene_art.refresh_with_optional_raster_base(
            scene,
            scene_rasters,
            scene_revision,
            None,
            boxes,
            backdrops,
            presentations,
            grid,
        );
    }
    let foreground_solids = if scene_plane == ScenePlane::Exclusive || held_desktop.is_some() {
        &[]
    } else {
        foreground
    };
    let has_broker_notice = broker_notice.filter(|_| !public_capture).is_some();
    let foreground_rev = if scene_plane == ScenePlane::Exclusive || held_desktop.is_some() {
        0
    } else {
        foreground_revision.wrapping_mul(2).wrapping_add(1)
    };
    if let Some((notice, notice_revision)) = broker_notice.filter(|_| !public_capture) {
        foreground_art.refresh_with_optional_raster_base(
            foreground_solids,
            notice,
            foreground_rev,
            Some((&[], notice_revision)),
            &[],
            &[],
            &[],
            grid,
        );
    } else {
        foreground_art.refresh(foreground_solids, &[], foreground_rev, grid);
    }
    let overlay_visible = !public_capture
        && scene_plane != ScenePlane::Exclusive
        && !private_input
        && held_desktop.is_none();
    if overlay_visible {
        overlay_art.refresh_with_optional_raster_base(
            &decorative_overlay.elements,
            &[],
            overlay_revision.wrapping_mul(2).wrapping_add(1),
            None,
            &decorative_overlay.boxes,
            &[],
            &[],
            grid,
        );
    } else {
        overlay_art.refresh(&[], &[], 0, grid);
    }
    background_art.refresh(background, background_rasters, background_revision, grid);
    // Update retained shell textures before frame rendering so only changed regions draw; displays
    // unable to hold textures fall back to drawing runs directly.
    for (art, role) in [
        (&mut *foreground_art, "foreground"),
        (&mut *overlay_art, "overlay"),
        (&mut *scene_art, "scene"),
        (&mut *background_art, "desktop"),
    ] {
        if let Err(error) = art.repaint(renderer, raster_cache, grid) {
            managed::content_failed(&error);
            eprintln!("shell_art_texture_unavailable role={role} error={error:#}");
        }
    }
    let mut elements = pointer_elements;
    let mut foreground_occlusion_budget = 0;
    let foreground_budget = if has_broker_notice {
        &mut occlusion_budget
    } else {
        &mut foreground_occlusion_budget
    };
    elements.extend(
        shell_art_element(foreground_art, grid, foreground_budget).map(SeedDeskRenderElement::from),
    );
    // The cursor itself stays foremost. On the ordinary plane the drag
    // source's icon stands behind the foreground and above the shell; when the
    // shell stands above clients (Modal and Exclusive) the icon moves below
    // the shell's art, primitives and window particles alongside menus.
    let push_drag_icon = |elements: &mut Vec<SeedDeskRenderElement>,
                          renderer: &mut GlesRenderer| {
        if let Some(icon) = client_dnd_icon
            .filter(|icon| icon.surface.is_alive() && rectangles_intersect(icon.rectangle, origin))
        {
            elements.extend(source_elements_from_surface_tree(
                renderer,
                &icon.surface,
                physical(icon.origin.x - origin.x, icon.origin.y - origin.y),
                scale,
                1.0,
                Kind::Unspecified,
            ));
        }
    };
    if held_desktop.is_none() && !scene_plane.above_clients() {
        push_drag_icon(&mut elements, renderer);
    }
    // Particles in front of the shell's art stand here, behind the pointer,
    // the foreground, and (on Chrome) the drag icon.
    let front_at = elements.len();
    if held_desktop.is_some() {
        // `held_desktop` merges the still frame and live overlay into one retained element so
        // cursor damage restores one picture without tracking two damage histories; no client
        // planes sit below it, and backdrops blur layers behind them.
        elements.push(SeedDeskRenderElement::from(
            scene_art.element(grid, &mut occlusion_budget),
        ));
        let mut placed_backdrops = Vec::new();
        for (index, layer) in scene_art.layers().iter().enumerate() {
            if layer.backdrop.is_some() {
                placed_backdrops.push((elements.len(), index));
            }
            match &layer.presentation {
                Some(presentation) => elements.extend(presented_art_element(
                    &layer.art,
                    presentation,
                    (&raster_cache.gpu, &gpu_scene.window_effects),
                    grid,
                    &mut occlusion_budget,
                )),
                None => elements.push(SeedDeskRenderElement::from(
                    layer.art.element(grid, &mut occlusion_budget),
                )),
            }
        }
        insert_placed_backdrops(
            renderer,
            raster_cache,
            grid,
            &mut elements,
            &placed_backdrops,
            scene_art,
            managed::shell_rgba(background_rgba),
        );
        return elements;
    }
    let mut scene_primitives_at = None;
    // Where each backdrop placed among the scene's art goes, in front of the
    // layer of art behind it, by that layer's index.
    let mut placed_backdrops = Vec::new();
    if scene_plane.above_clients() {
        let mut overlay_budget = 0;
        elements.extend(
            shell_art_element(overlay_art, grid, &mut overlay_budget)
                .map(SeedDeskRenderElement::from),
        );
        push_scene_art(
            &mut elements,
            scene_art,
            (&raster_cache.gpu, &gpu_scene.window_effects),
            grid,
            &mut occlusion_budget,
            &mut placed_backdrops,
        );
    }
    if scene_plane.above_clients() {
        scene_primitives_at = Some(elements.len());
        push_drag_icon(&mut elements, renderer);
    }
    // Inlays and `Overlay`-layer panels sit above windows and the shell bar (never above
    // modal/exclusive scenes), cropped to their allocated box so oversized buffers cannot paint
    // over the shell.
    let at_level =
        |inlay: &&InlaySnapshot, levels: &[Option<LayerLevel>]| levels.contains(&inlay.level);
    for inlay in inlays
        .iter()
        .filter(|inlay| at_level(inlay, &[None, Some(LayerLevel::Overlay)]))
    {
        push_inlay_elements(&mut elements, renderer, inlay, origin, scale);
    }
    // Frontmost window last in bottom-to-top order: its popups cover the scene.
    if let Some(top) = windows.last() {
        for popup in &top.popups {
            if top.visual.as_ref().is_none_or(|value| value.is_identity())
                && !rectangles_intersect(popup.rectangle, origin)
            {
                continue;
            }
            elements.extend(window_popup_elements(
                renderer,
                (&raster_cache.gpu, &gpu_scene.window_effects),
                top,
                popup,
                origin,
                scale,
            ));
        }
    }
    if !scene_plane.above_clients() {
        let mut overlay_budget = 0;
        elements.extend(
            shell_art_element(overlay_art, grid, &mut overlay_budget)
                .map(SeedDeskRenderElement::from),
        );
        push_scene_art(
            &mut elements,
            scene_art,
            (&raster_cache.gpu, &gpu_scene.window_effects),
            grid,
            &mut occlusion_budget,
            &mut placed_backdrops,
        );
    }
    if !scene_plane.above_clients() {
        scene_primitives_at = Some(elements.len());
    }
    // Top panels — bars and docks — over every window, under the shell's own
    // art, which was drawn just above.
    for inlay in inlays
        .iter()
        .filter(|inlay| at_level(inlay, &[Some(LayerLevel::Top)]))
    {
        push_inlay_elements(&mut elements, renderer, inlay, origin, scale);
    }
    let mut topmost = true;
    for window in windows.iter().rev() {
        // Lower windows keep their popups at their stacking level, under the
        // scene. The frontmost window's were already drawn above it.
        if topmost {
            topmost = false;
        } else {
            for popup in &window.popups {
                if window
                    .visual
                    .as_ref()
                    .is_none_or(|value| value.is_identity())
                    && !rectangles_intersect(popup.rectangle, origin)
                {
                    continue;
                }
                elements.extend(window_popup_elements(
                    renderer,
                    (&raster_cache.gpu, &gpu_scene.window_effects),
                    window,
                    popup,
                    origin,
                    scale,
                ));
            }
        }
        if window
            .visual
            .as_ref()
            .is_none_or(|value| value.is_identity())
            && !rectangles_intersect(window.rectangle, origin)
        {
            continue;
        }
        elements.extend(window_surface_elements(
            renderer,
            (&raster_cache.gpu, &gpu_scene.window_effects),
            window,
            origin,
            scale,
        ));
    }
    // `background_art` is emitted unconditionally (unlike front roles) because nothing behind it
    // needs plane access and it serves as the guaranteed sentinel marking frame-planning end in
    // `ShellArtRenderElement::damage_since`.
    // Bottom and background panels sit over it, under all windows.
    for levels in [[Some(LayerLevel::Bottom)], [Some(LayerLevel::Background)]] {
        for inlay in inlays.iter().filter(|inlay| at_level(inlay, &levels)) {
            push_inlay_elements(&mut elements, renderer, inlay, origin, scale);
        }
    }
    let background_at = elements.len();
    elements.push(SeedDeskRenderElement::from(
        background_art.element(grid, &mut occlusion_budget),
    ));
    let clear = managed::shell_rgba(background_rgba);
    if let Err(error) = insert_primitives(
        renderer,
        &raster_cache.gpu,
        grid,
        &mut elements,
        background_at,
        &gpu_scene.background,
        clear,
    ) {
        managed::content_failed(&error);
        eprintln!("gpu_background_unavailable error={error:#}");
    }
    let scene_primitives = if public_capture {
        &gpu_scene.capture
    } else {
        &gpu_scene.scene
    };
    let particle_program = raster_cache.gpu.particle_program().cloned();
    let insert_particles = |elements: &mut Vec<SeedDeskRenderElement>, at, layer| {
        if let Some(program) = &particle_program {
            elements.splice(
                at..at,
                particle_elements(particles, layer, grid, program)
                    .into_iter()
                    .map(SeedDeskRenderElement::Gpu),
            );
        }
    };
    insert_particles(&mut elements, background_at, ParticleLayer::Desktop);
    if let Err(error) = insert_primitives(
        renderer,
        &raster_cache.gpu,
        grid,
        &mut elements,
        scene_primitives_at.unwrap_or(background_at),
        scene_primitives,
        clear,
    ) {
        managed::content_failed(&error);
        eprintln!("gpu_scene_unavailable error={error:#}");
    }
    insert_particles(
        &mut elements,
        scene_primitives_at.unwrap_or(background_at),
        ParticleLayer::Windows,
    );
    insert_placed_backdrops(
        renderer,
        raster_cache,
        grid,
        &mut elements,
        &placed_backdrops,
        scene_art,
        clear,
    );
    insert_particles(&mut elements, front_at, ParticleLayer::Front);
    // The desktop's own background program stands behind everything,
    // the desktop's art included, where only the clear colour was.
    if let (Some(program), Some((layer, elapsed))) =
        (gpu_scene.background_program.as_ref(), background_layer)
    {
        elements.extend(layer.element(&raster_cache.gpu, grid, program, elapsed));
    }
    elements
}

/// Inserts scene backdrops deepest-first so each samples everything behind it (including deeper
/// backdrops) without shifting indices ahead of it; cached via `BackdropCache` unless the blur
/// shader is unavailable.
fn insert_placed_backdrops(
    renderer: &mut GlesRenderer,
    raster_cache: &mut RasterTextureCache,
    grid: scene::OutputGrid,
    elements: &mut Vec<SeedDeskRenderElement>,
    placed_backdrops: &[(usize, usize)],
    scene_art: &mut ShellArtState,
    clear: [f32; 4],
) {
    let program = raster_cache
        .retained_program(renderer)
        .unwrap_or_else(|error| {
            managed::content_failed(&error);
            eprintln!("gpu_backdrop_cache_unavailable error={error:#}");
            None
        });
    for &(at, layer) in placed_backdrops.iter().rev() {
        let ArtLayer { backdrop, blur, .. } = &mut scene_art.layers_mut()[layer];
        let Some(backdrop) = backdrop.as_ref() else {
            continue;
        };
        if let Err(error) = insert_placed_backdrop(
            renderer,
            &raster_cache.gpu,
            grid,
            elements,
            at,
            backdrop,
            clear,
            program.as_ref().map(|program| (program, blur)),
        ) {
            managed::content_failed(&error);
            eprintln!("gpu_backdrop_unavailable error={error:#}");
        }
    }
}

/// The scene's shell art: what stands in front of its first cut, then each
/// part behind it — a presented run at its presentation — noting where each
/// placed backdrop goes.
fn push_scene_art(
    elements: &mut Vec<SeedDeskRenderElement>,
    scene_art: &ShellArtState,
    effects: (&GpuPrograms, &[String]),
    grid: scene::OutputGrid,
    occlusion_budget: &mut usize,
    placed_backdrops: &mut Vec<(usize, usize)>,
) {
    elements.extend(
        shell_art_element(scene_art, grid, occlusion_budget).map(SeedDeskRenderElement::from),
    );
    for (index, layer) in scene_art.layers().iter().enumerate() {
        if layer.backdrop.is_some() {
            placed_backdrops.push((elements.len(), index));
        }
        match &layer.presentation {
            Some(presentation) => elements.extend(presented_art_element(
                &layer.art,
                presentation,
                effects,
                grid,
                occlusion_budget,
            )),
            None => elements.extend(
                shell_art_element(&layer.art, grid, occlusion_budget)
                    .map(SeedDeskRenderElement::from),
            ),
        }
    }
}

/// Emits a presented shell-art run scaled about its pivot then moved, behind any window-effect
/// overlay; falls back to drawing in-place if untextured, and omits if fully faded.
fn presented_art_element(
    art: &ShellArtState,
    presentation: &crate::desktop_protocol::ScenePresentation,
    effects: (&GpuPrograms, &[String]),
    grid: scene::OutputGrid,
    occlusion_budget: &mut usize,
) -> Vec<SeedDeskRenderElement> {
    if !art.draws_anything() || presentation.opacity == 0 {
        return Vec::new();
    }
    let size = SmithaySize::<i32, BufferCoord>::from((grid.device_width, grid.device_height));
    let Some(painted) = art
        .painted
        .as_ref()
        .filter(|painted| painted.stale.is_empty() && painted.size == size)
    else {
        return vec![SeedDeskRenderElement::from(
            art.element(grid, occlusion_budget),
        )];
    };
    let Some(bounds) = art.bounds(grid) else {
        return Vec::new();
    };
    let unit = f64::from(grid.scale_percent) / 100.0 / f64::from(SCENE_UNITS_PER_PIXEL);
    let origin = [grid.rectangle.x, grid.rectangle.y];
    let pivot = [0, 1].map(|axis| {
        (f64::from(presentation.pivot[axis])
            - f64::from(origin[axis]) * f64::from(SCENE_UNITS_PER_PIXEL))
            * unit
    });
    let factor = presentation.scale.map(|value| f64::from(value) / 1000.0);
    let shift = presentation
        .translation
        .map(|value| f64::from(value) * unit);
    let place = |axis: usize, value: i32| {
        (pivot[axis] + (f64::from(value) - pivot[axis]) * factor[axis] + shift[axis]).round() as i32
    };
    let (left, right) = (
        place(0, bounds.loc.x),
        place(0, bounds.loc.x + bounds.size.w),
    );
    let (top, bottom) = (
        place(1, bounds.loc.y),
        place(1, bounds.loc.y + bounds.size.h),
    );
    if right <= left || bottom <= top {
        return Vec::new();
    }
    let scale = f64::from(grid.scale_percent) / 100.0;
    // A bent run is drawn from where it stands through its bend's mesh,
    // which carries its scale and move as well.
    let bent = presentation.deform.as_ref().and_then(|deform| {
        Bend::new(deform, grid.rectangle, scale, pivot, factor, shift)
            .map(|bend| gpu::BentSurface::new(bend, bounds))
    });
    // The effect's frame is laid over the run as it stands, so it is placed
    // by the same arithmetic as the run's own corners.
    let effect = presentation.effect.as_ref().and_then(|effect| {
        gpu::PresentedEffect::of(
            effects.0,
            effects.1,
            effect,
            grid.rectangle,
            scale,
            |axis, value| {
                if bent.is_some() {
                    value
                } else {
                    pivot[axis] + (value - pivot[axis]) * factor[axis] + shift[axis]
                }
            },
        )
    });
    let alpha = f32::from(presentation.opacity) / 1000.0;
    // The effect's overlay, when it declares one, stands in front of the run.
    // The bend reaches only the run's own texture, so a bent run's overlay is
    // laid where the run's scale and move alone carry its frame.
    let flat = bent
        .as_ref()
        .and(presentation.effect.as_ref())
        .and_then(|effect| {
            gpu::PresentedEffect::of(
                effects.0,
                effects.1,
                effect,
                grid.rectangle,
                scale,
                |axis, value| pivot[axis] + (value - pivot[axis]) * factor[axis] + shift[axis],
            )
        });
    let overlay = flat
        .as_ref()
        .or(effect.as_ref())
        .and_then(|effect| effect.overlay_element(alpha))
        .map(SeedDeskRenderElement::Gpu);
    let geometry = bent.as_ref().map_or_else(
        || SmithayRectangle::new((left, top).into(), (right - left, bottom - top).into()),
        |bent| bent.bounds,
    );
    let run = SeedDeskRenderElement::Layer(PresentedArtElement {
        id: bent.as_ref().map_or_else(
            || {
                effect
                    .as_ref()
                    .map_or_else(|| art.id.clone(), |effect| effect.id().clone())
            },
            |bent| bent.id.clone(),
        ),
        damage: art.damage.snapshot(),
        texture: painted.texture.clone(),
        program: painted.program.clone(),
        src: SmithayRectangle::new(
            (f64::from(bounds.loc.x), f64::from(bounds.loc.y)).into(),
            (f64::from(bounds.size.w), f64::from(bounds.size.h)).into(),
        ),
        geometry,
        alpha,
        effect,
        texture_size: painted.size,
        bent,
    });
    overlay.into_iter().chain(std::iter::once(run)).collect()
}

/// Retained shell-art run drawn at its own presentation transform; presentation-only updates skip
/// texture repainting and only damage old and new bounds.
#[derive(Debug)]
pub struct PresentedArtElement {
    id: Id,
    damage: DamageSnapshot<i32, Physical>,
    texture: SceneTexture,
    program: GlesTexProgram,
    src: SmithayRectangle<f64, BufferCoord>,
    geometry: SmithayRectangle<i32, Physical>,
    alpha: f32,
    effect: Option<gpu::PresentedEffect>,
    texture_size: SmithaySize<i32, BufferCoord>,
    bent: Option<gpu::BentSurface>,
}

impl Element for PresentedArtElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.damage.current_commit()
    }

    fn src(&self) -> SmithayRectangle<f64, BufferCoord> {
        self.src
    }

    fn geometry(&self, _scale: SmithayScale<f64>) -> SmithayRectangle<i32, Physical> {
        self.geometry
    }

    fn damage_since(
        &self,
        _scale: SmithayScale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        // The run is drawn stretched, so a change anywhere in its art is a
        // change to all of it.
        if commit == Some(self.current_commit()) {
            DamageSet::default()
        } else {
            DamageSet::from_slice(&[SmithayRectangle::from_size(self.geometry.size)])
        }
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }
}

impl RenderElement<GlesRenderer> for PresentedArtElement {
    fn draw(
        &self,
        frame: &mut <GlesRenderer as RendererSuper>::Frame<'_, '_>,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
        damage: &[SmithayRectangle<i32, Physical>],
        _opaque_regions: &[SmithayRectangle<i32, Physical>],
    ) -> Result<(), <GlesRenderer as RendererSuper>::Error> {
        let pass = if self.effect.is_some() {
            performance::GpuPass::WindowEffect
        } else {
            performance::GpuPass::Shell
        };
        gpu::timed(pass, || {
            let _span = performance::draw_span();
            let recorder = performance::recorder();
            recorder.increment(Counter::RenderDraws);
            recorder.count(Counter::RenderPixelsDrawn, damage_pixels(damage));
            if let Some(bent) = &self.bent {
                let whole = [SmithayRectangle::from_size(bent.unbent.size)];
                return frame.with_texture_mesh(bent.bend.mesh(bend_clip(dst, damage)), |frame| {
                    self.draw_flat(frame, src, bent.unbent, &whole)
                });
            }
            self.draw_flat(frame, src, dst, damage)
        })
    }
}

impl PresentedArtElement {
    fn draw_flat(
        &self,
        frame: &mut <GlesRenderer as RendererSuper>::Frame<'_, '_>,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
        damage: &[SmithayRectangle<i32, Physical>],
    ) -> Result<(), <GlesRenderer as RendererSuper>::Error> {
        if let Some((effect, uniforms)) = self
            .effect
            .as_ref()
            .and_then(|effect| Some((effect, effect.uniforms(self.texture_size, src, dst)?)))
        {
            return match &self.texture {
                SceneTexture::Linear { working, context } => context.pipeline.draw_working_through(
                    &effect.programs.linear,
                    &uniforms,
                    working,
                    frame,
                    src,
                    dst,
                    damage,
                    Transform::Normal,
                    self.alpha,
                ),
                texture => frame.render_texture_from_to(
                    texture.native(),
                    src,
                    dst,
                    damage,
                    &[],
                    Transform::Normal,
                    self.alpha,
                    Some(&effect.programs.encoded),
                    &uniforms,
                ),
            };
        }
        if let SceneTexture::Encoded { native, .. } = &self.texture {
            frame.render_texture_from_to(
                native,
                src,
                dst,
                damage,
                &[],
                Transform::Normal,
                self.alpha,
                Some(&self.program),
                &[],
            )
        } else {
            self.texture.draw(
                frame,
                src,
                dst,
                damage,
                &[],
                Transform::Normal,
                self.alpha,
                None,
            )
        }
    }
}

pub(super) fn window_surface_elements(
    renderer: &mut GlesRenderer,
    programs: (&GpuPrograms, &[String]),
    window: &WindowSnapshot,
    origin: Rect,
    scale: f64,
) -> Vec<SeedDeskRenderElement> {
    present_window_elements(
        programs.0,
        programs.1,
        untransformed_window_surface_elements(renderer, window, origin, scale),
        window.visual.as_ref(),
        origin,
        scale,
        true,
    )
}
pub(super) fn window_popup_elements(
    renderer: &mut GlesRenderer,
    programs: (&GpuPrograms, &[String]),
    window: &WindowSnapshot,
    popup: &PopupSnapshot,
    origin: Rect,
    scale: f64,
) -> Vec<SeedDeskRenderElement> {
    present_window_elements(
        programs.0,
        programs.1,
        untransformed_window_popup_elements(renderer, window, popup, origin, scale),
        window.visual.as_ref(),
        origin,
        scale,
        false,
    )
}

#[cfg(test)]
mod magnifier_tests {
    use super::*;

    fn grid() -> scene::OutputGrid {
        scene::OutputGrid {
            rectangle: crate::model::Rect {
                x: 100,
                y: 0,
                width: 1000,
                height: 500,
            },
            device_width: 2000,
            device_height: 1000,
            scale_percent: 200,
        }
    }

    fn viewport(x: f64, y: f64, percent: Option<u32>) -> SmithayRectangle<i32, Physical> {
        Magnifier::new(percent, crate::model::Point { x, y }).viewport(grid())
    }

    #[test]
    fn a_declared_rectangle_centers_its_output_even_when_the_pointer_is_elsewhere() {
        let pointer = crate::model::Point { x: 20.0, y: 20.0 };
        let anchor = Rect {
            x: 900,
            y: 350,
            width: 2,
            height: 20,
        };
        let view = Magnifier::new(Some(200), pointer)
            .with_anchor(Some(anchor))
            .viewport(grid());
        assert_eq!(view.size, (1000, 500).into());
        assert_eq!(
            view.loc,
            (1000, 470).into(),
            "right edge clamps; caret stays visible"
        );
        let other = Rect {
            x: -300,
            y: 50,
            width: 20,
            height: 20,
        };
        assert_eq!(
            Magnifier::new(Some(200), crate::model::Point { x: 600.0, y: 250.0 })
                .with_anchor(Some(other))
                .viewport(grid()),
            SmithayRectangle::from_size((2000, 1000).into()),
            "an explicit anchor on another output never follows this output's pointer"
        );
        assert_eq!(
            Magnifier::new(None, pointer)
                .with_anchor(Some(anchor))
                .viewport(grid()),
            SmithayRectangle::from_size((2000, 1000).into())
        );
        assert!(
            Magnifier::new(Some(200), crate::model::Point { x: 600.0, y: 250.0 }).magnifies(grid()),
            "pointer on this display magnifies it"
        );
        assert!(
            !Magnifier::new(Some(200), pointer).magnifies(grid()),
            "pointer on another display leaves this one whole"
        );
        assert!(
            Magnifier::new(Some(200), pointer)
                .with_anchor(Some(anchor))
                .magnifies(grid()),
            "anchor on this display magnifies it even while the pointer is elsewhere"
        );
        assert!(
            !Magnifier::new(Some(200), crate::model::Point { x: 600.0, y: 250.0 })
                .with_anchor(Some(other))
                .magnifies(grid()),
            "anchor on another display leaves this one whole even with the pointer here"
        );
        assert!(
            !Magnifier::new(Some(100), crate::model::Point { x: 600.0, y: 250.0 })
                .magnifies(grid()),
            "100% never magnifies"
        );
    }

    #[test]
    fn the_magnified_view_keeps_the_pointer_where_it_stands_and_reaches_each_edge_with_it() {
        let whole = SmithayRectangle::from_size((2000, 1000).into());
        assert_eq!(viewport(600.0, 250.0, None), whole);
        assert_eq!(viewport(600.0, 250.0, Some(100)), whole);
        assert_eq!(
            viewport(600.0, 250.0, Some(40)),
            whole,
            "less than 100 is 100"
        );
        assert_eq!(
            viewport(50.0, 250.0, Some(400)),
            whole,
            "a pointer on another display magnifies nothing here"
        );

        // At 200 % half the picture fills the display, and the pointer —
        // device pixel (1000, 500) — is drawn where it stands unmagnified:
        // (1000 - 500) × 2 = 1000 across, (500 - 250) × 2 = 500 down.
        let view = viewport(600.0, 250.0, Some(200));
        assert_eq!(view.size, (1000, 500).into());
        assert_eq!(view.loc, (500, 250).into());

        // The view reaches each edge exactly when the pointer does.
        assert_eq!(viewport(100.0, 0.0, Some(200)).loc, (0, 0).into());
        assert_eq!(viewport(1099.9, 499.9, Some(200)).loc, (1000, 500).into());

        // No display is magnified past the most the broker shows.
        assert_eq!(
            viewport(600.0, 250.0, Some(u32::MAX)).size,
            (125, 63).into(),
            "{} % at most",
            crate::desktop_protocol::MAX_ZOOM_PERCENT
        );
    }
}
