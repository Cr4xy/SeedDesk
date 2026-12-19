//! Native FP16 primitives for premultiplied linear sRGB/D65 composition.
//!
//! Preparation is explicit and retained, never called from an input/frame path.
//! Draws compile/allocate no textures or programs. Smithay owns a scoped FBO
//! allocation for each bind; its deletion queue is drained on every return.
//! The managed scene selects these resources after cold full-path preparation.
//! Source import/decoding lives in managed/color_encoding; callback and release
//! custody remain Smithay's.
#![allow(dead_code)] // Explicit native primitive API also exercised by diagnostics.

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            gles::{
                ffi, Capability, GlesError, GlesFrame, GlesPixelProgram, GlesRenderer,
                GlesTexProgram, GlesTexture, Uniform, UniformName, UniformType,
            },
            sync::SyncPoint,
            Bind, ContextId, Frame, Offscreen, Renderer, Texture,
        },
    },
    utils::{Buffer as BufferCoord, Physical, Rectangle, Size, Transform},
};
use std::{cell::Cell, fmt, rc::Rc};

pub(in crate::compositor) const WORKING_FORMAT: Fourcc = Fourcc::Abgr16161616f;
/// Absolute error for this bounded probe (components in [-0.75, 4]). Includes
/// FP16 storage rounding, interpolation and one blend; it is not an optical claim.
const PROBE_TOLERANCE: f32 = 0.004;

const SOLID_SHADER: &str = r#"
precision highp float;
uniform float alpha;
uniform vec4 linear_rgba;
void main() { gl_FragColor = linear_rgba * alpha; }
"#;
const SAMPLE_SHADER: &str = r#"#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
uniform highp samplerExternalOES tex;
#else
uniform highp sampler2D tex;
#endif
precision highp float;
uniform float alpha;
uniform vec2 working_size;
uniform float nearest_sample;
varying vec2 v_coords;
varying float v_shade;
vec4 tap(vec2 pixel) {
    return texture2D(tex, (clamp(pixel, vec2(0.0), working_size - 1.0) + 0.5) / working_size);
}
// A bent texture's shading, toward black or white; nothing unbent.
vec4 shaded(vec4 c) {
    if (v_shade == 0.0) return c;
    return vec4(mix(c.rgb, vec3(v_shade < 0.0 ? c.a : 0.0), abs(v_shade)), c.a);
}
void main() {
    // Fetch already-linear texel centres. Smithay may select nearest or linear
    // filtering; neither changes a centre tap. No encoded-filtered decode.
    if (nearest_sample > 0.5) { gl_FragColor = shaded(tap(floor(v_coords * working_size)) * alpha); return; }
    vec2 position = v_coords * working_size - 0.5;
    vec2 low = floor(position);
    vec2 weight = fract(position);
    vec4 upper = mix(tap(low), tap(low + vec2(1.0, 0.0)), weight.x);
    vec4 lower = mix(tap(low + vec2(0.0, 1.0)), tap(low + vec2(1.0, 1.0)), weight.x);
    gl_FragColor = shaded(mix(upper, lower, weight.y) * alpha);
}
"#;

/// Linear window-effect header: converts linear samples to encoded sRGB for
/// `seeddesk_window_effect` and back so effects match encoded windows. Assemble as: header,
/// uniforms, `SAMPLE_EFFECT_SAMPLE`, source, `SAMPLE_EFFECT_MAIN`.
pub(in crate::compositor) const SAMPLE_EFFECT_HEADER: &str = r#"#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
uniform highp samplerExternalOES tex;
#else
uniform highp sampler2D tex;
#endif
precision highp float;
uniform float alpha;
uniform vec2 working_size;
uniform float nearest_sample;
varying vec2 v_coords;
varying float v_shade;
"#;
pub(in crate::compositor) const SAMPLE_EFFECT_SAMPLE: &str = r#"
vec4 tap(vec2 pixel) {
    return texture2D(tex, (clamp(pixel, vec2(0.0), working_size - 1.0) + 0.5) / working_size);
}
float encode_channel(float c) {
    return c <= 0.0031308 ? c * 12.92 : 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}
float decode_channel(float c) {
    return c <= 0.04045 ? c / 12.92 : pow((c + 0.055) / 1.055, 2.4);
}
vec4 seeddesk_encoded_at(vec2 coords) {
    vec4 linear;
    if (nearest_sample > 0.5) {
        linear = tap(floor(coords * working_size));
    } else {
        vec2 position = coords * working_size - 0.5;
        vec2 low = floor(position);
        vec2 weight = fract(position);
        vec4 upper = mix(tap(low), tap(low + vec2(1.0, 0.0)), weight.x);
        vec4 lower = mix(tap(low + vec2(0.0, 1.0)), tap(low + vec2(1.0, 1.0)), weight.x);
        linear = mix(upper, lower, weight.y);
    }
    float a = clamp(linear.a, 0.0, 1.0);
    vec3 straight = a > 0.0 ? max(linear.rgb / a, 0.0) : vec3(0.0);
    vec3 encoded = vec3(encode_channel(straight.r), encode_channel(straight.g), encode_channel(straight.b));
    return vec4(encoded * a, a);
}
vec4 seeddesk_window_sample(vec2 point) {
    vec2 at = (point - window_map.xy) / window_map.zw;
    if (at.x < 0.0 || at.y < 0.0 || at.x > 1.0 || at.y > 1.0) {
        return vec4(0.0);
    }
    return seeddesk_encoded_at(at);
}
"#;
pub(in crate::compositor) const SAMPLE_EFFECT_MAIN: &str = r#"
void main() {
    vec2 point = window_map.xy + v_coords * window_map.zw;
    vec4 shown = clamp(seeddesk_window_effect(point, seeddesk_encoded_at(v_coords)), 0.0, 1.0);
    vec3 back = shown.a > 0.0 ? shown.rgb / shown.a : vec3(0.0);
    vec3 decoded = vec3(decode_channel(back.r), decode_channel(back.g), decode_channel(back.b));
    vec4 drawn = vec4(decoded * shown.a, shown.a) * alpha;
    if (v_shade != 0.0)
        drawn.rgb = mix(drawn.rgb, vec3(v_shade < 0.0 ? drawn.a : 0.0), abs(v_shade));
    gl_FragColor = drawn;
}
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::compositor) enum WorkingDomain {
    PremultipliedLinearSrgbD65,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::compositor) enum WorkingRole {
    Probe,
    Scene,
    Source,
    Effect,
}

