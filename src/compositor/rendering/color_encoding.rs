//! Prepared source and destination SDR resources. Preparation is cold and cached;
//! draws reuse programs, packed LUTs and caller-owned targets. No scene selection,
//! client cache, buffer release or output policy lives here.
//!
//! The renderer owner must create one non-Clone RendererLifetime per native
//! renderer incarnation, retain it beside that renderer, and retire it first.
//! Every preparation/draw requires the current owner token. Cached keys retain
//! its unique marker, not its live ownership. Exact EGL handles plus live marker
//! identity scope LUT ordering; ContextId is only texture share-group provenance.
//! Shared working textures still use native TextureSync when read elsewhere.
//!
//! Each curve has 2..=4096 UNORM16 entries, stored losslessly as RG bytes of an
//! RGBA8 atlas, nearest fetched at centres with manual highp interpolation.
//! Source: one original-texel tap + six LUT taps. Destination: one working tap,
//! at most 48 forward-LUT taps (two endpoints + twelve lower-bound steps + two
//! interpolation endpoints per channel), plus six calibration taps. No inverse
//! LUT interpolation crosses a plateau. Highp still rounds arithmetic; FP16
//! retained inputs have already rounded (normal relative error < 2^-10,
//! including native stores that truncate rather than round to nearest), and
//! UNORM16 forward data has its canonical quantization. Inverse slopes amplify
//! input error; there is no universal output tolerance across discontinuities.
//!
//! One atlas is <= 98304 payload bytes (six full curves); source <= 49152.
//! Padding to 256-wide rows is included in the checked caller-supplied budget.
//! Driver/program/FBO overhead and GPU timing are unmeasured, not included in
//! that payload ledger. Managed scene owners share the production payload cap.
#![allow(dead_code)] // Explicit encoder API also exercised independently by diagnostics.

use super::linear::{
    Budget, Charge, LinearError, LinearPipeline, RendererLifetime, RendererLifetimeKey,
    WorkingTexture,
};
use seeddesk_core::color::{
    AlphaMode, SdrGamutMap, SdrImageDescription, SdrPrimaries, SdrTransfer, SourceToWorking,
    TransferCurve, WorkingToDestination,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            gles::{
                ffi, Capability, GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture,
                Uniform, UniformName, UniformType,
            },
            sync::SyncPoint,
            ContextId, Frame, ImportMem, Renderer, Texture,
        },
    },
    utils::{Buffer, Physical, Rectangle},
};
use std::{fmt, rc::Rc};

type Result<T> = std::result::Result<T, EncodingError>;
#[derive(Clone, Debug)]
pub(in crate::compositor) enum EncodingError {
    Native(Rc<GlesError>),
    Linear(LinearError),
    UnsupportedLimits,
    ForeignContext,
    CapabilitiesChanged,
    InvalidGeometry,
    BudgetExceeded {
        requested: usize,
        retained: usize,
        limit: usize,
    },
}
impl fmt::Display for EncodingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SDR encoding resource: {self:?}")
    }
}
impl std::error::Error for EncodingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Native(error) => Some(error.as_ref()),
            Self::Linear(error) => Some(error),
            _ => None,
        }
    }
}
impl From<GlesError> for EncodingError {
    fn from(v: GlesError) -> Self {
        Self::Native(Rc::new(v))
    }
}
impl From<LinearError> for EncodingError {
    fn from(v: LinearError) -> Self {
        Self::Linear(v)
    }
}

