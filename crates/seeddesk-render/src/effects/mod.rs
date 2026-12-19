//! GLSL ES 1.00 templates in seeddesk_appearance are the spec; WGSL compiles to SPIR-V (Tier 2),
//! GLSL ES 3.00 (Tier 1), and a CPU mirror (Tier 0). Effects read textures via four manual texel
//! fetches (bilinear), never a GPU sampler, so all tiers match within rounding.

use std::time::Instant;

use anyhow::Context;
use bytemuck::{Pod, Zeroable};
use seeddesk_scene::{FrameEvalContext, MaterialInput, NodeKind, ShaderId};
use sha2::{Digest, Sha256};

use crate::quality::AccessibilityOverrides;
use crate::wgsl::{
    validate_and_compile_with_policy, CompiledShader, DiskShaderCache, ShaderPolicy,
};

pub mod background;
pub mod deform;
pub mod particles;
pub mod screen;
pub mod window;

/// The bit of a built-in effect's [`ShaderId`] that holds its clock at
/// zero: set by a builder for a layer or background that does not move, so
/// what it draws never depends on the time of the frame that draws it.
pub const STILL_CLOCK_BIT: u64 = 1 << 63;

/// Living-background ShaderId bit used solely by the readability checker to draw only the ground
/// without thin specks (stars, grid lines, fibres, rain streaks) under desktop labels.
pub const GROUND_ONLY_BIT: u64 = 1 << 62;

const FLAG_BITS: u64 = STILL_CLOCK_BIT | GROUND_ONLY_BIT;

/// The family a built-in effect belongs to, which decides how a pass of it
/// is drawn and what the accessibility overrides do to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EffectFamily {
    Screen,
    Background,
    Window,
    Particles,
    /// Draws one window's surface bent through a lattice.
    Deform,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BuiltinEffect {
    Scanlines,
    Vignette,
    Grain,
    Aberration,
    Crt,
    Sweep,
    Cathedral,
    Starfield,
    DeskLight,
    Lava,
    Lagoon,
    Kintsugi,
    Vitrail,
    Burn,
    Wipe,
    Hologram,
    Slices,
    Glitch,
    Materialise,
    Fold,
    Prism,
    Particles,
    Deform,
}

/// FNV-1a over `name`, with both flag bits clear.
const fn name_hash(name: &str) -> u64 {
    let bytes = name.as_bytes();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut index = 0;
    while index < bytes.len() {
        hash ^= bytes[index] as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        index += 1;
    }
    hash & !FLAG_BITS
}

