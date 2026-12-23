//! Built-in effect WGSL shaders compile to SPIR-V (Tier 2), GLSL ES 3.00 (Tier 1), and a CPU
//! mirror (Tier 0). Effects read textures via four manual texel fetches (bilinear), never a GPU
//! sampler, so all tiers match within rounding.

use std::time::Instant;

use anyhow::Context;
use bytemuck::{Pod, Zeroable};
use seeddesk_scene::{
    EvaluatedNode, FrameEvalContext, MaterialInput, NodeKind, RectF, ResourceId, ShaderId,
    SurfaceEffectPass, SurfaceId, Transform3D,
};
use sha2::{Digest, Sha256};

use crate::quality::AccessibilityOverrides;
use crate::wgsl::{
    validate_and_compile_with_policy, CompiledShader, DiskShaderCache, ShaderPolicy,
};

pub mod deform;
pub mod particles;

/// The bit of a built-in effect's [`ShaderId`] that holds its clock at
/// zero: set by a builder for a pass that does not move, so
/// what it draws never depends on the time of the frame that draws it.
pub const STILL_CLOCK_BIT: u64 = 1 << 63;

/// Reserved top flag bits cleared from built-in effect hashes so remaining
/// effect shader IDs stay stable alongside [`STILL_CLOCK_BIT`].
const FLAG_BITS: u64 = STILL_CLOCK_BIT | (1 << 62);