const HEADER: &str = r#"#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
uniform highp samplerExternalOES tex;
#else
uniform highp sampler2D tex;
#endif
precision highp float;
uniform float alpha;
varying vec2 v_coords;
uniform highp sampler2D color_luts;
uniform vec2 atlas_size;
uniform vec2 curve_r; uniform vec2 curve_g; uniform vec2 curve_b;
uniform vec3 row_r; uniform vec3 row_g; uniform vec3 row_b;
float entry(float index) {
    vec2 address = vec2(mod(index, atlas_size.x), floor(index / atlas_size.x));
    vec2 bytes = floor(texture2D(color_luts, (address + 0.5) / atlas_size).rg * 255.0 + 0.5);
    return bytes.x * 256.0 + bytes.y;
}
float curve(float x, vec2 d) {
    float p = clamp(x, 0.0, 1.0) * (d.y - 1.0);
    float lo = floor(p);
    return mix(entry(d.x + lo), entry(d.x + min(lo + 1.0, d.y - 1.0)), p - lo) / 65535.0;
}
vec3 matrix_rgb(vec3 rgb) { return vec3(dot(row_r, rgb), dot(row_g, rgb), dot(row_b, rgb)); }
"#;
const DECODE: &str = r#"
uniform float premultiplied;
uniform float y_inverted;
void main() {
    // Exact equal source/target dimensions + native nearest taps. Native texture
    // matrix handles the import's y inversion, never a crop or surface transform.
    // Smithay's native flipped texture matrix negates Y without the unit
    // translation. Restore it using actual import metadata before the tap.
    // An upstream report would make sense; do not alter sync/import custody.
    vec4 electrical = texture2D(tex, vec2(v_coords.x, v_coords.y + y_inverted));
#if defined(NO_ALPHA)
    electrical.a = 1.0;
#endif
    if (electrical.a == 0.0) { gl_FragColor = vec4(0.0); return; }
    vec3 straight = electrical.rgb / mix(1.0, electrical.a, premultiplied);
    vec3 decoded = vec3(curve(straight.r, curve_r), curve(straight.g, curve_g), curve(straight.b, curve_b));
    gl_FragColor = vec4(matrix_rgb(decoded) * electrical.a, electrical.a) * alpha;
}
"#;
const ENCODE: &str = r#"
uniform vec3 luminance;
uniform vec2 calibrate_r; uniform vec2 calibrate_g; uniform vec2 calibrate_b;
uniform float output_alpha;
float inverse(float x, vec2 d) {
    float y = clamp(x, 0.0, 1.0) * 65535.0;
    if (y <= entry(d.x)) return 0.0;
    if (y >= entry(d.x + d.y - 1.0)) return 1.0;
    float lo = 0.0; float hi = d.y - 1.0;
    // Lower bound on canonical FORWARD values, including the first plateau x.
    for (int i = 0; i < 12; i++) {
        float mid = floor((lo + hi) * 0.5);
        if (entry(d.x + mid) < y) lo = mid + 1.0; else hi = mid;
    }
    float a = entry(d.x + lo - 1.0);
    float b = entry(d.x + lo);
    return (lo - 1.0 + (y - a) / (b - a)) / (d.y - 1.0);
}
vec3 gamut(vec3 rgb) {
    if (all(greaterThanEqual(rgb, vec3(0.0))) && all(lessThanEqual(rgb, vec3(1.0)))) return rgb;
    float scale = max(1.0, max(abs(rgb.r), max(abs(rgb.g), abs(rgb.b))));
    float n = clamp(dot(luminance, rgb / scale) * scale, 0.0, 1.0);
    vec3 d = rgb - n;
    float t = 1.0;
    if (d.r > 0.0) t = min(t, (1.0 - n) / d.r); else if (d.r < 0.0) t = min(t, -n / d.r);
    if (d.g > 0.0) t = min(t, (1.0 - n) / d.g); else if (d.g < 0.0) t = min(t, -n / d.g);
    if (d.b > 0.0) t = min(t, (1.0 - n) / d.b); else if (d.b < 0.0) t = min(t, -n / d.b);
    return clamp(n + t * d, 0.0, 1.0);
}
void main() {
    vec4 working = texture2D(tex, v_coords);
    // Physical over-black never divides premultiplied light by coverage.
    vec3 linear = working.rgb;
    if (output_alpha > 0.5) {
        linear = working.a == 0.0 ? vec3(0.0) : working.rgb / working.a;
    }
    vec3 mapped = gamut(matrix_rgb(linear));
    vec3 encoded = vec3(inverse(mapped.r, curve_r), inverse(mapped.g, curve_g), inverse(mapped.b, curve_b));
    encoded = vec3(curve(encoded.r, calibrate_r), curve(encoded.g, calibrate_g), curve(encoded.b, calibrate_b));
    if (output_alpha > 1.5) encoded *= working.a;
    if (output_alpha > 0.5 && working.a == 0.0) encoded = vec3(0.0);
    gl_FragColor = vec4(encoded, output_alpha < 0.5 ? 1.0 : working.a) * alpha;
}
"#;