impl BuiltinEffect {
    pub const ALL: [Self; 23] = [
        Self::Scanlines,
        Self::Vignette,
        Self::Grain,
        Self::Aberration,
        Self::Crt,
        Self::Sweep,
        Self::Cathedral,
        Self::Starfield,
        Self::DeskLight,
        Self::Lava,
        Self::Lagoon,
        Self::Kintsugi,
        Self::Vitrail,
        Self::Burn,
        Self::Wipe,
        Self::Hologram,
        Self::Slices,
        Self::Glitch,
        Self::Materialise,
        Self::Fold,
        Self::Prism,
        Self::Particles,
        Self::Deform,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Scanlines => "seeddesk:screen/scanlines",
            Self::Vignette => "seeddesk:screen/vignette",
            Self::Grain => "seeddesk:screen/grain",
            Self::Aberration => "seeddesk:screen/aberration",
            Self::Crt => "seeddesk:screen/crt",
            Self::Sweep => "seeddesk:screen/sweep",
            Self::Cathedral => "seeddesk:screen/cathedral",
            Self::Starfield => "seeddesk:background/starfield",
            Self::DeskLight => "seeddesk:background/desk_light",
            Self::Lava => "seeddesk:background/lava",
            Self::Lagoon => "seeddesk:background/lagoon",
            Self::Kintsugi => "seeddesk:background/kintsugi",
            Self::Vitrail => "seeddesk:background/vitrail",
            Self::Burn => "seeddesk:window/burn",
            Self::Wipe => "seeddesk:window/wipe",
            Self::Hologram => "seeddesk:window/hologram",
            Self::Slices => "seeddesk:window/slices",
            Self::Glitch => "seeddesk:window/glitch",
            Self::Materialise => "seeddesk:window/materialise",
            Self::Fold => "seeddesk:window/fold",
            Self::Prism => "seeddesk:window/prism",
            Self::Particles => "seeddesk:particles",
            Self::Deform => "seeddesk:window/deform",
        }
    }

    pub fn library_name(self) -> &'static str {
        self.name()
            .rsplit_once('/')
            .map_or("particles", |(_, short)| short)
    }

    pub const fn shader_id(self) -> ShaderId {
        ShaderId(name_hash(self.name()))
    }

    pub const fn still_shader_id(self) -> ShaderId {
        ShaderId(name_hash(self.name()) | STILL_CLOCK_BIT)
    }

    pub const fn ground_shader_id(self, still: bool) -> ShaderId {
        let id = name_hash(self.name()) | GROUND_ONLY_BIT;
        ShaderId(if still { id | STILL_CLOCK_BIT } else { id })
    }

    pub fn from_shader_id(id: ShaderId) -> Option<(Self, bool)> {
        let still = id.0 & STILL_CLOCK_BIT != 0;
        let named = id.0 & !FLAG_BITS;
        Self::ALL
            .into_iter()
            .find(|effect| effect.shader_id().0 == named)
            .map(|effect| (effect, still))
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|effect| effect.name() == name)
    }

    pub const fn family(self) -> EffectFamily {
        match self {
            Self::Scanlines
            | Self::Vignette
            | Self::Grain
            | Self::Aberration
            | Self::Crt
            | Self::Sweep
            | Self::Cathedral => EffectFamily::Screen,
            Self::Starfield
            | Self::DeskLight
            | Self::Lava
            | Self::Lagoon
            | Self::Kintsugi
            | Self::Vitrail => EffectFamily::Background,
            Self::Burn
            | Self::Wipe
            | Self::Hologram
            | Self::Slices
            | Self::Glitch
            | Self::Materialise
            | Self::Fold
            | Self::Prism => EffectFamily::Window,
            Self::Particles => EffectFamily::Particles,
            Self::Deform => EffectFamily::Deform,
        }
    }

    /// Whether a screen layer of it is left out under Reduce motion rather
    /// than held at time zero: one whose whole point is moving.
    pub const fn moving_only(self) -> bool {
        matches!(self, Self::Sweep)
    }

    pub fn wgsl(self) -> String {
        let body = match self.family() {
            EffectFamily::Screen => screen::wgsl(self),
            EffectFamily::Background => background::wgsl(self),
            EffectFamily::Window => window::wgsl(self),
            EffectFamily::Particles => particles::WGSL.to_owned(),
            EffectFamily::Deform => return format!("{SHARED_WGSL}{}", deform::WGSL),
        };
        format!("{SHARED_WGSL}{QUAD_VERTEX_WGSL}{body}")
    }

    pub const fn vertex_entry(self) -> &'static str {
        match self {
            Self::Deform => "vs_deform",
            _ => "vs_effect",
        }
    }

    pub const fn fragment_entry(self) -> &'static str {
        match self {
            Self::Deform => "fs_deform",
            _ => "fs_effect",
        }
    }

    /// Whether its pass replaces what is under it, as a screen effect does,
    /// rather than being composited over it.
    pub const fn replaces(self) -> bool {
        matches!(self.family(), EffectFamily::Screen)
    }

    pub const fn reads_backdrop(self) -> bool {
        matches!(self.family(), EffectFamily::Screen)
    }

    /// Whether a screen layer of it reads the screen elsewhere than the
    /// point it draws, as a colour fringe or a curved glass does.
    pub const fn reads_backdrop_elsewhere(self) -> bool {
        matches!(self, Self::Aberration | Self::Crt)
    }

    pub const fn reads_surface(self) -> bool {
        matches!(self.family(), EffectFamily::Window | EffectFamily::Deform)
    }
}