#[derive(Clone, Debug)]
pub(in crate::compositor) enum LinearError {
    /// Smithay 0.7 refuses non-RGBA8 offscreen buffers without this GLES3 capability.
    UnsupportedFp16Layout,
    UnsupportedFragmentPrecision,
    UnsupportedFramebuffer,
    ProbeMismatch {
        operation: &'static str,
        actual: [f32; 4],
        expected: [f32; 4],
    },
    InvalidSize,
    InvalidColor,
    InvalidOpacity,
    BudgetExceeded {
        requested: usize,
        retained: usize,
        limit: usize,
    },
    ForeignContext,
    RendererCapabilitiesChanged,
    FeedbackLoop,
    Gl {
        operation: &'static str,
        code: u32,
    },
    Renderer {
        operation: &'static str,
        source: Rc<GlesError>,
    },
}
impl fmt::Display for LinearError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "linear rendering preparation: {self:?}")
    }
}
impl std::error::Error for LinearError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Renderer { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}
type LinearResult<T> = Result<T, LinearError>;
fn renderer_error(operation: &'static str) -> impl FnOnce(GlesError) -> LinearError {
    move |source| LinearError::Renderer {
        operation,
        source: Rc::new(source),
    }
}

/// RGB may be signed or above one; alpha is coverage, and RGB is already
/// premultiplied by intrinsic alpha. This constructor performs no decode.
#[derive(Clone, Copy, Debug)]
pub(in crate::compositor) struct LinearRgba([f32; 4]);
impl LinearRgba {
    pub(in crate::compositor) fn premultiplied(value: [f32; 4]) -> LinearResult<Self> {
        if value.iter().any(|v| !v.is_finite() || v.abs() > 65504.0)
            || !(0.0..=1.0).contains(&value[3])
            || (value[3] == 0.0 && value[..3].iter().any(|v| *v != 0.0))
        {
            return Err(LinearError::InvalidColor);
        }
        Ok(Self(value))
    }
    pub(in crate::compositor) const TRANSPARENT: Self = Self([0.0; 4]);
}

#[derive(Debug)]
pub(in crate::compositor) struct Budget {
    // Production accounts ownership without imposing a content quota. Finite
    // admission is available only to deterministic failure fixtures.
    #[cfg(test)]
    limit: Cell<Option<usize>>,
    pub(super) retained: Cell<usize>,
}
#[derive(Debug)]
pub(in crate::compositor) struct Charge {
    budget: Rc<Budget>,
    bytes: usize,
}
impl Drop for Charge {
    fn drop(&mut self) {
        self.budget
            .retained
            .set(self.budget.retained.get() - self.bytes);
    }
}

impl Budget {
    pub(super) fn unlimited() -> Rc<Self> {
        Rc::new(Self {
            #[cfg(test)]
            limit: Cell::new(None),
            retained: Cell::new(0),
        })
    }
    #[cfg(test)]
    pub(super) fn new(limit: usize) -> Rc<Self> {
        let budget = Self::unlimited();
        budget.limit.set(Some(limit));
        budget
    }
    /// Temporarily admit only this much additional payload on this ledger.
    /// Existing leases stay valid, including those held by other renderers.
    #[cfg(test)]
    pub(in crate::compositor) fn limit_additional(self: &Rc<Self>, bytes: usize) -> BudgetLimit {
        let limit = self.retained.get().checked_add(bytes).unwrap();
        BudgetLimit {
            budget: self.clone(),
            previous: self.limit.replace(Some(limit)),
        }
    }
    pub(in crate::compositor) fn charge(self: &Rc<Self>, bytes: usize) -> LinearResult<Rc<Charge>> {
        let retained = self.retained.get();
        let total = retained
            .checked_add(bytes)
            .ok_or(LinearError::InvalidSize)?;
        #[cfg(test)]
        if let Some(limit) = self.limit.get().filter(|limit| total > *limit) {
            return Err(LinearError::BudgetExceeded {
                requested: bytes,
                retained,
                limit,
            });
        }
        self.retained.set(total);
        Ok(Rc::new(Charge {
            budget: self.clone(),
            bytes,
        }))
    }
}

#[cfg(test)]
pub(in crate::compositor) struct BudgetLimit {
    budget: Rc<Budget>,
    previous: Option<usize>,
}
#[cfg(test)]
impl Drop for BudgetLimit {
    fn drop(&mut self) {
        self.budget.limit.set(self.previous);
    }
}