#[derive(Clone, Copy, Debug)]
pub(in crate::compositor) enum EncodedAlpha {
    /// Encode working light over black directly; force encoded alpha to one.
    /// Physical scenes should already be opaque before reaching this operation.
    OpaqueOverBlack,
    Straight,
    Premultiplied,
}
impl EncodedAlpha {
    fn index(self) -> usize {
        match self {
            Self::OpaqueOverBlack => 0,
            Self::Straight => 1,
            Self::Premultiplied => 2,
        }
    }
}

#[derive(PartialEq, Eq)]
struct ContextKey {
    lifetime: RendererLifetimeKey,
    context: ContextId<GlesTexture>,
    native_context: usize,
    capabilities: Vec<Capability>,
}
impl ContextKey {
    fn of(renderer: &GlesRenderer, owner: &RendererLifetime) -> Result<Self> {
        Ok(Self {
            lifetime: owner.key(renderer)?,
            context: renderer.context_id(),
            native_context: renderer.egl_context().get_context_handle() as usize,
            capabilities: renderer.capabilities().to_vec(),
        })
    }
    fn check(
        &self,
        context: ContextId<GlesTexture>,
        native_context: usize,
        capabilities: &[Capability],
        owner: &RendererLifetime,
    ) -> Result<()> {
        if !self.lifetime.matches(owner)
            || self.context != context
            || self.native_context != native_context
        {
            return Err(EncodingError::ForeignContext);
        }
        if self.capabilities != capabilities {
            return Err(EncodingError::CapabilitiesChanged);
        }
        Ok(())
    }
}
type DestinationKey = (WorkingToDestination, Option<[TransferCurve; 3]>);
type DestinationData<'a> = ([f64; 3], Option<&'a [TransferCurve; 3]>);

struct Cached<K, T> {
    key: K,
    context: ContextKey,
    retained: usize,
    result: Result<Rc<T>>,
}
impl<K: PartialEq, T> Cached<K, T> {
    fn matches(
        &self,
        key: &K,
        renderer: &GlesRenderer,
        owner: &RendererLifetime,
        budget: &Budget,
    ) -> bool {
        self.key == *key
            && self.context.lifetime.matches(owner)
            && self.context.context == renderer.context_id()
            && self.context.native_context == renderer.egl_context().get_context_handle() as usize
            && self.context.capabilities == renderer.capabilities()
            && !(matches!(self.result, Err(EncodingError::BudgetExceeded { .. }))
                && budget.retained.get() < self.retained)
    }
}
/// One most-recent source and destination preparation. Caller-held active and
/// rollback resources remain charged after replacement; failures unwind fully.
/// No per-buffer/global client cache. Context/canonical-data changes invalidate.
pub(in crate::compositor) struct EncodingPreparation {
    budget: Rc<Budget>,
    source: Option<Cached<SourceToWorking, SourceDecoder>>,
    destination: Option<Cached<DestinationKey, DestinationEncoder>>,
}
impl EncodingPreparation {
    #[cfg(test)]
    pub(in crate::compositor) fn new(lut_budget_bytes: usize) -> Self {
        Self::with_budget(Budget::new(lut_budget_bytes))
    }
    pub(super) fn with_budget(budget: Rc<Budget>) -> Self {
        Self {
            budget,
            source: None,
            destination: None,
        }
    }
    pub(in crate::compositor) fn retained_lut_bytes(&self) -> usize {
        self.budget.retained.get()
    }
    pub(in crate::compositor) fn prepare_source(
        &mut self,
        renderer: &mut GlesRenderer,
        owner: &RendererLifetime,
        stage: &SourceToWorking,
    ) -> Result<Rc<SourceDecoder>> {
        owner.key(renderer)?;
        if let Some(c) = &self.source {
            if c.matches(stage, renderer, owner, &self.budget) {
                return c.result.clone();
            }
        }
        self.source = None;
        let result = Resources::prepare(
            renderer,
            owner,
            &self.budget,
            stage.decode_trcs(),
            stage.matrix().shader_values(),
            None,
        )
        .map(|resources| Rc::new(SourceDecoder { resources }));
        self.source = Some(Cached {
            key: stage.clone(),
            context: ContextKey::of(renderer, owner)?,
            retained: self.budget.retained.get(),
            result: result.clone(),
        });
        result
    }
    pub(in crate::compositor) fn prepare_destination(
        &mut self,
        renderer: &mut GlesRenderer,
        owner: &RendererLifetime,
        stage: &WorkingToDestination,
        calibration: Option<&[TransferCurve; 3]>,
    ) -> Result<Rc<DestinationEncoder>> {
        owner.key(renderer)?;
        let key = (stage.clone(), calibration.cloned());
        if let Some(c) = &self.destination {
            if c.matches(&key, renderer, owner, &self.budget) {
                return c.result.clone();
            }
        }
        self.destination = None;
        let SdrGamutMap::Perceptual = stage.gamut_map();
        let canonical = stage.description().matrix_trc();
        let result = Resources::prepare(
            renderer,
            owner,
            &self.budget,
            canonical.decode_trcs(),
            stage.matrix().shader_values(),
            Some((stage.luminance_weights(), calibration)),
        )
        .map(|resources| Rc::new(DestinationEncoder { resources }));
        self.destination = Some(Cached {
            key,
            context: ContextKey::of(renderer, owner)?,
            retained: self.budget.retained.get(),
            result: result.clone(),
        });
        result
    }
    /// Canonical public capture: exact identity adjustment and no calibration.
    /// Even Off needs the sRGB forward-curve inverse on a linear scene.
    pub(in crate::compositor) fn prepare_public_encoder(
        &mut self,
        renderer: &mut GlesRenderer,
        owner: &RendererLifetime,
    ) -> Result<Rc<DestinationEncoder>> {
        let description =
            SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::CompoundPower24);
        let stage = WorkingToDestination::new(&description, SdrGamutMap::Perceptual)
            .expect("canonical sRGB destination");
        self.prepare_destination(renderer, owner, &stage, None)
    }
}