/// What the accessibility overrides make of one pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    Run,
    /// Not drawn at all: what is under it shows unchanged.
    Skip,
    /// The window drawn as it is, without the effect or bend.
    Plain,
}

/// A protected output cuts off material passes, including all custom
/// shaders. Only an independently verified built-in wallpaper can remain.
pub(crate) fn budgeted_gate(
    effect: BuiltinEffect,
    overrides: AccessibilityOverrides,
    materials: bool,
) -> Gate {
    // A cheaper frame can shed optional passes, but the base wallpaper
    // must match the broker's background even at the bottom of the ladder.
    // gate still enforces contrast, effects off and protected surfaces.
    if materials || effect.family() == EffectFamily::Background {
        gate(effect, overrides)
    } else if effect.family() == EffectFamily::Window {
        Gate::Plain
    } else {
        Gate::Skip
    }
}

/// Applies accessibility overrides over theme settings: disables screen/background passes on
/// screen-effects-off or high-contrast, drops moving-only/particle passes on reduce-motion, and
/// degrades window effects/bends to Plain without hiding the window.
pub fn gate(effect: BuiltinEffect, overrides: AccessibilityOverrides) -> Gate {
    let off = overrides.screen_effects_off || overrides.high_contrast;
    match effect.family() {
        EffectFamily::Screen => {
            if off || (overrides.reduce_motion && effect.moving_only()) {
                Gate::Skip
            } else {
                Gate::Run
            }
        }
        EffectFamily::Background => {
            if overrides.high_contrast
                || (overrides.screen_effects_off && !overrides.protected_wallpaper)
            {
                Gate::Skip
            } else {
                Gate::Run
            }
        }
        EffectFamily::Particles => {
            if off || overrides.reduce_motion {
                Gate::Skip
            } else {
                Gate::Run
            }
        }
        EffectFamily::Window => {
            if off || overrides.reduce_motion {
                Gate::Plain
            } else {
                Gate::Run
            }
        }
        EffectFamily::Deform => {
            if overrides.reduce_motion {
                Gate::Plain
            } else {
                Gate::Run
            }
        }
    }
}

pub const fn ground_only(id: ShaderId) -> bool {
    id.0 & GROUND_ONLY_BIT != 0
}

pub fn builtin_of(kind: &NodeKind) -> Option<(BuiltinEffect, bool)> {
    match kind {
        NodeKind::MaterialPass { shader_id, .. } => BuiltinEffect::from_shader_id(*shader_id)
            .filter(|(effect, _)| effect.family() != EffectFamily::Deform),
        NodeKind::Mesh3D { material, .. } => material
            .shader_id
            .and_then(BuiltinEffect::from_shader_id)
            .filter(|(effect, _)| effect.family() == EffectFamily::Deform),
        _ => None,
    }
}

/// Returns an ExternalSurface fallback when a window effect/deform pipeline is not yet compiled so
/// a missing pipeline never hides a window (a bend uses its unbent lattice frame). Returns None for
/// decorative passes, which are omitted.
pub fn plain_window_stand_in(kind: &NodeKind) -> Option<NodeKind> {
    let (effect, _) = builtin_of(kind)?;
    let (frame, surface_id) = match (effect.family(), kind) {
        (
            EffectFamily::Window,
            NodeKind::MaterialPass {
                bounds,
                uniforms,
                inputs,
                ..
            },
        ) => (
            window::frame_of(effect, *bounds, uniforms),
            surface_input(inputs)?,
        ),
        (
            EffectFamily::Deform,
            NodeKind::Mesh3D {
                vertices, material, ..
            },
        ) => {
            let surface_id = deform::surface_of(material)?;
            let mut low = [f32::INFINITY; 2];
            let mut high = [f32::NEG_INFINITY; 2];
            for vertex in vertices {
                for axis in 0..2 {
                    low[axis] = low[axis].min(vertex.normal[axis]);
                    high[axis] = high[axis].max(vertex.normal[axis]);
                }
            }
            if !(low[0] < high[0] && low[1] < high[1]) {
                return None;
            }
            (
                seeddesk_scene::RectF::new(low[0], low[1], high[0] - low[0], high[1] - low[1]),
                surface_id,
            )
        }
        _ => return None,
    };
    Some(NodeKind::ExternalSurface {
        bounds: frame,
        surface_id,
        buffer_id: 0,
        source_rect: seeddesk_scene::RectF::new(0.0, 0.0, 0.0, 0.0),
        opacity: 1.0,
        color_description_id: None,
    })
}