/// Owned RGBA16F storage, never interchangeable with RGBA8; clones share one charge across
/// active/candidate/rollback references, and no raw texture escapes so a Smithay clone cannot
/// outlive its accounting.
#[derive(Clone, Debug)]
pub(in crate::compositor) struct WorkingTexture {
    texture: GlesTexture,
    context: ContextId<GlesTexture>,
    charge: Rc<Charge>,
    role: WorkingRole,
}
impl WorkingTexture {
    // Never clone the raw GlesTexture out of WorkingTexture, or it bypasses Charge accounting.
    pub(super) fn native(&self) -> &GlesTexture {
        &self.texture
    }
    pub(super) fn native_mut(&mut self) -> &mut GlesTexture {
        &mut self.texture
    }
    pub(in crate::compositor) fn domain(&self) -> WorkingDomain {
        WorkingDomain::PremultipliedLinearSrgbD65
    }
    pub(in crate::compositor) fn size(&self) -> Size<i32, BufferCoord> {
        self.texture.size()
    }
    pub(in crate::compositor) fn bytes(&self) -> usize {
        self.charge.bytes
    }
    pub(in crate::compositor) fn role(&self) -> WorkingRole {
        self.role
    }
}

/// Unique per-renderer guard; raw EGL handles recycle and Smithay ContextId tracks sharing groups,
/// not lifetime.
#[derive(Debug)]
pub(in crate::compositor) struct RendererLifetime {
    marker: Rc<RendererLifetimeInner>,
}
#[derive(Debug)]
struct RendererLifetimeInner {
    live: Cell<bool>,
    group: ContextId<GlesTexture>,
    native: usize,
}
#[derive(Clone, Debug)]
pub(super) struct RendererLifetimeKey(Rc<RendererLifetimeInner>);
impl PartialEq for RendererLifetimeKey {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for RendererLifetimeKey {}
impl RendererLifetime {
    pub(in crate::compositor) fn new(renderer: &GlesRenderer) -> Self {
        Self {
            marker: Rc::new(RendererLifetimeInner {
                live: Cell::new(true),
                group: renderer.context_id(),
                native: renderer.egl_context().get_context_handle() as usize,
            }),
        }
    }
    pub(super) fn retire(&self) {
        self.marker.live.set(false);
    }
    pub(super) fn key(&self, renderer: &GlesRenderer) -> LinearResult<RendererLifetimeKey> {
        let key = RendererLifetimeKey(self.marker.clone());
        key.check(
            renderer.context_id(),
            renderer.egl_context().get_context_handle() as usize,
        )?;
        Ok(key)
    }
}
impl Drop for RendererLifetime {
    fn drop(&mut self) {
        self.marker.live.set(false);
    }
}
impl RendererLifetimeKey {
    pub(super) fn check(&self, group: ContextId<GlesTexture>, native: usize) -> LinearResult<()> {
        if !self.0.live.get() || self.0.group != group || self.0.native != native {
            return Err(LinearError::ForeignContext);
        }
        Ok(())
    }
    pub(super) fn matches(&self, owner: &RendererLifetime) -> bool {
        self.0.live.get() && Rc::ptr_eq(&self.0, &owner.marker)
    }
}

/// Per-renderer cold-preparation cache: capability failures stay cached until context/capabilities
/// change, while capacity denials retry on the next prepare. Call only during resource preparation,
/// never frame/input paths; caller supplies the aggregate budget.
pub(in crate::compositor) struct LinearPreparation {
    budget: Rc<Budget>,
    cached: Option<CachedPreparation>,
    lifetime: Option<RendererLifetimeKey>,
}
struct CachedPreparation {
    key: RendererKey,
    retained: usize,
    result: LinearResult<Rc<LinearPipeline>>,
}
impl LinearPreparation {
    #[cfg(test)]
    pub(in crate::compositor) fn new(limit: usize) -> Self {
        Self::with_budget(Budget::new(limit))
    }
    pub(super) fn with_budget(budget: Rc<Budget>) -> Self {
        Self {
            budget,
            cached: None,
            lifetime: None,
        }
    }
    pub(in crate::compositor) fn retained_bytes(&self) -> usize {
        self.budget.retained.get()
    }
    /// Probe/cache affinity for a native renderer incarnation. Texture payloads
    /// remain shareable through Smithay TextureSync; this scopes the cold proof.
    pub(in crate::compositor) fn prepare_for(
        &mut self,
        renderer: &mut GlesRenderer,
        owner: &RendererLifetime,
    ) -> LinearResult<Rc<LinearPipeline>> {
        let key = owner.key(renderer)?;
        if self.lifetime.as_ref() != Some(&key) {
            self.cached = None;
            self.lifetime = Some(key);
        }
        self.prepare(renderer)
    }
    pub(in crate::compositor) fn prepare(
        &mut self,
        renderer: &mut GlesRenderer,
    ) -> LinearResult<Rc<LinearPipeline>> {
        if let Some(owner) = &self.lifetime {
            owner.check(
                renderer.context_id(),
                renderer.egl_context().get_context_handle() as usize,
            )?;
        }
        if let Some(cached) = &self.cached {
            let capacity_recovered =
                matches!(&cached.result, Err(LinearError::BudgetExceeded { .. }))
                    && self.budget.retained.get() < cached.retained;
            if cached.key.context == renderer.context_id()
                && cached.key.capabilities == renderer.capabilities()
                && !capacity_recovered
            {
                return cached.result.clone();
            }
        }
        self.cached = None;
        let key = RendererKey::of(renderer);
        let result = LinearPipeline::prepare(renderer, self.budget.clone()).map(|mut pipeline| {
            pipeline.key.lifetime = self.lifetime.clone();
            Rc::new(pipeline)
        });
        // Snapshot retained bytes after failed-candidate unwinding so their cleanup isn't mistaken
        // for freed budget.
        self.cached = Some(CachedPreparation {
            key,
            retained: self.budget.retained.get(),
            result: result.clone(),
        });
        result
    }
}

#[derive(PartialEq, Eq)]
struct RendererKey {
    lifetime: Option<RendererLifetimeKey>,
    context: ContextId<GlesTexture>,
    capabilities: Vec<Capability>,
}
impl RendererKey {
    fn of(renderer: &GlesRenderer) -> Self {
        Self {
            lifetime: None,
            context: renderer.context_id(),
            capabilities: renderer.capabilities().to_vec(),
        }
    }
}

pub(in crate::compositor) struct LinearPipeline {
    key: RendererKey,
    framebuffer_binds: Cell<u64>,
    budget: Rc<Budget>,
    maximum_size: i32,
    solid: GlesPixelProgram,
    sample: GlesTexProgram,
    // Two tiny targets stay owned by this preparation, not recreated per frame.
    probe: Option<[WorkingTexture; 2]>,
}
impl LinearPipeline {
    fn prepare(renderer: &mut GlesRenderer, budget: Rc<Budget>) -> LinearResult<Self> {
        if !renderer.capabilities().contains(&Capability::_10Bit) {
            return Err(LinearError::UnsupportedFp16Layout);
        }
        let (maximum_size, precision) = renderer
            .with_context(|gl| {
                let mut maximum = 0;
                let mut precision = 0;
                let mut range = [0; 2];
                // SAFETY: Smithay made this renderer's owned context current.
                unsafe {
                    gl.GetIntegerv(ffi::MAX_TEXTURE_SIZE, &mut maximum);
                    gl.GetShaderPrecisionFormat(
                        ffi::FRAGMENT_SHADER,
                        ffi::HIGH_FLOAT,
                        range.as_mut_ptr(),
                        &mut precision,
                    );
                }
                (maximum, precision)
            })
            .map_err(renderer_error("inspect FP16 limits"))?;
        if precision < 23 {
            return Err(LinearError::UnsupportedFragmentPrecision);
        }
        // The colour-managed working space's own programs, which encode into
        // and out of it, are counted with its output encoding.
        let encoding = crate::performance::GpuProgramKind::ColorEncoding;
        let solid = super::gpu::compiled(encoding, || {
            renderer.compile_custom_pixel_shader(
                SOLID_SHADER,
                &[UniformName::new("linear_rgba", UniformType::_4f)],
            )
        })
        .map_err(renderer_error("compile linear solid"))?;
        let sample = super::gpu::compiled(encoding, || {
            renderer.compile_custom_texture_shader(
                SAMPLE_SHADER,
                &[
                    UniformName::new("working_size", UniformType::_2f),
                    UniformName::new("nearest_sample", UniformType::_1f),
                ],
            )
        })
        .map_err(renderer_error("compile linear sampling"))?;
        let mut pipeline = Self {
            key: RendererKey::of(renderer),
            framebuffer_binds: Cell::new(0),
            budget,
            maximum_size,
            solid,
            sample,
            probe: None,
        };
        let mut source = pipeline.allocate(renderer, (2, 1).into(), WorkingRole::Probe)?;
        let mut target = pipeline.allocate(renderer, (1, 1).into(), WorkingRole::Probe)?;
        let left = [-0.5, 2.0, 0.25, 0.5];
        let right = [1.5, -0.25, 4.0, 1.0];
        let _ = pipeline.compose(
            renderer,
            &mut source,
            Some(LinearRgba::TRANSPARENT),
            |frame| {
                frame.solid(
                    Rectangle::new((0, 0).into(), (1, 1).into()),
                    LinearRgba::premultiplied(left)?,
                    1.0,
                )?;
                frame.solid(
                    Rectangle::new((1, 0).into(), (1, 1).into()),
                    LinearRgba::premultiplied(right)?,
                    1.0,
                )
            },
        )?;
        pipeline.record_bind();
        let pixels = read_probe(renderer, &mut source)?;
        compare_probe("signed FP16 storage", pixels[0], left)?;
        compare_probe("over-one FP16 storage", pixels[1], right)?;
        // Linear midpoint, opacity on all four components, then premultiplied
        // source-over onto a translucent signed destination. Exact dyadic values.
        let _ = pipeline.compose(
            renderer,
            &mut target,
            Some(LinearRgba::premultiplied([-0.75, 1.25, 0.125, 0.25])?),
            |frame| {
                frame.texture(
                    &source,
                    Rectangle::from_size((2.0, 1.0).into()),
                    Rectangle::from_size((1, 1).into()),
                    0.5,
                )
            },
        )?;
        pipeline.record_bind();
        compare_probe(
            "FP16 linear interpolation and source-over",
            read_probe(renderer, &mut target)?[0],
            [-0.21875, 1.21875, 1.140625, 0.53125],
        )?;
        pipeline.probe = Some([source, target]);
        Ok(pipeline)
    }