pub(in crate::compositor) struct SourceDecoder {
    resources: Resources,
}
impl SourceDecoder {
    /// Context provenance must come from the native import owner, never client
    /// claims. Intrinsic alpha only; surface opacity belongs to LinearFrame.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::compositor) fn decode_into(
        &self,
        pipeline: &LinearPipeline,
        renderer: &mut GlesRenderer,
        owner: &RendererLifetime,
        encoded: &GlesTexture,
        encoded_context: ContextId<GlesTexture>,
        target: &mut WorkingTexture,
        mode: AlphaMode,
    ) -> Result<SyncPoint> {
        self.resources.key.check(
            renderer.context_id(),
            renderer.egl_context().get_context_handle() as usize,
            renderer.capabilities(),
            owner,
        )?;
        if encoded_context != renderer.context_id() {
            return Err(EncodingError::ForeignContext);
        }
        pipeline.check_renderer(renderer)?;
        let saved = renderer
            .with_context(|gl| UploadBinding::save_source(gl, self.resources.external_sampler))?;
        let result = pipeline.decode_encoded(
            renderer,
            target,
            encoded,
            encoded_context,
            self,
            owner,
            mode,
        );
        let restore = renderer.with_context(|gl| saved.restore(gl));
        let sync = result?;
        restore?;
        Ok(sync)
    }
    /// The only ingress into owned working storage takes this prepared decoder,
    /// never an arbitrary caller shader that could relabel encoded RGB as linear.
    pub(super) fn draw_original(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        owner: &RendererLifetime,
        source: &GlesTexture,
        mode: AlphaMode,
    ) -> std::result::Result<(), LinearError> {
        if !self.resources.key.lifetime.matches(owner)
            || self.resources.key.context != frame.context_id()
            || self.resources.key.native_context
                != frame.egl_context().get_context_handle() as usize
        {
            return Err(LinearError::ForeignContext);
        }
        if self.resources.key.capabilities != frame.capabilities() {
            return Err(LinearError::RendererCapabilitiesChanged);
        }
        let saved = frame
            .with_context(|gl| AtlasBinding::bind(gl, &self.resources.atlas))
            .map_err(|source| LinearError::Renderer {
                operation: "bind source LUT",
                source: Rc::new(source),
            })?;
        let size = source.size();
        let index = usize::from(matches!(mode, AlphaMode::Premultiplied))
            + 2 * usize::from(source.is_y_inverted());
        let result = super::linear::native_encoding_draw(
            frame,
            source,
            Rectangle::from_size((size.w as f64, size.h as f64).into()),
            Rectangle::from_size((size.w, size.h).into()),
            &[Rectangle::from_size((size.w, size.h).into())],
            &self.resources.program,
            &self.resources.uniforms[index],
        );
        let restore = frame
            .with_context(|gl| saved.restore(gl))
            .map_err(|source| LinearError::Renderer {
                operation: "restore source LUT",
                source: Rc::new(source),
            });
        result?;
        restore
    }
}
pub(in crate::compositor) struct DestinationEncoder {
    resources: Resources,
}
impl DestinationEncoder {
    /// Device-grid only: reject scaling/fractional crops. Spatial filtering is
    /// already complete in the retained working scene, before this nonlinear op.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::compositor) fn draw(
        &self,
        source: &WorkingTexture,
        frame: &mut GlesFrame<'_, '_>,
        owner: &RendererLifetime,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        alpha: EncodedAlpha,
    ) -> Result<()> {
        self.resources.key.check(
            frame.context_id(),
            frame.egl_context().get_context_handle() as usize,
            frame.capabilities(),
            owner,
        )?;
        let size = source.size();
        let geometry = [src.loc.x, src.loc.y, src.size.w, src.size.h];
        if geometry.iter().any(|v| !v.is_finite() || v.fract() != 0.0)
            || src.loc.x < 0.0
            || src.loc.y < 0.0
            || src.size.w <= 0.0
            || src.size.h <= 0.0
            || src.loc.x + src.size.w > f64::from(size.w)
            || src.loc.y + src.size.h > f64::from(size.h)
            || src.size.w != f64::from(dst.size.w)
            || src.size.h != f64::from(dst.size.h)
        {
            return Err(EncodingError::InvalidGeometry);
        }
        let saved = frame.with_context(|gl| AtlasBinding::bind(gl, &self.resources.atlas))?;
        let result = source.encode_to(
            frame,
            src,
            dst,
            damage,
            &self.resources.program,
            &self.resources.uniforms[alpha.index()],
        );
        let restore = frame.with_context(|gl| saved.restore(gl));
        result?;
        restore?;
        Ok(())
    }
}