pub fn surface_input(inputs: &[MaterialInput]) -> Option<seeddesk_scene::SurfaceId> {
    inputs.iter().find_map(|input| match input {
        MaterialInput::Surface(id) => Some(*id),
        _ => None,
    })
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameInputs {
    pub seconds: f32,
    /// Window transition progress, by window surface number.
    pub progress: std::collections::BTreeMap<u64, f32>,
}

impl FrameInputs {
    /// Builds FrameInputs for present_time_ns (clock zeroed under reduce_motion). Uses monotonic
    /// time wrapped at 1 hour (shader_clock_seconds) to keep 0.25 ms f32 precision regardless of
    /// uptime, avoiding 7.8 ms steps after a day.
    pub fn of(present_time_ns: u64, ctx: Option<&FrameEvalContext>, reduce_motion: bool) -> Self {
        let seconds = if reduce_motion {
            0.0
        } else {
            seeddesk_scene::shader_clock_seconds(present_time_ns)
        };
        Self {
            seconds,
            progress: ctx
                .map(|ctx| ctx.transition_progress.clone())
                .unwrap_or_default(),
        }
    }

    pub fn clock(&self, still: bool) -> f32 {
        if still {
            0.0
        } else {
            self.seconds
        }
    }

    pub fn progress_of(&self, surface: Option<seeddesk_scene::SurfaceId>) -> f32 {
        surface
            .and_then(|surface| self.progress.get(&surface.0).copied())
            .unwrap_or(1.0)
            .clamp(0.0, 1.0)
    }
}

/// std140-compatible uniform block at group 0, binding 0.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct EffectUniforms {
    pub params: [[f32; 4]; 4],
    /// The target's width and height, whether rows run bottom up (GLES),
    /// and whether it holds premultiplied linear light.
    pub target: [f32; 4],
    /// The rectangle drawn: left, top, right and bottom, in target pixels.
    pub quad: [f32; 4],
    /// Effect frame in target pixels: left, top, width, height.
    pub rect: [f32; 4],
    /// The clip: left, top, right and bottom, in target pixels.
    pub clip: [f32; 4],
    /// Seconds on the clock, a window's progress, the pass's opacity, and
    /// 1 when a window is drawn plain.
    pub clock: [f32; 4],
    /// The source texture's width and height, and where its top left stands
    /// in target pixels.
    pub source: [f32; 4],
    /// x: 1 if source is encoded sRGB; y: 1 if ground-only; z: alpha (0 straight, 1 premul, 2
    /// opaque).
    pub flags: [f32; 4],
}

impl EffectUniforms {
    pub fn flat_params(&self) -> [f32; 16] {
        let mut flat = [0.0; 16];
        for (row, values) in self.params.iter().enumerate() {
            flat[row * 4..row * 4 + 4].copy_from_slice(values);
        }
        flat
    }

    pub fn set_params(&mut self, flat: [f32; 16]) {
        for (row, values) in self.params.iter_mut().enumerate() {
            values.copy_from_slice(&flat[row * 4..row * 4 + 4]);
        }
    }
}

const SHARED_WGSL: &str = r#"
struct Effect {
    params: array<vec4<f32>, 4>,
    target_size: vec4<f32>,
    quad: vec4<f32>,
    rect: vec4<f32>,
    clip: vec4<f32>,
    clock: vec4<f32>,
    source: vec4<f32>,
    flags: vec4<f32>,
}

@group(0) @binding(0) var<uniform> fx: Effect;
@group(1) @binding(0) var source_tex: texture_2d<f32>;