    pub(in crate::compositor) fn allocate(
        &self,
        renderer: &mut GlesRenderer,
        size: Size<i32, BufferCoord>,
        role: WorkingRole,
    ) -> LinearResult<WorkingTexture> {
        self.check_renderer(renderer)?;
        let bytes = checked_bytes(size, self.maximum_size)?;
        let charge = self.budget.charge(bytes)?;
        // Drain Smithay's deferred texture deletions before allocating so GPU storage matches live
        // Charge handles.
        renderer
            .cleanup_texture_cache()
            .map_err(renderer_error("release dropped working textures"))?;
        let saved = renderer
            .with_context(Bindings::save)
            .map_err(renderer_error("save allocation bindings"))?;
        let result: LinearResult<GlesTexture> = (|| {
            check_gl(renderer, "preexisting GL error before RGBA16F allocation")?;
            let mut texture: GlesTexture = renderer
                .create_buffer(WORKING_FORMAT, size)
                .map_err(renderer_error("allocate RGBA16F"))?;
            check_gl(renderer, "allocate RGBA16F")?;
            self.record_bind();
            drop(renderer.bind(&mut texture).map_err(|error| match error {
                GlesError::FramebufferBindingError => LinearError::UnsupportedFramebuffer,
                other => renderer_error("bind RGBA16F framebuffer")(other),
            })?);
            check_gl(renderer, "bind RGBA16F framebuffer")?;
            Ok(texture)
        })();
        let restore = renderer
            .with_context(|gl| saved.restore(gl))
            .map_err(renderer_error("restore allocation bindings"));
        let cleanup = renderer
            .cleanup_texture_cache()
            .map_err(renderer_error("release validation framebuffer"));
        let texture = result?;
        restore?;
        cleanup?;
        let mut working = WorkingTexture {
            texture,
            context: self.key.context.clone(),
            charge,
            role,
        };
        let initialized = self.compose(
            renderer,
            &mut working,
            Some(LinearRgba::TRANSPARENT),
            |_| Ok(()),
        );
        let restore = renderer
            .with_context(|gl| saved.restore(gl))
            .map_err(renderer_error("restore initialized allocation bindings"));
        let _ = initialized?;
        restore?;
        Ok(working)
    }