struct Atlas {
    pixels: Vec<u8>,
    width: i32,
    height: i32,
    descriptors: Vec<[f32; 2]>,
}
impl Atlas {
    fn pack(curves: impl IntoIterator<Item = TransferCurve>, maximum: i32) -> Result<Self> {
        if maximum < 1 {
            return Err(EncodingError::UnsupportedLimits);
        }
        let mut pixels = Vec::new();
        let mut descriptors = Vec::new();
        for curve in curves {
            if descriptors.len() == 6 {
                return Err(EncodingError::UnsupportedLimits);
            }
            descriptors.push([(pixels.len() / 4) as f32, curve.samples().len() as f32]);
            for sample in curve.samples() {
                let [hi, lo] = sample.to_be_bytes();
                pixels.extend_from_slice(&[hi, lo, 0, 255]);
            }
        }
        let width = maximum.min(256);
        let height = (pixels.len() / 4).div_ceil(width as usize);
        if height > maximum as usize {
            return Err(EncodingError::UnsupportedLimits);
        }
        let bytes = (width as usize)
            .checked_mul(height)
            .and_then(|n| n.checked_mul(4))
            .ok_or(EncodingError::UnsupportedLimits)?;
        pixels.resize(bytes, 0);
        Ok(Self {
            pixels,
            width,
            height: height as i32,
            descriptors,
        })
    }
}
struct Resources {
    key: ContextKey,
    external_sampler: bool,
    atlas: GlesTexture,
    program: GlesTexProgram,
    uniforms: [Vec<Uniform<'static>>; 4],
    _charge: Rc<Charge>,
}
impl Resources {
    fn prepare(
        renderer: &mut GlesRenderer,
        owner: &RendererLifetime,
        budget: &Rc<Budget>,
        curves: &[TransferCurve; 3],
        matrix: [[f32; 3]; 3],
        destination: Option<DestinationData<'_>>,
    ) -> Result<Self> {
        let (maximum, units, precision, vectors, external_sampler) =
            renderer.with_context(|gl| unsafe {
                let mut maximum = 0;
                let mut units = 0;
                let mut precision = 0;
                let mut vectors = 0;
                let mut range = [0; 2];
                gl.GetIntegerv(ffi::MAX_TEXTURE_SIZE, &mut maximum);
                gl.GetIntegerv(ffi::MAX_TEXTURE_IMAGE_UNITS, &mut units);
                gl.GetIntegerv(ffi::MAX_FRAGMENT_UNIFORM_VECTORS, &mut vectors);
                gl.GetShaderPrecisionFormat(
                    ffi::FRAGMENT_SHADER,
                    ffi::HIGH_FLOAT,
                    range.as_mut_ptr(),
                    &mut precision,
                );
                let extensions = gl.GetString(ffi::EXTENSIONS);
                let external_sampler = !extensions.is_null()
                    && std::ffi::CStr::from_ptr(extensions.cast())
                        .to_bytes()
                        .split(|v| *v == b' ')
                        .any(|v| v == b"GL_OES_EGL_image_external");
                (maximum, units, precision, vectors, external_sampler)
            })?;
        if units < 2 || precision < 23 || vectors < 16 {
            return Err(EncodingError::UnsupportedLimits);
        }
        let identity = std::array::from_fn(|_| TransferCurve::identity());
        let calibration = destination.map(|(_, calibration)| calibration.unwrap_or(&identity));
        let atlas = Atlas::pack(
            curves
                .iter()
                .cloned()
                .chain(calibration.into_iter().flatten().cloned()),
            maximum,
        )?;
        let charge = budget
            .charge(atlas.pixels.len())
            .map_err(|error| match error {
                LinearError::BudgetExceeded {
                    requested,
                    retained,
                    limit,
                } => EncodingError::BudgetExceeded {
                    requested,
                    retained,
                    limit,
                },
                other => EncodingError::Linear(other),
            })?;
        renderer.cleanup_texture_cache()?;
        let mut names = vec![
            UniformName::new("color_luts", UniformType::_1i),
            UniformName::new("atlas_size", UniformType::_2f),
        ];
        let curve_names = [
            "curve_r",
            "curve_g",
            "curve_b",
            "calibrate_r",
            "calibrate_g",
            "calibrate_b",
        ];
        for name in curve_names.iter().take(atlas.descriptors.len()) {
            names.push(UniformName::new(*name, UniformType::_2f));
        }
        names.extend(
            ["row_r", "row_g", "row_b"].map(|name| UniformName::new(name, UniformType::_3f)),
        );
        names.push(UniformName::new(
            if destination.is_some() {
                "output_alpha"
            } else {
                "premultiplied"
            },
            UniformType::_1f,
        ));
        if destination.is_some() {
            names.push(UniformName::new("luminance", UniformType::_3f));
        } else {
            names.push(UniformName::new("y_inverted", UniformType::_1f));
        }
        let shader = format!(
            "{HEADER}{}",
            if destination.is_some() {
                ENCODE
            } else {
                DECODE
            }
        );
        let program =
            super::gpu::compiled(crate::performance::GpuProgramKind::ColorEncoding, || {
                renderer.compile_custom_texture_shader(&shader, &names)
            })?;
        let saved = renderer.with_context(UploadBinding::save)?;
        let uploaded = renderer.import_memory(
            &atlas.pixels,
            Fourcc::Abgr8888,
            (atlas.width, atlas.height).into(),
            false,
        );
        let restore = renderer.with_context(|gl| saved.restore(gl));
        let texture = uploaded?;
        restore?;
        // Immutable LUT uploaded and used only on this exact context/command
        // stream: GL orders upload before samples. No raw sync ownership or
        // shared-context access is taken; retain it until all draws are queued.
        renderer.with_context(|gl| unsafe {
            let saved = AtlasBinding::bind(gl, &texture);
            for parameter in [ffi::TEXTURE_MIN_FILTER, ffi::TEXTURE_MAG_FILTER] {
                gl.TexParameteri(ffi::TEXTURE_2D, parameter, ffi::NEAREST as i32);
            }
            for parameter in [ffi::TEXTURE_WRAP_S, ffi::TEXTURE_WRAP_T] {
                gl.TexParameteri(ffi::TEXTURE_2D, parameter, ffi::CLAMP_TO_EDGE as i32);
            }
            saved.restore(gl);
        })?;
        let mut uniforms = vec![
            Uniform::new("color_luts", 1i32),
            Uniform::new("atlas_size", [atlas.width as f32, atlas.height as f32]),
        ];
        uniforms.extend(
            curve_names
                .into_iter()
                .zip(atlas.descriptors)
                .map(|(name, value)| Uniform::new(name, value)),
        );
        uniforms.extend(
            ["row_r", "row_g", "row_b"]
                .into_iter()
                .zip(matrix)
                .map(|(name, row)| Uniform::new(name, row)),
        );
        if let Some((weights, _)) = destination {
            uniforms.push(Uniform::new("luminance", weights.map(|v| v as f32)));
        }
        let uniforms = std::array::from_fn(|index| {
            let mut uniforms = uniforms.clone();
            uniforms.push(Uniform::new(
                if destination.is_some() {
                    "output_alpha"
                } else {
                    "premultiplied"
                },
                if destination.is_some() {
                    index as f32
                } else {
                    (index % 2) as f32
                },
            ));
            if destination.is_none() {
                uniforms.push(Uniform::new("y_inverted", (index / 2) as f32));
            }
            uniforms
        });
        Ok(Self {
            key: ContextKey::of(renderer, owner)?,
            external_sampler,
            atlas: texture,
            program,
            uniforms,
            _charge: charge,
        })
    }
}
struct AtlasBinding {
    active: i32,
    binding: i32,
}
impl AtlasBinding {
    fn bind(gl: &ffi::Gles2, atlas: &GlesTexture) -> Self {
        let mut saved = Self {
            active: 0,
            binding: 0,
        };
        unsafe {
            gl.GetIntegerv(ffi::ACTIVE_TEXTURE, &mut saved.active);
            gl.ActiveTexture(ffi::TEXTURE1);
            gl.GetIntegerv(ffi::TEXTURE_BINDING_2D, &mut saved.binding);
            gl.BindTexture(ffi::TEXTURE_2D, atlas.tex_id());
        }
        saved
    }
    fn restore(self, gl: &ffi::Gles2) {
        unsafe {
            gl.ActiveTexture(ffi::TEXTURE1);
            gl.BindTexture(ffi::TEXTURE_2D, self.binding as u32);
            gl.ActiveTexture(self.active as u32);
        }
    }
}
struct UploadBinding {
    active: i32,
    current: i32,
    zero: i32,
    external_zero: Option<i32>,
}
impl UploadBinding {
    fn save(gl: &ffi::Gles2) -> Self {
        Self::save_source(gl, false)
    }
    fn save_source(gl: &ffi::Gles2, external: bool) -> Self {
        let mut s = Self {
            active: 0,
            current: 0,
            zero: 0,
            external_zero: external.then_some(0),
        };
        unsafe {
            gl.GetIntegerv(ffi::ACTIVE_TEXTURE, &mut s.active);
            gl.GetIntegerv(ffi::TEXTURE_BINDING_2D, &mut s.current);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.GetIntegerv(ffi::TEXTURE_BINDING_2D, &mut s.zero);
            if let Some(binding) = &mut s.external_zero {
                gl.GetIntegerv(ffi::TEXTURE_BINDING_EXTERNAL_OES, binding);
            }
            gl.ActiveTexture(s.active as u32);
        }
        s
    }
    fn restore(self, gl: &ffi::Gles2) {
        unsafe {
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.BindTexture(ffi::TEXTURE_2D, self.zero as u32);
            if let Some(binding) = self.external_zero {
                gl.BindTexture(ffi::TEXTURE_EXTERNAL_OES, binding as u32);
            }
            gl.ActiveTexture(self.active as u32);
            gl.BindTexture(ffi::TEXTURE_2D, self.current as u32);
        }
    }
}

#[cfg(test)]
#[path = "color_encoding_tests.rs"]
mod tests;