fn srgb_to_linear(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let hi = max((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-10));
    return select(pow(hi, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

fn linear_to_srgb(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let hi = max(c, vec3<f32>(1e-10));
    return select(1.055 * pow(hi, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055), c * 12.92, c <= vec3<f32>(0.0031308));
}

fn is_linear() -> bool {
    return fx.target_size.w > 0.5;
}

// A texel of the source as straight encoded sRGB, nothing outside it read:
// coordinates clamp to its edge.
fn source_texel(c: vec2<i32>) -> vec4<f32> {
    let size = max(vec2<i32>(fx.source.xy), vec2<i32>(1));
    let raw = textureLoad(source_tex, clamp(c, vec2<i32>(0), size - vec2<i32>(1)), 0);
    if is_linear() && fx.flags.x < 0.5 {
        if raw.a <= 0.0 {
            return vec4<f32>(0.0);
        }
        return vec4<f32>(linear_to_srgb(raw.rgb / raw.a), raw.a);
    }
    if fx.flags.z > 1.5 {
        return vec4<f32>(raw.rgb, 1.0);
    }
    if fx.flags.z > 0.5 {
        if raw.a <= 0.0 {
            return vec4<f32>(0.0);
        }
        return vec4<f32>(raw.rgb / raw.a, raw.a);
    }
    return raw;
}

fn premul(c: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(c.rgb * c.a, c.a);
}

// The source at texel position `p` (texel centres at whole numbers plus a
// half), mixed bilinearly from four exact fetches, straight or premultiplied.
fn bilinear(p: vec2<f32>, premultiplied: bool) -> vec4<f32> {
    let q = p - vec2<f32>(0.5);
    let low = floor(q);
    let f = q - low;
    let i = vec2<i32>(low);
    var a = source_texel(i);
    var b = source_texel(i + vec2<i32>(1, 0));
    var c = source_texel(i + vec2<i32>(0, 1));
    var d = source_texel(i + vec2<i32>(1, 1));
    if premultiplied {
        a = premul(a);
        b = premul(b);
        c = premul(c);
        d = premul(d);
    }
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}

// What a pass composites, premultiplied, for a premultiplied encoded colour:
// itself on an encoded target, where light brighter than its opacity adds
// as the broker's premultiplied blending adds it, and in linear light on a
// linear one.
fn written_premul(c: vec4<f32>) -> vec4<f32> {
    let k = clamp(c, vec4<f32>(0.0), vec4<f32>(1.0));
    if !is_linear() {
        return k;
    }
    if k.a <= 0.0 {
        return vec4<f32>(0.0);
    }
    let straight = clamp(k.rgb / k.a, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(srgb_to_linear(straight) * k.a, k.a);
}

fn written_straight(c: vec4<f32>) -> vec4<f32> {
    let k = clamp(c, vec4<f32>(0.0), vec4<f32>(1.0));
    if is_linear() {
        return vec4<f32>(srgb_to_linear(k.rgb) * k.a, k.a);
    }
    return k;
}

fn clipped(p: vec2<f32>) -> bool {
    return any(p < fx.clip.xy) || any(p >= fx.clip.zw);
}

fn sd_mod(x: f32, y: f32) -> f32 {
    return x - y * floor((x + 0.5) / y);
}

fn glsl_mod(x: f32, y: f32) -> f32 {
    return x - y * floor(x / y);
}

fn sstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn stepf(edge: f32, x: f32) -> f32 {
    return select(1.0, 0.0, x < edge);
}
"#;

const QUAD_VERTEX_WGSL: &str = r#"
struct EffectOut {
    @builtin(position) position: vec4<f32>,
}

@vertex
fn vs_effect(@builtin(vertex_index) index: u32) -> EffectOut {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let point = mix(fx.quad.xy, fx.quad.zw, corners[index]);
    let ndc_x = point.x / max(fx.target_size.x, 1.0) * 2.0 - 1.0;
    let y_norm = point.y / max(fx.target_size.y, 1.0) * 2.0;
    let ndc_y = select(1.0 - y_norm, y_norm - 1.0, fx.target_size.z > 0.5);
    return EffectOut(vec4<f32>(ndc_x, ndc_y, 0.0, 1.0));
}
"#;

fn storage_key(source: &str, policy: &ShaderPolicy) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"seeddesk-builtin-effect-v1");
    hasher.update(source.as_bytes());
    hasher.update(policy.fingerprint().as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `effect` validated under [`ShaderPolicy::built_in`] and translated for
/// every tier, from `cache` when it holds it and into it when it does not.
pub fn compile(
    effect: BuiltinEffect,
    cache: Option<&DiskShaderCache>,
) -> anyhow::Result<CompiledShader> {
    let policy = ShaderPolicy::built_in();
    let source = effect.wgsl();
    let key = storage_key(&source, &policy);
    if let Some(entry) = cache.and_then(|cache| cache.get_by_storage_key(&key)) {
        return Ok(entry.shader);
    }
    // Measurement-only compilation telemetry for the disk cache.
    #[allow(clippy::disallowed_methods)]
    let started = Instant::now();
    let compiled = validate_and_compile_with_policy(&source, &policy)
        .with_context(|| format!("failed to compile the built-in effect `{}`", effect.name()));
    #[allow(clippy::disallowed_methods)]
    let elapsed_us = started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
    if let Some(cache) = cache {
        match &compiled {
            Ok(shader) => {
                cache.record_compilation(elapsed_us);
                let _ = cache.put_by_storage_key(&key, shader, None);
            }
            Err(_) => cache.record_failure(elapsed_us),
        }
    }
    compiled
}

// The arithmetic of the appearance templates, in single precision as the
// GPU does it, for the CPU mirrors.

pub(crate) fn sstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(crate) fn fract(x: f32) -> f32 {
    x - x.floor()
}

pub(crate) fn sd_mod(x: f32, y: f32) -> f32 {
    x - y * ((x + 0.5) / y).floor()
}

pub(crate) fn glsl_mod(x: f32, y: f32) -> f32 {
    x - y * (x / y).floor()
}

pub(crate) fn mix(x: f32, y: f32, a: f32) -> f32 {
    x * (1.0 - a) + y * a
}

pub(crate) fn mix3(x: [f32; 3], y: [f32; 3], a: f32) -> [f32; 3] {
    [0, 1, 2].map(|i| mix(x[i], y[i], a))
}

pub(crate) fn stepf(edge: f32, x: f32) -> f32 {
    if x < edge {
        0.0
    } else {
        1.0
    }
}

/// A source the CPU mirrors read: straight encoded sRGB texels, the
/// coordinates clamped to its edge.
pub(crate) struct Texels<'a> {
    pub width: u32,
    pub height: u32,
    pub texels: &'a [[f32; 4]],
}

impl Texels<'_> {
    fn texel(&self, x: i32, y: i32) -> [f32; 4] {
        if self.width == 0 || self.height == 0 {
            return [0.0; 4];
        }
        let x = x.clamp(0, self.width as i32 - 1) as usize;
        let y = y.clamp(0, self.height as i32 - 1) as usize;
        self.texels[y * self.width as usize + x]
    }

    /// The shared WGSL `bilinear`.
    pub fn bilinear(&self, p: [f32; 2], premultiplied: bool) -> [f32; 4] {
        let q = [p[0] - 0.5, p[1] - 0.5];
        let low = [q[0].floor(), q[1].floor()];
        let f = [q[0] - low[0], q[1] - low[1]];
        let (x, y) = (low[0] as i32, low[1] as i32);
        let fetch = |dx: i32, dy: i32| {
            let t = self.texel(x + dx, y + dy);
            if premultiplied {
                [t[0] * t[3], t[1] * t[3], t[2] * t[3], t[3]]
            } else {
                t
            }
        };
        let (a, b, c, d) = (fetch(0, 0), fetch(1, 0), fetch(0, 1), fetch(1, 1));
        let lerp = |u: [f32; 4], v: [f32; 4], t: f32| -> [f32; 4] {
            std::array::from_fn(|i| u[i] * (1.0 - t) + v[i] * t)
        };
        lerp(lerp(a, b, f[0]), lerp(c, d, f[0]), f[1])
    }
}

#[cfg(test)]
mod tests;