    fn check_context(&self, context: ContextId<GlesTexture>) -> LinearResult<()> {
        if context == self.key.context {
            Ok(())
        } else {
            Err(LinearError::ForeignContext)
        }
    }

    pub(super) fn check_renderer(&self, renderer: &GlesRenderer) -> LinearResult<()> {
        if let Some(owner) = &self.key.lifetime {
            owner.check(
                renderer.context_id(),
                renderer.egl_context().get_context_handle() as usize,
            )?;
        }
        self.check_context(renderer.context_id())?;
        if renderer.capabilities() != self.key.capabilities {
            return Err(LinearError::RendererCapabilitiesChanged);
        }
        Ok(())
    }
    /// Selected scene draws preserve Smithay native texture synchronization and
    /// surface transform, with interpolation only between already-linear taps.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_working(
        &self,
        source: &WorkingTexture,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque: &[Rectangle<i32, Physical>],
        transform: Transform,
        opacity: f32,
        filter: Option<smithay::backend::renderer::TextureFilter>,
    ) -> Result<(), GlesError> {
        if self.key.context != frame.context_id() {
            return Err(GlesError::FramebufferBindingError);
        }
        if let Some(owner) = &self.key.lifetime {
            owner
                .check(
                    frame.context_id(),
                    frame.egl_context().get_context_handle() as usize,
                )
                .map_err(|_| GlesError::FramebufferBindingError)?;
        }
        let size = source.size();
        // A device-grid copy addresses texel centres exactly. Interpolating
        // with a tiny nonzero weight from varying-coordinate roundoff can
        // round an unchanged FP16 value down on every retained repaint.
        let transformed = transform.transform_size(src.size);
        // A bent texture's corners land anywhere, so it is never on the grid.
        let exact_grid = !frame.texture_mesh_active()
            && transformed.w == f64::from(dst.size.w)
            && transformed.h == f64::from(dst.size.h)
            && [src.loc.x, src.loc.y, src.size.w, src.size.h]
                .iter()
                .all(|v| v.fract() == 0.0);
        frame.with_texture_filter(
            smithay::backend::renderer::TextureFilter::Nearest,
            |frame| {
                frame.render_texture_from_to(
                    &source.texture,
                    src,
                    dst,
                    damage,
                    opaque,
                    transform,
                    opacity,
                    Some(&self.sample),
                    &[
                        Uniform::new("working_size", [size.w as f32, size.h as f32]),
                        Uniform::new(
                            "nearest_sample",
                            if exact_grid
                                || matches!(
                                    filter,
                                    Some(smithay::backend::renderer::TextureFilter::Nearest)
                                )
                            {
                                1.0
                            } else {
                                0.0
                            },
                        ),
                    ],
                )
            },
        )
    }

    /// [`Self::draw_working`] through `program`, a variant of the linear
    /// sampling program a window effect follows ([`SAMPLE_EFFECT_MAIN`]),
    /// with the effect's own `uniforms` beside the sampling ones.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::compositor) fn draw_working_through(
        &self,
        program: &GlesTexProgram,
        uniforms: &[Uniform<'_>],
        source: &WorkingTexture,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        transform: Transform,
        opacity: f32,
    ) -> Result<(), GlesError> {
        if self.key.context != frame.context_id() {
            return Err(GlesError::FramebufferBindingError);
        }
        let size = source.size();
        let mut all = vec![
            Uniform::new("working_size", [size.w as f32, size.h as f32]),
            Uniform::new("nearest_sample", 0.0_f32),
        ];
        all.extend(uniforms.iter().cloned());
        frame.with_texture_filter(
            smithay::backend::renderer::TextureFilter::Nearest,
            |frame| {
                frame.render_texture_from_to(
                    &source.texture,
                    src,
                    dst,
                    damage,
                    &[],
                    transform,
                    opacity,
                    Some(program),
                    &all,
                )
            },
        )
    }

    /// Scoped native bind count (FBO driver overhead is unmeasured and not claimed as zero). Each
    /// scope drains before returning, including on draw errors.
    pub(in crate::compositor) fn framebuffer_binds(&self) -> u64 {
        self.framebuffer_binds.get()
    }
    fn record_bind(&self) {
        self.framebuffer_binds
            .set(self.framebuffer_binds.get().saturating_add(1));
    }