/// The family a built-in effect belongs to, which decides how a pass of it
/// is drawn and what the accessibility overrides do to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EffectFamily {
    Particles,
    /// Draws one window's surface bent through a lattice.
    Deform,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BuiltinEffect {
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
    pub const ALL: [Self; 2] = [Self::Particles, Self::Deform];

    pub const fn name(self) -> &'static str {
        match self {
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
            Self::Particles => EffectFamily::Particles,
            Self::Deform => EffectFamily::Deform,
        }
    }

    pub fn wgsl(self) -> String {
        let body = match self.family() {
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

    pub const fn reads_surface(self) -> bool {
        matches!(self.family(), EffectFamily::Deform)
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

/// Applies quality budget and accessibility overrides to a built-in pass.
pub(crate) fn budgeted_gate(
    effect: BuiltinEffect,
    overrides: AccessibilityOverrides,
    materials: bool,
) -> Gate {
    if materials {
        gate(effect, overrides)
    } else if effect.family() == EffectFamily::Deform {
        Gate::Plain
    } else {
        Gate::Skip
    }
}

/// Applies accessibility overrides over theme settings: drops particle passes on
/// screen-effects-off, high-contrast, or reduce-motion, and degrades bends to Plain without
/// hiding the window.
pub fn gate(effect: BuiltinEffect, overrides: AccessibilityOverrides) -> Gate {
    let off = overrides.screen_effects_off || overrides.high_contrast;
    match effect.family() {
        EffectFamily::Particles => {
            if off || overrides.reduce_motion {
                Gate::Skip
            } else {
                Gate::Run
            }
        }
        EffectFamily::Deform => {
            if off || overrides.reduce_motion {
                Gate::Plain
            } else {
                Gate::Run
            }
        }
    }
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

/// Whether `kind` is a custom (non-built-in) `MaterialPass` wrapping a live client surface.
#[must_use]
pub fn is_custom_window_effect(kind: &NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::MaterialPass { inputs, .. }
            if builtin_of(kind).is_none() && surface_input(inputs).is_some()
    )
}

/// Whether `node` combines a `BuiltinEffect::Deform` lattice mesh with a custom `WindowEffect`
/// pre-pass ([`SurfaceEffectPass`]).
#[must_use]
pub fn is_combined_deform_effect(node: &EvaluatedNode) -> bool {
    node.surface_effect.is_some()
        && matches!(builtin_of(&node.kind), Some((BuiltinEffect::Deform, _)))
}

/// Returns a plain `ExternalSurface` stand-in for `node`, recovering the unbent un-margined
/// window rectangle when `node` carries a [`SurfaceEffectPass`].
#[must_use]
pub fn plain_window_stand_in_for_node(
    node: &EvaluatedNode,
    frames: &std::collections::BTreeMap<u64, RectF>,
) -> Option<NodeKind> {
    if let Some(effect) = node.surface_effect.as_deref() {
        if let NodeKind::Mesh3D { material, .. } = &node.kind {
            if matches!(builtin_of(&node.kind), Some((BuiltinEffect::Deform, _))) {
                let surface_id = deform::surface_of(material)?;
                return Some(NodeKind::ExternalSurface {
                    bounds: effect.window_bounds,
                    surface_id,
                    buffer_id: 0,
                    source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                    opacity: 1.0,
                    color_description_id: None,
                });
            }
        }
    }
    plain_window_stand_in(&node.kind, frames)
}

/// Degrades a combined `Deform` + `WindowEffect` node into a standalone unbent `MaterialPass`,
/// returning `(pass_kind, world_transform, surface_id, local_window_frame)` so the shader keeps
/// its exact `mp.window_size` and scaled margins when `Deform` is suppressed or unready.
#[must_use]
pub fn window_effect_only_stand_in(
    kind: &NodeKind,
    effect: &SurfaceEffectPass,
    world_transform: Transform3D,
) -> Option<(NodeKind, Transform3D, SurfaceId, RectF)> {
    let NodeKind::Mesh3D { material, .. } = kind else {
        return None;
    };
    let surface_id = deform::surface_of(material)?;
    let wb = effect.window_bounds;
    let [uw, uh] = effect.unscaled_size;
    let (local_frame, new_world) = if (uw - wb.width).abs() > 1e-3 || (uh - wb.height).abs() > 1e-3
    {
        let scale = Transform3D::translation(wb.x, wb.y, 0.0).then(Transform3D::scale(
            wb.width / uw,
            wb.height / uh,
            1.0,
        ));
        (RectF::new(0.0, 0.0, uw, uh), world_transform.then(scale))
    } else {
        (wb, world_transform)
    };
    let pass = window_effect_node(
        effect.shader_id,
        local_frame,
        effect.margin,
        surface_id,
        effect.uniforms,
        effect.reads_backdrop,
        effect.quality_cost,
    );
    Some((pass, new_world, surface_id, local_frame))
}

/// Returns an ExternalSurface fallback when a window effect/deform pipeline is not yet compiled,
/// missing, or suppressed so a window can never vanish (a bend uses its unbent lattice frame; a
/// custom window effect recovers its un-margined window frame). Returns None for decorative
/// passes, which are omitted.
///
/// `frames` holds each wrapped window's frame ([`FrameEvalContext::transition_frames`]).
pub fn plain_window_stand_in(
    kind: &NodeKind,
    frames: &std::collections::BTreeMap<u64, RectF>,
) -> Option<NodeKind> {
    let (frame, surface_id) = match (builtin_of(kind), kind) {
        (
            Some((effect, _)),
            NodeKind::Mesh3D {
                vertices, material, ..
            },
        ) if effect.family() == EffectFamily::Deform => {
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
                RectF::new(low[0], low[1], high[0] - low[0], high[1] - low[1]),
                surface_id,
            )
        }
        (None, NodeKind::MaterialPass { bounds, inputs, .. }) => {
            let surface = surface_input(inputs)?;
            (window_frame(frames, Some(surface), *bounds), surface)
        }
        _ => return None,
    };
    Some(NodeKind::ExternalSurface {
        bounds: frame,
        surface_id,
        buffer_id: 0,
        source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
        opacity: 1.0,
        color_description_id: None,
    })
}

/// Intersects world-space `clip` with the world-space morph-cropped rectangle of `frame`
/// (node-local un-margined window bounds) when `morph_reach` crops `surface` on either axis
/// (`rx < 1.0 || ry < 1.0`). Used whenever a margined morph `MaterialPass` or combined
/// `Deform`+`WindowEffect` degrades to a representation that does not run the WGSL shader
/// (`ExternalSurface` or `Deform` alone), so an expanded margin clip never leaks uncropped window
/// pixels past the morph front without squashing the window texture.
#[must_use]
pub fn morph_stand_in_clip(
    clip: Option<RectF>,
    frame: RectF,
    world_transform: Transform3D,
    surface: SurfaceId,
    morph_reach: &std::collections::BTreeMap<u64, [f32; 2]>,
) -> Option<RectF> {
    let Some(reach) = morph_reach
        .get(&surface.0)
        .copied()
        .filter(|r| r.iter().all(|v| v.is_finite()))
    else {
        return clip;
    };
    let rx = reach[0].clamp(0.0, 1.0);
    let ry = reach[1].clamp(0.0, 1.0);
    if rx >= 1.0 && ry >= 1.0 {
        return clip;
    }
    if rx <= 0.0 || ry <= 0.0 || frame.width <= 0.0 || frame.height <= 0.0 {
        return Some(RectF::EMPTY);
    }
    let local_crop = RectF::new(frame.x, frame.y, frame.width * rx, frame.height * ry);
    let world_crop = world_transform.transform_rect_aabb(local_crop);
    Some(match clip {
        Some(existing) => existing.intersect(world_crop).unwrap_or(RectF::EMPTY),
        None => world_crop,
    })
}

/// Maximum logical-pixel pass margin around a window effect's inner frame.
pub const WINDOW_MARGIN_MAX: f32 = 256.0;

/// The frame of the window a pass of `bounds` wraps: what `frames` holds for `surface` while it
/// lies within `bounds`, else the whole pass.
#[must_use]
pub fn window_frame(
    frames: &std::collections::BTreeMap<u64, RectF>,
    surface: Option<SurfaceId>,
    bounds: RectF,
) -> RectF {
    // An edge worked out by adding a margin and taking it off again may round past the pass.
    const SLACK: f32 = 0.01;
    surface
        .and_then(|surface| frames.get(&surface.0).copied())
        .filter(|frame| {
            frame.width > 0.0
                && frame.height > 0.0
                && frame.x >= bounds.x - SLACK
                && frame.y >= bounds.y - SLACK
                && frame.right() <= bounds.right() + SLACK
                && frame.bottom() <= bounds.bottom() + SLACK
        })
        .unwrap_or(bounds)
}

/// Builds the [`NodeKind::MaterialPass`] drawing the live client `surface`, which stands at
/// `frame`, through the registered window shader `shader_id`, reaching past it by `margin`
/// (`[left, top, right, bottom]` logical pixels). The pass finds `frame` again in
/// [`FrameEvalContext::transition_frames`], where the caller puts it for `surface`.
///
/// The shader reads, beside its own sixteen `mp.params`:
/// - `mp.window_rect`: the window's frame inside the pass, in `uv`.
/// - `mp.window_size.xy`: that frame in logical pixels.
/// - `mp.window_size.zw`: live visible morph reach `[rx, ry]` in `0.0..=1.0` (`[1.0, 1.0]` outside morphs).
/// - `mp.time.x` / `mp.time.y`: the effect's clock in seconds and its progress from 0 to 1.
/// - `input0`: the window, and with `reads_backdrop` `input1`: what stands behind it.
#[must_use]
pub fn window_effect_node(
    shader_id: ShaderId,
    frame: RectF,
    margin: [f32; 4],
    surface: SurfaceId,
    uniforms: [f32; 16],
    reads_backdrop: bool,
    quality_cost: u16,
) -> NodeKind {
    let [left, top, right, bottom] = margin.map(|side| {
        if side.is_finite() {
            side.clamp(0.0, WINDOW_MARGIN_MAX)
        } else {
            0.0
        }
    });
    let mut inputs = vec![MaterialInput::Surface(surface)];
    if reads_backdrop {
        inputs.push(MaterialInput::Backdrop);
    }
    NodeKind::MaterialPass {
        bounds: RectF::new(
            frame.x - left,
            frame.y - top,
            (frame.width + left + right).max(0.0),
            (frame.height + top + bottom).max(0.0),
        ),
        shader_id,
        uniforms,
        inputs,
        ping_pong_id: None,
        quality_cost,
    }
}

pub fn surface_input(inputs: &[MaterialInput]) -> Option<SurfaceId> {
    inputs.iter().find_map(|input| match input {
        MaterialInput::Surface(id) => Some(*id),
        _ => None,
    })
}

pub fn resource_input(inputs: &[MaterialInput]) -> Option<ResourceId> {
    inputs.iter().find_map(|input| match input {
        MaterialInput::Resource(id) => Some(*id),
        _ => None,
    })
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameInputs {
    pub seconds: f32,
    /// Window transition progress, by window surface number.
    pub progress: std::collections::BTreeMap<u64, f32>,
    /// Optional per-surface effect-local clock in seconds (`WindowEffect::time_ms / 1000.0`).
    pub surface_seconds: std::collections::BTreeMap<u64, f32>,
    /// Per surface, its window's frame inside the effect pass that wraps it
    /// ([`FrameEvalContext::transition_frames`]).
    pub frames: std::collections::BTreeMap<u64, RectF>,
    /// Per morphing surface, its live visible morph reach `[rx, ry]` in `0.0..=1.0`
    /// ([`FrameEvalContext::transition_morph_reach`]).
    pub morph_reach: std::collections::BTreeMap<u64, [f32; 2]>,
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
        let surface_seconds = if reduce_motion {
            std::collections::BTreeMap::new()
        } else {
            ctx.map(|ctx| ctx.transition_time_seconds.clone())
                .unwrap_or_default()
        };
        Self {
            seconds,
            progress: ctx
                .map(|ctx| ctx.transition_progress.clone())
                .unwrap_or_default(),
            surface_seconds,
            frames: ctx
                .map(|ctx| ctx.transition_frames.clone())
                .unwrap_or_default(),
            morph_reach: ctx
                .map(|ctx| ctx.transition_morph_reach.clone())
                .unwrap_or_default(),
        }
    }

    /// The frame of the window an effect pass of `bounds` wraps ([`window_frame`]).
    pub fn window_frame(&self, surface: Option<SurfaceId>, bounds: RectF) -> RectF {
        window_frame(&self.frames, surface, bounds)
    }

    /// Live visible morph reach `[rx, ry]` in `0.0..=1.0` for `surface` (`[1.0, 1.0]` outside
    /// morphs, exposed to custom `WindowEffect` shaders in `mp.window_size.zw`).
    #[must_use]
    pub fn morph_reach_of(&self, surface: Option<SurfaceId>) -> [f32; 2] {
        surface
            .and_then(|surface| self.morph_reach.get(&surface.0).copied())
            .filter(|reach| reach.iter().all(|v| v.is_finite()))
            .map_or([1.0, 1.0], |[rx, ry]| {
                [rx.clamp(0.0, 1.0), ry.clamp(0.0, 1.0)]
            })
    }

    pub fn clock(&self, still: bool) -> f32 {
        if still {
            0.0
        } else {
            self.seconds
        }
    }

    /// Effect clock in seconds for a window surface: `0.0` when `still`, else the surface's
    /// explicit `transition_time_seconds` when supplied (and finite/non-negative), else `seconds`.
    pub fn window_seconds(&self, surface: Option<SurfaceId>, still: bool) -> f32 {
        if still {
            return 0.0;
        }
        if let Some(secs) = surface
            .and_then(|s| self.surface_seconds.get(&s.0).copied())
            .filter(|&s| s.is_finite() && s >= 0.0)
        {
            return secs;
        }
        self.seconds
    }

    pub fn progress_of(&self, surface: Option<SurfaceId>) -> f32 {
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

fn clipped(p: vec2<f32>) -> bool {
    return any(p < fx.clip.xy) || any(p >= fx.clip.zw);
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

pub(crate) fn mix(x: f32, y: f32, a: f32) -> f32 {
    x * (1.0 - a) + y * a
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

/// Zero-allocation RGBA8 view sampled directly on Tier 0 CPU (matching WGSL `bilinear(p, false)`).
#[derive(Clone, Copy)]
pub(crate) struct Rgba8Texels<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
}

impl Rgba8Texels<'_> {
    fn texel(&self, x: i32, y: i32) -> [f32; 4] {
        let expected_len = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|n| n.checked_mul(4));
        if self.width == 0 || self.height == 0 || expected_len != Some(self.rgba.len()) {
            return [0.0; 4];
        }
        let x = x.clamp(0, self.width as i32 - 1) as usize;
        let y = y.clamp(0, self.height as i32 - 1) as usize;
        let idx = (y * self.width as usize + x) * 4;
        [
            f32::from(self.rgba[idx]) / 255.0,
            f32::from(self.rgba[idx + 1]) / 255.0,
            f32::from(self.rgba[idx + 2]) / 255.0,
            f32::from(self.rgba[idx + 3]) / 255.0,
        ]
    }

    pub fn bilinear(&self, p: [f32; 2]) -> [f32; 4] {
        let q = [p[0] - 0.5, p[1] - 0.5];
        let low = [q[0].floor(), q[1].floor()];
        let f = [q[0] - low[0], q[1] - low[1]];
        let (x, y) = (low[0] as i32, low[1] as i32);
        let a = self.texel(x, y);
        let b = self.texel(x + 1, y);
        let c = self.texel(x, y + 1);
        let d = self.texel(x + 1, y + 1);
        let lerp = |u: [f32; 4], v: [f32; 4], t: f32| -> [f32; 4] {
            std::array::from_fn(|i| u[i] * (1.0 - t) + v[i] * t)
        };
        lerp(lerp(a, b, f[0]), lerp(c, d, f[0]), f[1])
    }
}

#[cfg(test)]
mod tests;