    /// Encoding leaf only: replace every original texel, without spatial
    /// transforms or opacity. Source provenance stays with the import owner.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn decode_encoded(
        &self,
        renderer: &mut GlesRenderer,
        target: &mut WorkingTexture,
        source: &GlesTexture,
        source_context: ContextId<GlesTexture>,
        decoder: &super::color_encoding::SourceDecoder,
        owner: &RendererLifetime,
        mode: seeddesk_core::color::AlphaMode,
    ) -> LinearResult<SyncPoint> {
        self.check_renderer(renderer)?;
        self.check_context(source_context)?;
        if source.size() != target.size() {
            return Err(LinearError::InvalidSize);
        }
        if source.tex_id() == target.texture.tex_id() {
            return Err(LinearError::FeedbackLoop);
        }
        self.compose(renderer, target, None, |linear| {
            decoder.draw_original(&mut linear.frame, owner, source, mode)
        })
    }

    /// Uses existing textures/programs only; Smithay allocates a transient FBO per bind and queues
    /// deletion for normal renderer cleanup. Returned `SyncPoint` must travel with later
    /// submissions and source-buffer release custody.
    pub(in crate::compositor) fn compose(
        &self,
        renderer: &mut GlesRenderer,
        target: &mut WorkingTexture,
        clear: Option<LinearRgba>,
        draw: impl FnOnce(&mut LinearFrame<'_, '_>) -> LinearResult<()>,
    ) -> LinearResult<SyncPoint> {
        self.check_renderer(renderer)?;
        self.check_context(target.context.clone())?;
        let size = target.size();
        let target_id = target.texture.tex_id();
        let result = (|| {
            self.record_bind();
            let mut framebuffer = renderer
                .bind(&mut target.texture)
                .map_err(renderer_error("bind linear scene"))?;
            let frame = renderer
                .render(&mut framebuffer, (size.w, size.h).into(), Transform::Normal)
                .map_err(renderer_error("begin linear scene"))?;
            let mut linear = LinearFrame {
                frame,
                pipeline: self,
                target_id,
            };
            if let Some(clear) = clear {
                linear.overwrite(Rectangle::from_size((size.w, size.h).into()), clear)?;
            }
            draw(&mut linear)?;
            linear
                .frame
                .finish()
                .map_err(renderer_error("finish linear scene"))
        })();
        let cleanup = renderer
            .cleanup_texture_cache()
            .map_err(renderer_error("release scoped linear framebuffer"));
        let sync = result?;
        cleanup?;
        Ok(sync)
    }
}

pub(in crate::compositor) struct LinearFrame<'frame, 'buffer> {
    frame: GlesFrame<'frame, 'buffer>,
    pipeline: &'frame LinearPipeline,
    target_id: u32,
}
impl LinearFrame<'_, '_> {
    fn overwrite(&mut self, dst: Rectangle<i32, Physical>, color: LinearRgba) -> LinearResult<()> {
        self.draw_solid(dst, color, 1.0, false)
    }
    pub(in crate::compositor) fn solid(
        &mut self,
        dst: Rectangle<i32, Physical>,
        color: LinearRgba,
        opacity: f32,
    ) -> LinearResult<()> {
        self.draw_solid(dst, color, opacity, true)
    }
    fn draw_solid(
        &mut self,
        dst: Rectangle<i32, Physical>,
        color: LinearRgba,
        opacity: f32,
        blend: bool,
    ) -> LinearResult<()> {
        validate_opacity(opacity)?;
        let saved = self
            .frame
            .with_context(|gl| BlendState::set(gl, blend))
            .map_err(renderer_error("set linear blend"))?;
        let result = self.frame.render_pixel_shader_to(
            &self.pipeline.solid,
            Rectangle::from_size((dst.size.w as f64, dst.size.h as f64).into()),
            dst,
            (dst.size.w, dst.size.h).into(),
            None,
            opacity,
            &[Uniform::new("linear_rgba", color.0)],
        );
        self.frame
            .with_context(|gl| saved.restore(gl))
            .map_err(renderer_error("restore linear blend"))?;
        result.map_err(renderer_error("draw linear solid"))
    }
    /// The source must already be decoded *before* this spatial interpolation.
    /// Opacity scales premultiplied RGB and coverage together in the shader.
    pub(in crate::compositor) fn texture(
        &mut self,
        source: &WorkingTexture,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        opacity: f32,
    ) -> LinearResult<()> {
        validate_opacity(opacity)?;
        self.pipeline.check_context(source.context.clone())?;
        if source.texture.tex_id() == self.target_id {
            return Err(LinearError::FeedbackLoop);
        }
        let saved = self
            .frame
            .with_context(|gl| BlendState::set(gl, true))
            .map_err(renderer_error("set linear sampler blend"))?;
        let size = source.size();
        let result = self.frame.render_texture_from_to(
            &source.texture,
            src,
            dst,
            &[Rectangle::from_size(dst.size)],
            &[],
            Transform::Normal,
            opacity,
            Some(&self.pipeline.sample),
            &[
                Uniform::new("working_size", [size.w as f32, size.h as f32]),
                Uniform::new("nearest_sample", 0.0),
            ],
        );
        self.frame
            .with_context(|gl| saved.restore(gl))
            .map_err(renderer_error("restore linear sampler blend"))?;
        result.map_err(renderer_error("sample linear texture"))
    }
}
impl WorkingTexture {
    /// Encoding leaf only. No raw working handle escapes this typed operation.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn encode_to(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        program: &GlesTexProgram,
        uniforms: &[Uniform<'_>],
    ) -> LinearResult<()> {
        if self.context != frame.context_id() {
            return Err(LinearError::ForeignContext);
        }
        // Detect native framebuffer feedback without exposing the owned texture.
        let feedback = frame
            .with_context(|gl| unsafe {
                let mut framebuffer = 0;
                gl.GetIntegerv(ffi::DRAW_FRAMEBUFFER_BINDING, &mut framebuffer);
                if framebuffer == 0 {
                    return false;
                }
                let mut kind = 0;
                let mut name = 0;
                gl.GetFramebufferAttachmentParameteriv(
                    ffi::DRAW_FRAMEBUFFER,
                    ffi::COLOR_ATTACHMENT0,
                    ffi::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE,
                    &mut kind,
                );
                if kind as u32 != ffi::TEXTURE {
                    return false;
                }
                gl.GetFramebufferAttachmentParameteriv(
                    ffi::DRAW_FRAMEBUFFER,
                    ffi::COLOR_ATTACHMENT0,
                    ffi::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME,
                    &mut name,
                );
                name as u32 == self.texture.tex_id()
            })
            .map_err(renderer_error("inspect encoding feedback"))?;
        if feedback {
            return Err(LinearError::FeedbackLoop);
        }
        native_encoding_draw(frame, &self.texture, src, dst, damage, program, uniforms)
    }
}

/// Native draws retain Smithay's upload waits/read fences and caller blend state.
/// Nearest is sufficient at decoder centres and for final device-grid encoding;
/// all spatial filtering belongs to the earlier linear composition stage.
#[allow(clippy::too_many_arguments)]
pub(super) fn native_encoding_draw(
    frame: &mut GlesFrame<'_, '_>,
    source: &GlesTexture,
    src: Rectangle<f64, BufferCoord>,
    dst: Rectangle<i32, Physical>,
    damage: &[Rectangle<i32, Physical>],
    program: &GlesTexProgram,
    uniforms: &[Uniform<'_>],
) -> LinearResult<()> {
    let saved = frame
        .with_context(|gl| BlendState::set(gl, false))
        .map_err(renderer_error("set encoding overwrite"))?;
    let result = frame.with_texture_filter(
        smithay::backend::renderer::TextureFilter::Nearest,
        |frame| {
            frame.render_texture_from_to(
                source,
                src,
                dst,
                damage,
                &[],
                Transform::Normal,
                1.0,
                Some(program),
                uniforms,
            )
        },
    );
    let restore = frame
        .with_context(|gl| saved.restore(gl))
        .map_err(renderer_error("restore encoding blend"));
    result.map_err(renderer_error("draw native encoding"))?;
    restore
}

fn validate_opacity(opacity: f32) -> LinearResult<()> {
    if opacity.is_finite() && (0.0..=1.0).contains(&opacity) {
        Ok(())
    } else {
        Err(LinearError::InvalidOpacity)
    }
}
fn checked_bytes(size: Size<i32, BufferCoord>, maximum: i32) -> LinearResult<usize> {
    if size.w <= 0 || size.h <= 0 || size.w > maximum || size.h > maximum {
        return Err(LinearError::InvalidSize);
    }
    (size.w as usize)
        .checked_mul(size.h as usize)
        .and_then(|pixels| pixels.checked_mul(8))
        .ok_or(LinearError::InvalidSize)
}
fn check_gl(renderer: &mut GlesRenderer, operation: &'static str) -> LinearResult<()> {
    let code = renderer
        .with_context(|gl| unsafe { gl.GetError() })
        .map_err(renderer_error(operation))?;
    if code == ffi::NO_ERROR {
        Ok(())
    } else {
        Err(LinearError::Gl { operation, code })
    }
}
fn compare_probe(
    operation: &'static str,
    actual: [f32; 4],
    expected: [f32; 4],
) -> LinearResult<()> {
    if actual
        .iter()
        .zip(expected)
        .any(|(a, e)| !a.is_finite() || (*a - e).abs() > PROBE_TOLERANCE)
    {
        Err(LinearError::ProbeMismatch {
            operation,
            actual,
            expected,
        })
    } else {
        Ok(())
    }
}
/// Smithay 0.7 map_texture hardcodes 4 B/px even for HALF_FLOAT; use bounded glReadPixels instead.
fn read_probe(
    renderer: &mut GlesRenderer,
    texture: &mut WorkingTexture,
) -> LinearResult<Vec<[f32; 4]>> {
    let size = texture.size();
    let mut pixels = vec![[0.0f32; 4]; checked_bytes(size, i32::MAX)? / 8];
    let result = (|| {
        let mut framebuffer = renderer
            .bind(&mut texture.texture)
            .map_err(renderer_error("bind FP16 readback"))?;
        let mut frame = renderer
            .render(&mut framebuffer, (size.w, size.h).into(), Transform::Normal)
            .map_err(renderer_error("begin FP16 readback"))?;
        frame
            .with_context(|gl| {
                let saved = ReadbackState::set(gl);
                // SAFETY: owned FP16 framebuffer; contiguous RGBA float storage of
                // exactly width*height pixels, pack buffer/row/skip settings reset.
                let code = unsafe {
                    gl.ReadPixels(
                        0,
                        0,
                        size.w,
                        size.h,
                        ffi::RGBA,
                        ffi::FLOAT,
                        pixels.as_mut_ptr().cast(),
                    );
                    gl.GetError()
                };
                saved.restore(gl);
                if code == ffi::NO_ERROR {
                    Ok(())
                } else {
                    Err(LinearError::Gl {
                        operation: "read FP16 probe",
                        code,
                    })
                }
            })
            .map_err(renderer_error("read FP16 probe context"))??;
        let _ = frame
            .finish()
            .map_err(renderer_error("finish FP16 readback"))?;
        Ok(())
    })();
    let cleanup = renderer
        .cleanup_texture_cache()
        .map_err(renderer_error("release FP16 readback objects"));
    result?;
    cleanup?;
    Ok(pixels)
}
#[cfg(test)]
pub(super) fn encoding_test_pixels(
    renderer: &mut GlesRenderer,
    texture: &mut WorkingTexture,
) -> LinearResult<Vec<[f32; 4]>> {
    read_probe(renderer, texture)
}
struct ReadbackState {
    pack_buffer: i32,
    read_buffer: i32,
    parameters: [i32; 4],
}
const PACK_PARAMETERS: [u32; 4] = [
    ffi::PACK_ALIGNMENT,
    ffi::PACK_ROW_LENGTH,
    ffi::PACK_SKIP_ROWS,
    ffi::PACK_SKIP_PIXELS,
];
impl ReadbackState {
    fn set(gl: &ffi::Gles2) -> Self {
        let mut state = Self {
            pack_buffer: 0,
            read_buffer: 0,
            parameters: [0; 4],
        };
        unsafe {
            gl.GetIntegerv(ffi::PIXEL_PACK_BUFFER_BINDING, &mut state.pack_buffer);
            gl.GetIntegerv(ffi::READ_BUFFER, &mut state.read_buffer);
            gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, 0);
            gl.ReadBuffer(ffi::COLOR_ATTACHMENT0);
            for (index, parameter) in PACK_PARAMETERS.into_iter().enumerate() {
                gl.GetIntegerv(parameter, &mut state.parameters[index]);
                gl.PixelStorei(parameter, if index == 0 { 1 } else { 0 });
            }
        }
        state
    }
    fn restore(self, gl: &ffi::Gles2) {
        unsafe {
            for (parameter, value) in PACK_PARAMETERS.into_iter().zip(self.parameters) {
                gl.PixelStorei(parameter, value);
            }
            gl.ReadBuffer(self.read_buffer as u32);
            gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, self.pack_buffer as u32);
        }
    }
}

// Raw GL is confined to cold readback, blend state and preserving the bindings that
// Smithay's allocator changes. Every fallible native call restores its snapshot.
#[derive(Clone, Copy)]
struct Bindings {
    active: i32,
    texture: i32,
    draw: i32,
    read: i32,
}
impl Bindings {
    fn save(gl: &ffi::Gles2) -> Self {
        let mut state = Self {
            active: 0,
            texture: 0,
            draw: 0,
            read: 0,
        };
        unsafe {
            gl.GetIntegerv(ffi::ACTIVE_TEXTURE, &mut state.active);
            gl.GetIntegerv(ffi::TEXTURE_BINDING_2D, &mut state.texture);
            gl.GetIntegerv(ffi::DRAW_FRAMEBUFFER_BINDING, &mut state.draw);
            gl.GetIntegerv(ffi::READ_FRAMEBUFFER_BINDING, &mut state.read);
        }
        state
    }
    fn restore(self, gl: &ffi::Gles2) {
        unsafe {
            gl.ActiveTexture(self.active as u32);
            gl.BindTexture(ffi::TEXTURE_2D, self.texture as u32);
            gl.BindFramebuffer(ffi::DRAW_FRAMEBUFFER, self.draw as u32);
            gl.BindFramebuffer(ffi::READ_FRAMEBUFFER, self.read as u32);
        }
    }
}
struct BlendState {
    enabled: bool,
    rgb: i32,
    alpha: i32,
    factors: [i32; 4],
}
impl BlendState {
    fn set(gl: &ffi::Gles2, enabled: bool) -> Self {
        let mut state = Self {
            enabled: false,
            rgb: 0,
            alpha: 0,
            factors: [0; 4],
        };
        unsafe {
            state.enabled = gl.IsEnabled(ffi::BLEND) != ffi::FALSE;
            gl.GetIntegerv(ffi::BLEND_EQUATION_RGB, &mut state.rgb);
            gl.GetIntegerv(ffi::BLEND_EQUATION_ALPHA, &mut state.alpha);
            if enabled {
                gl.Enable(ffi::BLEND);
            } else {
                gl.Disable(ffi::BLEND);
            }
            for (parameter, value) in [
                ffi::BLEND_SRC_RGB,
                ffi::BLEND_DST_RGB,
                ffi::BLEND_SRC_ALPHA,
                ffi::BLEND_DST_ALPHA,
            ]
            .into_iter()
            .zip(&mut state.factors)
            {
                gl.GetIntegerv(parameter, value);
            }
            gl.BlendFuncSeparate(
                ffi::ONE,
                ffi::ONE_MINUS_SRC_ALPHA,
                ffi::ONE,
                ffi::ONE_MINUS_SRC_ALPHA,
            );
            gl.BlendEquationSeparate(ffi::FUNC_ADD, ffi::FUNC_ADD);
        }
        state
    }
    fn restore(self, gl: &ffi::Gles2) {
        unsafe {
            gl.BlendEquationSeparate(self.rgb as u32, self.alpha as u32);
            gl.BlendFuncSeparate(
                self.factors[0] as u32,
                self.factors[1] as u32,
                self.factors[2] as u32,
                self.factors[3] as u32,
            );
            if self.enabled {
                gl.Enable(ffi::BLEND);
            } else {
                gl.Disable(ffi::BLEND);
            }
        }
    }
}

#[cfg(test)]
#[path = "linear_tests.rs"]
mod tests;
