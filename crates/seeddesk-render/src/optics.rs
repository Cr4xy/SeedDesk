//! GPU and CPU optical-bench beam tracing and rendering for [`seeddesk_scene::NodeKind::Optics`].
//!
//! A [`NodeKind::Optics`] node describes an isosceles glass prism and collimated
//! white light source bounded to one output rectangle, interacting with ordinary
//! visible window edges (`walls`, in output-local logical coordinates). Rather
//! than CPU-rasterizing and Base64-streaming hundreds of `128x128` beam tiles on
//! every window move, the desktop sends only the compact node parameters and
//! mirror rectangles (`<= 24`), while the renderer traces the Cauchy-dispersed
//! pencil of rays and draws the ribbons (Screen blend) and soft/crisp beam
//! strokes (premultiplied SrcOver) directly on the GPU (Tier 2 Vulkan, Tier 1
//! GLES 3.0) or CPU (Tier 0) into an `RGBA8` beams layer composited once onto
//! the frame target.

use std::ops::{Add, Mul, Sub};
use std::sync::Arc;

use anyhow::Context;
use bytemuck::{Pod, Zeroable};
use seeddesk_scene::{EvaluatedNode, NodeKind, RectF};
use sha2::{Digest, Sha256};

use crate::quality::AccessibilityOverrides;
use crate::wgsl::{
    validate_and_compile_with_policy, CompiledShader, DiskShaderCache, ShaderPolicy,
};

/// Maximum number of adaptively subdivided rays across the 700–400 nm spectrum.
pub const MAX_RAYS: usize = 256;
const STEPS: usize = 8;
const EPS: f64 = 1e-6;

/// Entry points for [`OPTICS_RIBBON_WGSL`].
pub const OPTICS_RIBBON_VERTEX_ENTRY: &str = "vs_optics_ribbon";
pub const OPTICS_RIBBON_FRAGMENT_ENTRY: &str = "fs_optics_ribbon";
/// Entry points for [`OPTICS_STROKE_WGSL`].
pub const OPTICS_STROKE_VERTEX_ENTRY: &str = "vs_optics_stroke";
pub const OPTICS_STROKE_FRAGMENT_ENTRY: &str = "fs_optics_stroke";

/// Uniform block shared by [`OPTICS_RIBBON_WGSL`] and [`OPTICS_STROKE_WGSL`]
/// at `@group(0) @binding(0)` (`std140`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct OpticsUniform {
    /// Target width, target height, `0.0` (naga adjusts GLES Y), unused.
    pub target_size: [f32; 4],
    /// Clip rectangle in target physical pixels: left, top, right, bottom.
    pub clip: [f32; 4],
}

/// One vertex of a spectral ribbon triangle rendered by [`OPTICS_RIBBON_WGSL`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct OpticsRibbonVertex {
    /// Target physical pixel position `[x, y, 0.0, 0.0]`.
    pub pos: [f32; 4],
    /// Premultiplied sRGB colour `[r * a, g * a, b * a, a]`, linearly interpolated.
    pub color: [f32; 4],
}

/// One oriented capsule stroke instance rendered by [`OPTICS_STROKE_WGSL`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct OpticsStrokeInstance {
    /// Segment endpoints in target physical pixels: `[ax, ay, bx, by]`.
    pub endpoints: [f32; 4],
    /// Straight sRGB colour `[r, g, b, a]` in `0.0..=1.0`.
    pub color: [f32; 4],
    /// `[radius_px, soft_flag (1.0 soft, 0.0 crisp), 0.0, 0.0]`.
    pub params: [f32; 4],
}

/// Ordered draw batch in an [`OpticsGeometry`] list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpticsDrawBatch {
    /// Triangle list slice `first..end` in [`OpticsGeometry::ribbons`] drawn with Screen blend.
    Ribbons { first: u32, end: u32 },
    /// Instanced capsule slice `first..end` in [`OpticsGeometry::strokes`] drawn with premultiplied SrcOver.
    Strokes { first: u32, end: u32 },
}

/// Compiled draw buffers for one [`NodeKind::Optics`] node at a target viewport.
#[derive(Clone, Debug, Default)]
pub struct OpticsGeometry {
    pub ribbons: Vec<OpticsRibbonVertex>,
    pub strokes: Vec<OpticsStrokeInstance>,
    pub batches: Vec<OpticsDrawBatch>,
}

impl OpticsGeometry {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.batches.is_empty()
    }
}

/// Triangle-list spectral ribbon shader outputting premultiplied sRGB for hardware
/// Screen blending (`RGB: One + OneMinusSrc`, `Alpha: One + One`).
pub const OPTICS_RIBBON_WGSL: &str = r#"
struct OpticsUniform {
    target_size: vec4<f32>,
    clip: vec4<f32>,
}

@group(0) @binding(0) var<uniform> optics: OpticsUniform;

struct RibbonIn {
    @location(0) pos: vec4<f32>,
    @location(1) color: vec4<f32>,
}

struct RibbonOut {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
}

@vertex
fn vs_optics_ribbon(input: RibbonIn) -> RibbonOut {
    let ndc_x = input.pos.x / max(optics.target_size.x, 1.0) * 2.0 - 1.0;
    let y_norm = input.pos.y / max(optics.target_size.y, 1.0) * 2.0;
    let ndc_y = select(1.0 - y_norm, y_norm - 1.0, optics.target_size.z > 0.5);
    return RibbonOut(vec4<f32>(ndc_x, ndc_y, 0.0, 1.0), input.color);
}

@fragment
fn fs_optics_ribbon(input: RibbonOut) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    if any(p < optics.clip.xy) || any(p >= optics.clip.zw) {
        discard;
    }
    return clamp(input.color, vec4<f32>(0.0), vec4<f32>(1.0));
}
"#;

/// Instanced oriented-capsule stroke shader for incoming white beams, prism
/// caustics, mirror rim highlights, and outer ray glows. Outputs premultiplied
/// sRGB for hardware `PREMULTIPLIED_ALPHA_BLENDING`.
pub const OPTICS_STROKE_WGSL: &str = r#"
struct OpticsUniform {
    target_size: vec4<f32>,
    clip: vec4<f32>,
}

@group(0) @binding(0) var<uniform> optics: OpticsUniform;

struct StrokeIn {
    @location(0) endpoints: vec4<f32>,
    @location(1) color: vec4<f32>,
    @location(2) params: vec4<f32>,
}

struct StrokeOut {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) endpoints: vec4<f32>,
    @location(1) @interpolate(flat) color: vec4<f32>,
    @location(2) @interpolate(flat) params: vec4<f32>,
}

@vertex
fn vs_optics_stroke(input: StrokeIn, @builtin(vertex_index) index: u32) -> StrokeOut {
    let a = input.endpoints.xy;
    let b = input.endpoints.zw;
    let delta = b - a;
    let seg_len = length(delta);
    let dir = select(vec2<f32>(1.0, 0.0), delta / max(seg_len, 1e-6), seg_len > 1e-6);
    let perp = vec2<f32>(-dir.y, dir.x);
    let pad = max(input.params.x, 0.0) + 1.5;

    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, -1.0),
        vec2<f32>(1.0, -1.0),
        vec2<f32>(0.0,  1.0),
        vec2<f32>(0.0,  1.0),
        vec2<f32>(1.0, -1.0),
        vec2<f32>(1.0,  1.0),
    );
    let c = corners[index];
    let along = select(-pad, seg_len + pad, c.x > 0.5);
    let point = a + dir * along + perp * (c.y * pad);
    let ndc_x = point.x / max(optics.target_size.x, 1.0) * 2.0 - 1.0;
    let y_norm = point.y / max(optics.target_size.y, 1.0) * 2.0;
    let ndc_y = select(1.0 - y_norm, y_norm - 1.0, optics.target_size.z > 0.5);
    return StrokeOut(
        vec4<f32>(ndc_x, ndc_y, 0.0, 1.0),
        input.endpoints,
        input.color,
        input.params,
    );
}

@fragment
fn fs_optics_stroke(input: StrokeOut) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    if any(p < optics.clip.xy) || any(p >= optics.clip.zw) {
        discard;
    }
    let a = input.endpoints.xy;
    let b = input.endpoints.zw;
    let ab = b - a;
    let ab_len2 = dot(ab, ab);
    let t = select(0.0, clamp(dot(p - a, ab) / max(ab_len2, 1e-12), 0.0, 1.0), ab_len2 > 1e-12);
    let d = length(p - (a + ab * t));
    let r = max(input.params.x, 1e-4);
    var cov = 0.0;
    if input.params.y > 0.5 {
        let q = max(1.0 - d / r, 0.0);
        cov = q * q;
    } else {
        cov = clamp(r + 0.5 - d, 0.0, 1.0);
    }
    if cov <= 0.0 {
        discard;
    }
    let a_out = clamp(input.color.a * cov, 0.0, 1.0);
    return vec4<f32>(input.color.rgb * a_out, a_out);
}
"#;

fn optics_cache_key(tag: &[u8], source: &str, policy: &ShaderPolicy) -> String {
    let mut hasher = Sha256::new();
    hasher.update(tag);
    hasher.update(source.as_bytes());
    hasher.update(policy.fingerprint().as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn compile_optics_shader(
    tag: &[u8],
    source: &str,
    cache: Option<&DiskShaderCache>,
) -> anyhow::Result<CompiledShader> {
    let policy = ShaderPolicy::built_in();
    let key = optics_cache_key(tag, source, &policy);
    if let Some(cache) = cache {
        if let Some(hit) = cache.get_by_storage_key(&key) {
            return Ok(hit.shader);
        }
    }
    let compiled = validate_and_compile_with_policy(source, &policy)
        .context("built-in optics shader failed validation")?;
    if let Some(cache) = cache {
        let _ = cache.put_by_storage_key(&key, &compiled, None);
    }
    Ok(compiled)
}

/// Validates and translates [`OPTICS_RIBBON_WGSL`] for Tier 2 (SPIR-V) and Tier 1 (GLSL ES 3.00).
pub fn compile_optics_ribbon(cache: Option<&DiskShaderCache>) -> anyhow::Result<CompiledShader> {
    compile_optics_shader(b"seeddesk-optics-ribbon-v1", OPTICS_RIBBON_WGSL, cache)
}

/// Validates and translates [`OPTICS_STROKE_WGSL`] for Tier 2 (SPIR-V) and Tier 1 (GLSL ES 3.00).
pub fn compile_optics_stroke(cache: Option<&DiskShaderCache>) -> anyhow::Result<CompiledShader> {
    compile_optics_shader(b"seeddesk-optics-stroke-v1", OPTICS_STROKE_WGSL, cache)
}

/// Whether accessibility overrides allow a [`NodeKind::Optics`] node to run.
#[must_use]
pub fn optics_allowed(overrides: AccessibilityOverrides) -> bool {
    !overrides.high_contrast
        && !overrides.reduce_motion
        && (!overrides.screen_effects_off || overrides.protected_wallpaper)
}

/// Compact optical bench parameters extracted from [`NodeKind::Optics`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpticsSpec {
    pub centre: [u16; 2],
    pub height: u16,
    pub apex: u8,
    pub rise: u8,
    pub red_index: u16,
    pub dispersion: u16,
    pub bounces: u8,
    pub warm: [u8; 4],
}

/// Borrowed view of an active [`NodeKind::Optics`] visible on a viewport.
#[derive(Clone, Copy, Debug)]
pub struct ActiveOptics<'a> {
    pub bounds: RectF,
    pub world_rect: RectF,
    pub clip: [f32; 4],
    pub opacity: f32,
    pub spec: OpticsSpec,
    pub walls: &'a [RectF],
}

/// Extracts an [`ActiveOptics`] view from `node` with `opacity` already
/// adjusted for any enclosing group layers.
#[must_use]
pub fn active_from_node<'a>(
    node: &'a EvaluatedNode,
    viewport: [u32; 2],
    opacity: f32,
) -> Option<ActiveOptics<'a>> {
    let NodeKind::Optics {
        bounds,
        centre,
        height,
        apex,
        rise,
        red_index,
        dispersion,
        bounces,
        warm,
        walls,
    } = &node.kind
    else {
        return None;
    };
    if bounds.is_empty() || opacity <= 0.0 {
        return None;
    }
    let vp = RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32);
    let world_rect = node.world_transform.transform_rect_aabb(*bounds);
    let vis = world_rect.intersect(vp)?;
    let clip = match node.clip {
        Some(c) => [
            c.x.max(vis.x),
            c.y.max(vis.y),
            c.right().min(vis.right()),
            c.bottom().min(vis.bottom()),
        ],
        None => [vis.x, vis.y, vis.right(), vis.bottom()],
    };
    if clip[2] <= clip[0] || clip[3] <= clip[1] {
        return None;
    }
    Some(ActiveOptics {
        bounds: *bounds,
        world_rect,
        clip,
        opacity: opacity.clamp(0.0, 1.0),
        spec: OpticsSpec {
            centre: *centre,
            height: *height,
            apex: *apex,
            rise: *rise,
            red_index: *red_index,
            dispersion: *dispersion,
            bounces: *bounces,
            warm: warm.to_rgba8(),
        },
        walls,
    })
}

/// Builds the uniform block for one [`ActiveOptics`] pass.
#[must_use]
pub fn optics_uniform(viewport: [u32; 2], active: &ActiveOptics<'_>) -> OpticsUniform {
    OpticsUniform {
        target_size: [viewport[0] as f32, viewport[1] as f32, 0.0, 0.0],
        clip: active.clip,
    }
}

/// Small per-backend cache reusing traced [`OpticsGeometry`] across frames when
/// walls and transform have not changed (e.g. cursor-only or window-content redraws).
#[derive(Clone, Debug, Default)]
pub struct OpticsCache {
    entries: Vec<(OpticsCacheKey, Arc<OpticsGeometry>)>,
}

#[derive(Clone, Debug, PartialEq)]
struct OpticsCacheKey {
    bounds: RectF,
    world_rect: RectF,
    spec: OpticsSpec,
    walls: Vec<RectF>,
}

const OPTICS_CACHE_CAPACITY: usize = 4;

impl OpticsCache {
    pub fn get_or_build(&mut self, active: &ActiveOptics<'_>) -> Arc<OpticsGeometry> {
        if let Some(pos) = self.entries.iter().position(|(key, _)| {
            key.bounds == active.bounds
                && key.world_rect == active.world_rect
                && key.spec == active.spec
                && key.walls.as_slice() == active.walls
        }) {
            return Arc::clone(&self.entries[pos].1);
        }
        let geom = Arc::new(build_geometry(active));
        if self.entries.len() >= OPTICS_CACHE_CAPACITY {
            self.entries.remove(0);
        }
        self.entries.push((
            OpticsCacheKey {
                bounds: active.bounds,
                world_rect: active.world_rect,
                spec: active.spec,
                walls: active.walls.to_vec(),
            },
            Arc::clone(&geom),
        ));
        geom
    }
}

// ---------------------------------------------------------------------------
// Exact 2D optical bench ray tracing (Cauchy dispersion, Snell's law, TIR,
// up to 3 window-edge mirror reflections, adaptive breadth-first splitting)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct V(pub f64, pub f64);

impl Add for V {
    type Output = Self;
    fn add(self, v: Self) -> Self {
        Self(self.0 + v.0, self.1 + v.1)
    }
}

impl Sub for V {
    type Output = Self;
    fn sub(self, v: Self) -> Self {
        Self(self.0 - v.0, self.1 - v.1)
    }
}

impl Mul<f64> for V {
    type Output = Self;
    fn mul(self, s: f64) -> Self {
        Self(self.0 * s, self.1 * s)
    }
}

impl V {
    #[must_use]
    pub fn dot(self, v: Self) -> f64 {
        self.0 * v.0 + self.1 * v.1
    }

    #[must_use]
    pub fn normal(self) -> Self {
        Self(-self.1, self.0)
    }

    #[must_use]
    pub fn length(self) -> f64 {
        self.dot(self).sqrt()
    }

    fn cross(self, v: Self) -> f64 {
        self.normal().dot(v)
    }

    fn reflect(self, n: Self) -> Self {
        self - n * (2.0 * self.dot(n))
    }

    /// Normal points into the next medium. A tangent component longer than a
    /// unit vector means total internal reflection.
    #[must_use]
    pub fn transmit(self, n: Self, ratio: f64) -> Option<Self> {
        let tangent = (self - n * self.dot(n)) * ratio;
        let square = 1.0 - tangent.dot(tangent);
        (square > EPS).then(|| tangent + n * square.sqrt())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    Edge(u8),
    Glass(u8),
    Mirror(usize, u8),
}

struct Hit {
    distance: f64,
    normal: V,
    face: Face,
}

impl Hit {
    fn consider(&mut self, distance: f64, normal: V, face: Face) {
        // Work in fixed face order, even at a vertex. A mirror is
        // considered before glass at the same position.
        if distance > EPS && distance < self.distance - EPS {
            *self = Self {
                distance,
                normal,
                face,
            };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Leg {
    pub start: V,
    pub end: V,
    pub face: Face,
    pub energy: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ray {
    pub wavelength: f64,
    pub legs: Vec<Leg>,
}

#[derive(Clone, Copy, Debug)]
pub struct Bench {
    pub size: V,
    pub prism: [V; 3],
    pub source: V,
    pub direction: V,
    pub spec: OpticsSpec,
}

impl Bench {
    #[must_use]
    pub fn new(size: V, spec: OpticsSpec) -> Self {
        let [x, y] = spec.centre;
        let centre = V(size.0 * f64::from(x), size.1 * f64::from(y)) * 0.001;
        let h = size.0.min(size.1) * f64::from(spec.height) * 0.001;
        let w = h * (0.5 * f64::from(spec.apex).to_radians()).tan();
        let prism = [
            centre + V(-w, h * 0.5),
            centre - V(0.0, h * 0.5),
            centre + V(w, h * 0.5),
        ];
        let target = (prism[0] + prism[1]) * 0.5;
        let angle = f64::from(spec.rise).to_radians();
        let direction = V(angle.cos(), -angle.sin());
        let source =
            target - direction * (target.0 / direction.0).min((size.1 - target.1) / -direction.1);
        Self {
            size,
            prism,
            source,
            direction,
            spec,
        }
    }

    fn nearest(&self, p: V, d: V, walls: &[RectF]) -> Option<Hit> {
        let mut hit = Hit {
            distance: f64::INFINITY,
            normal: V(0.0, 0.0),
            face: Face::Edge(0),
        };
        for (side, origin, delta, extent) in
            [(0, p.0, d.0, self.size.0), (2, p.1, d.1, self.size.1)]
        {
            if delta.abs() > EPS {
                let far = delta > 0.0;
                let boundary = if far { extent } else { 0.0 };
                hit.consider(
                    (boundary - origin) / delta,
                    V(0.0, 0.0),
                    Face::Edge(side + u8::from(far)),
                );
            }
        }
        for (index, r) in walls.iter().enumerate() {
            let lo = V(f64::from(r.x), f64::from(r.y));
            let hi = V(f64::from(r.right()), f64::from(r.bottom()));
            // The source, or the continuation after a corner tie, may
            // be covered. Never trace through the union to an exit edge.
            let q = p + d * (2.0 * EPS);
            if q.0 >= lo.0 && q.0 <= hi.0 && q.1 >= lo.1 && q.1 <= hi.1 {
                return None;
            }
            if d.0.abs() > EPS {
                let t = ((if d.0 > 0.0 { lo.0 } else { hi.0 }) - p.0) / d.0;
                let y = p.1 + d.1 * t;
                if y >= lo.1 - EPS && y <= hi.1 + EPS {
                    hit.consider(t, V(1.0, 0.0), Face::Mirror(index, 0));
                }
            }
            if d.1.abs() > EPS {
                let t = ((if d.1 > 0.0 { lo.1 } else { hi.1 }) - p.1) / d.1;
                let x = p.0 + d.0 * t;
                if x >= lo.0 - EPS && x <= hi.0 + EPS {
                    hit.consider(t, V(0.0, 1.0), Face::Mirror(index, 1));
                }
            }
        }
        for i in 0..3 {
            let a = self.prism[i];
            let edge = self.prism[(i + 1) % 3] - a;
            let det = d.cross(edge);
            if det.abs() <= EPS {
                continue;
            }
            let u = (a - p).cross(d) / det;
            if (-EPS..=1.0 + EPS).contains(&u) {
                let n = edge.normal() * (det.signum() / -edge.length());
                hit.consider((a - p).cross(edge) / det, n, Face::Glass(i as u8));
            }
        }
        hit.distance.is_finite().then_some(hit)
    }

    #[must_use]
    pub fn ray(&self, wavelength: f64, walls: &[RectF]) -> Ray {
        // Two-term Cauchy dispersion, anchored at red and violet.
        let fraction = ((700.0 / wavelength).powi(2) - 1.0) / ((700_f64 / 400.0).powi(2) - 1.0);
        let index =
            (f64::from(self.spec.red_index) + fraction * f64::from(self.spec.dispersion)) * 0.001;
        let mut start = self.source;
        let mut d = self.direction;
        let mut inside = false;
        let mut energy = 1.0;
        let mut mirrors = 0;
        let mut legs = Vec::with_capacity(STEPS);
        for _ in 0..STEPS {
            let Some(hit) = self.nearest(start, d, walls) else {
                break;
            };
            let end = start + d * hit.distance;
            legs.push(Leg {
                start,
                end,
                face: hit.face,
                energy,
            });
            start = end;
            match hit.face {
                Face::Edge(_) => break,
                Face::Mirror(..) => {
                    if mirrors == self.spec.bounces {
                        break;
                    }
                    mirrors += 1;
                    d = d.reflect(hit.normal);
                    energy *= 0.76;
                }
                Face::Glass(_) => {
                    if let Some(out) =
                        d.transmit(hit.normal, if inside { index } else { index.recip() })
                    {
                        inside = !inside;
                        d = out;
                        energy *= 0.96;
                    } else {
                        d = d.reflect(hit.normal);
                        energy *= 0.92;
                    }
                }
            }
        }
        Ray { wavelength, legs }
    }

    #[must_use]
    pub fn trace(&self, walls: &[RectF]) -> Vec<Ray> {
        let mut rays: Vec<_> = (0..=32)
            .map(|i| self.ray(700.0 - 300.0 * f64::from(i) / 32.0, walls))
            .collect();
        // Breadth first so even an overloaded bench covers the entire
        // spectrum. Eight subdivisions resolve a split to 0.037 nm.
        for _ in 0..8 {
            let mut splits = Vec::new();
            for (i, pair) in rays.windows(2).enumerate() {
                if rays.len() + splits.len() >= MAX_RAYS {
                    break;
                }
                let [a, b] = [&pair[0], &pair[1]];
                if a.legs.len() != b.legs.len()
                    || a.legs
                        .iter()
                        .zip(&b.legs)
                        .any(|(a, b)| a.face != b.face || narrow_obstacle(a, b, walls))
                {
                    splits.push((i + 1, self.ray(0.5 * (a.wavelength + b.wavelength), walls)));
                }
            }
            if splits.is_empty() {
                break;
            }
            for (i, ray) in splits.into_iter().rev() {
                rays.insert(i, ray);
            }
        }
        rays
    }
}

// Both boundary rays can miss a small window inside their ribbon.
// Probe again when a corner is strictly between them along the segment.
fn narrow_obstacle(a: &Leg, b: &Leg, walls: &[RectF]) -> bool {
    if a.end == b.end {
        return false;
    }
    let da = a.end - a.start;
    let db = b.end - b.start;
    walls.iter().any(|r| {
        [f64::from(r.x), f64::from(r.right())].into_iter().any(|x| {
            [f64::from(r.y), f64::from(r.bottom())]
                .into_iter()
                .any(|y| {
                    let q = V(x, y);
                    let s = da.dot(q - a.start);
                    let t = db.dot(q - b.start);
                    s > EPS
                        && s < da.dot(da) - EPS
                        && t > EPS
                        && t < db.dot(db) - EPS
                        && da.cross(q - a.start) * db.cross(q - b.start) < -EPS
                })
        })
    })
}

type Ink = [u8; 4];

fn mix_ink(a: Ink, b: Ink, t: f64) -> Ink {
    let t = t.clamp(0.0, 1.0);
    std::array::from_fn(|i| (f64::from(a[i]) * (1.0 - t) + f64::from(b[i]) * t + 0.5) as u8)
}

fn with_alpha(mut ink: Ink, a: f64) -> Ink {
    ink[3] = (a.clamp(0.0, 1.0) * 255.0) as u8;
    ink
}

fn ink_straight_f32(ink: Ink) -> [f32; 4] {
    ink.map(|c| f32::from(c) / 255.0)
}

fn ink_premul_f32(ink: Ink) -> [f32; 4] {
    let a = f32::from(ink[3]) / 255.0;
    [
        f32::from(ink[0]) / 255.0 * a,
        f32::from(ink[1]) / 255.0 * a,
        f32::from(ink[2]) / 255.0 * a,
        a,
    ]
}

// Visible-spectrum stops in nanometres. Keep green and blue bright
// enough to survive two reflections without whitening crossings.
fn spectral(wavelength: f64, energy: f64) -> Ink {
    const STOPS: [(f64, Ink); 9] = [
        (400.0, [147, 71, 246, 255]), // theme-ratchet: content
        (430.0, [95, 77, 248, 255]),  // theme-ratchet: content
        (462.0, [49, 138, 253, 255]), // theme-ratchet: content
        (488.0, [46, 226, 249, 255]), // theme-ratchet: content
        (526.0, [74, 242, 152, 255]), // theme-ratchet: content
        (560.0, [187, 240, 92, 255]), // theme-ratchet: content
        (589.0, [255, 213, 73, 255]), // theme-ratchet: content
        (625.0, [255, 128, 44, 255]), // theme-ratchet: content
        (700.0, [255, 54, 67, 255]),  // theme-ratchet: content
    ];
    for pair in STOPS.windows(2) {
        let [(lo, a), (hi, b)] = [pair[0], pair[1]];
        if wavelength <= hi {
            return with_alpha(mix_ink(a, b, (wavelength - lo) / (hi - lo)), energy);
        }
    }
    with_alpha(STOPS[8].1, energy)
}

/// Traces `active` and lowers every incoming white beam, prism caustic,
/// Cauchy-dispersed ribbon fan, mirror rim highlight, and outer ray glow into
/// ordered GPU/CPU geometry in target physical pixel coordinates.
#[must_use]
pub fn build_geometry(active: &ActiveOptics<'_>) -> OpticsGeometry {
    let mut geom = OpticsGeometry::default();
    if active.bounds.width <= 0.0
        || active.bounds.height <= 0.0
        || active.world_rect.width <= 0.0
        || active.world_rect.height <= 0.0
    {
        return geom;
    }

    let size = V(
        f64::from(active.bounds.width),
        f64::from(active.bounds.height),
    );
    let bench = Bench::new(size, active.spec);
    let rays = bench.trace(active.walls);
    if rays.is_empty() || rays.iter().any(|ray| ray.legs.is_empty()) {
        return geom;
    }

    let sx = f64::from(active.world_rect.width) / size.0;
    let sy = f64::from(active.world_rect.height) / size.1;
    let ox = f64::from(active.world_rect.x);
    let oy = f64::from(active.world_rect.y);
    let px_scale = sx.min(sy);

    // Snap ribbon vertices to 1/256 px so CPU and GPU hardware rasterizers
    // agree on sub-pixel edge positions.
    let to_px = |v: V| -> [f32; 2] {
        let x = ((ox + v.0 * sx) * 256.0).round() / 256.0;
        let y = ((oy + v.1 * sy) * 256.0).round() / 256.0;
        [x as f32, y as f32]
    };

    let push_stroke =
        |strokes: &mut Vec<OpticsStrokeInstance>, a: V, b: V, radius: f64, ink: Ink, soft: bool| {
            if ink[3] == 0 {
                return;
            }
            let pa = [((ox + a.0 * sx) as f32), ((oy + a.1 * sy) as f32)];
            let pb = [((ox + b.0 * sx) as f32), ((oy + b.1 * sy) as f32)];
            let r_px = (radius * px_scale) as f32;
            if r_px <= 0.0 {
                return;
            }
            strokes.push(OpticsStrokeInstance {
                endpoints: [pa[0], pa[1], pb[0], pb[1]],
                color: ink_straight_f32(ink),
                params: [r_px, if soft { 1.0 } else { 0.0 }, 0.0, 0.0],
            });
        };

    let warm = active.spec.warm;
    let width = (bench.size.0.min(bench.size.1) / 540.0).clamp(1.0, 2.8);
    let first = &rays[0];
    let Some(last) = rays.last() else {
        return geom;
    };

    // 1. White incoming beam + prism caustic (premultiplied SrcOver).
    let strokes_start = geom.strokes.len() as u32;
    let mut white = 0;
    for (a, b) in first.legs.iter().zip(&last.legs) {
        if a != b {
            break;
        }
        white += 1;
        for (r, weight) in [(10.0, 0.19), (3.1, 0.35)] {
            push_stroke(
                &mut geom.strokes,
                a.start,
                a.end,
                width * r,
                with_alpha(warm, weight * a.energy),
                true,
            );
        }
        push_stroke(
            &mut geom.strokes,
            a.start,
            a.end,
            width * 1.65 * 0.5,
            with_alpha(warm, a.energy),
            false,
        );
        push_stroke(
            &mut geom.strokes,
            a.start,
            a.end,
            width * 0.7 * 0.5,
            with_alpha([255; 4], a.energy),
            false,
        );
        push_stroke(
            &mut geom.strokes,
            a.end,
            a.end,
            width * 14.0,
            with_alpha(warm, a.energy),
            true,
        );
    }
    if let Some(leg) = rays
        .iter()
        .find(|ray| ray.wavelength == 550.0)
        .and_then(|ray| ray.legs.get(white))
    {
        if matches!(leg.face, Face::Glass(_)) {
            push_stroke(
                &mut geom.strokes,
                leg.start,
                leg.end,
                3.0 * width,
                with_alpha(warm, 0.68),
                true,
            );
            push_stroke(
                &mut geom.strokes,
                leg.end,
                leg.end,
                width * 13.0,
                with_alpha(warm, 0.95),
                true,
            );
            push_stroke(
                &mut geom.strokes,
                leg.end,
                leg.end,
                width * 4.0,
                [255; 4],
                true,
            );
        }
    }
    let strokes_end = geom.strokes.len() as u32;
    if strokes_end > strokes_start {
        geom.batches.push(OpticsDrawBatch::Strokes {
            first: strokes_start,
            end: strokes_end,
        });
    }

    // 2. Per-depth spectral ribbons (Screen blend), followed by mirror rim
    //    highlights and outer ray glows (premultiplied SrcOver).
    let max_depth = rays.iter().map(|ray| ray.legs.len()).max().unwrap_or(0);
    for depth in white..max_depth {
        let continuous = |a: &Ray, b: &Ray| {
            a.legs.len() > depth
                && b.legs.len() > depth
                && a.legs[..=depth]
                    .iter()
                    .zip(&b.legs)
                    .all(|(p, q)| p.face == q.face)
        };

        let ribbons_start = geom.ribbons.len() as u32;
        let rim_strokes_start = geom.strokes.len() as u32;
        for pair in rays.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            let (Some(p), Some(q)) = (a.legs.get(depth), b.legs.get(depth)) else {
                continue;
            };
            if !continuous(a, b) {
                continue;
            }
            let lo = spectral(a.wavelength, p.energy);
            let hi = spectral(b.wavelength, q.energy);
            let lo_pm = ink_premul_f32(lo);
            let hi_pm = ink_premul_f32(hi);
            let p0 = to_px(p.start);
            let p1 = to_px(p.end);
            let q1 = to_px(q.end);
            let q0 = to_px(q.start);
            let v_p0 = OpticsRibbonVertex {
                pos: [p0[0], p0[1], 0.0, 0.0],
                color: lo_pm,
            };
            let v_p1 = OpticsRibbonVertex {
                pos: [p1[0], p1[1], 0.0, 0.0],
                color: lo_pm,
            };
            let v_q1 = OpticsRibbonVertex {
                pos: [q1[0], q1[1], 0.0, 0.0],
                color: hi_pm,
            };
            let v_q0 = OpticsRibbonVertex {
                pos: [q0[0], q0[1], 0.0, 0.0],
                color: hi_pm,
            };
            geom.ribbons
                .extend_from_slice(&[v_p0, v_p1, v_q1, v_p0, v_q1, v_q0]);

            if matches!(p.face, Face::Mirror(..)) {
                let rim = mix_ink(lo, hi, 0.5);
                push_stroke(
                    &mut geom.strokes,
                    p.end,
                    q.end,
                    width * 4.0,
                    with_alpha(rim, 0.35 * p.energy),
                    true,
                );
                push_stroke(
                    &mut geom.strokes,
                    p.end,
                    q.end,
                    width * 2.8 * 0.5,
                    with_alpha(mix_ink(rim, [255; 4], 0.4), p.energy),
                    false,
                );
            }
        }
        let ribbons_end = geom.ribbons.len() as u32;
        if ribbons_end > ribbons_start {
            geom.batches.push(OpticsDrawBatch::Ribbons {
                first: ribbons_start,
                end: ribbons_end,
            });
        }

        for ray in [first, last] {
            if let Some(leg) = ray.legs.get(depth) {
                let c = spectral(ray.wavelength, 0.33 * leg.energy);
                push_stroke(&mut geom.strokes, leg.start, leg.end, 5.0 * width, c, true);
                push_stroke(&mut geom.strokes, leg.start, leg.end, 0.5, c, false);
            }
        }
        let rim_strokes_end = geom.strokes.len() as u32;
        if rim_strokes_end > rim_strokes_start {
            geom.batches.push(OpticsDrawBatch::Strokes {
                first: rim_strokes_start,
                end: rim_strokes_end,
            });
        }
    }

    geom
}

// ---------------------------------------------------------------------------
// Tier 0 CPU rasterizer (exact mirror of OPTICS_RIBBON_WGSL + OPTICS_STROKE_WGSL
// into an RGBA8 beams buffer, then straight-alpha composited onto CpuSurface)
// ---------------------------------------------------------------------------

#[inline]
fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

#[inline]
fn screen_blend_u8(dst: &mut [u8; 4], src: [f32; 4]) {
    let sr = src[0].clamp(0.0, 1.0);
    let sg = src[1].clamp(0.0, 1.0);
    let sb = src[2].clamp(0.0, 1.0);
    let sa = src[3].clamp(0.0, 1.0);
    let dr = f32::from(dst[0]) / 255.0;
    let dg = f32::from(dst[1]) / 255.0;
    let db = f32::from(dst[2]) / 255.0;
    let da = f32::from(dst[3]) / 255.0;
    dst[0] = to_u8(sr + dr * (1.0 - sr));
    dst[1] = to_u8(sg + dg * (1.0 - sg));
    dst[2] = to_u8(sb + db * (1.0 - sb));
    dst[3] = to_u8(sa + da);
}

#[inline]
fn premul_over_u8(dst: &mut [u8; 4], src: [f32; 4]) {
    let sa = src[3].clamp(0.0, 1.0);
    let inv = 1.0 - sa;
    let dr = f32::from(dst[0]) / 255.0;
    let dg = f32::from(dst[1]) / 255.0;
    let db = f32::from(dst[2]) / 255.0;
    let da = f32::from(dst[3]) / 255.0;
    dst[0] = to_u8(src[0] + dr * inv);
    dst[1] = to_u8(src[1] + dg * inv);
    dst[2] = to_u8(src[2] + db * inv);
    dst[3] = to_u8(sa + da * inv);
}

#[inline]
fn is_top_left(a: [f32; 2], b: [f32; 2]) -> bool {
    (b[1] == a[1] && b[0] > a[0]) || b[1] < a[1]
}

#[inline]
fn edge_fn(a: [f32; 2], b: [f32; 2], p: [f32; 2]) -> f64 {
    f64::from(b[0] - a[0]) * f64::from(p[1] - a[1])
        - f64::from(b[1] - a[1]) * f64::from(p[0] - a[0])
}

/// Rasterizes `geom` into an `RGBA8` premultiplied sRGB tile covering surface
/// rectangle `[x0..x1, y0..y1]` (at `surface_origin`, clipped to `active.clip`).
pub fn rasterize_region_cpu(
    geom: &OpticsGeometry,
    clip: [f32; 4],
    region: [u32; 4],
    surface_origin: [i32; 2],
) -> Vec<[u8; 4]> {
    let [x0, y0, x1, y1] = region;
    let rw = (x1 - x0) as usize;
    let rh = (y1 - y0) as usize;
    let mut buf = vec![[0u8; 4]; rw * rh];
    let ox = surface_origin[0] as f32;
    let oy = surface_origin[1] as f32;

    let clip_x0 = clip[0];
    let clip_y0 = clip[1];
    let clip_x1 = clip[2];
    let clip_y1 = clip[3];

    let reg_wx0 = ox + x0 as f32;
    let reg_wy0 = oy + y0 as f32;
    let reg_wx1 = ox + x1 as f32;
    let reg_wy1 = oy + y1 as f32;

    for &batch in &geom.batches {
        match batch {
            OpticsDrawBatch::Ribbons { first, end } => {
                for tri in geom.ribbons[first as usize..end as usize]
                    .as_chunks::<3>()
                    .0
                {
                    let p0 = [tri[0].pos[0], tri[0].pos[1]];
                    let mut p1 = [tri[1].pos[0], tri[1].pos[1]];
                    let mut p2 = [tri[2].pos[0], tri[2].pos[1]];
                    let c0 = tri[0].color;
                    let mut c1 = tri[1].color;
                    let mut c2 = tri[2].color;

                    let mut area = edge_fn(p0, p1, p2);
                    if area.abs() <= 1e-9 {
                        continue;
                    }
                    if area < 0.0 {
                        std::mem::swap(&mut p1, &mut p2);
                        std::mem::swap(&mut c1, &mut c2);
                        area = -area;
                    }
                    let inv_area = 1.0 / area;

                    let min_x = p0[0].min(p1[0]).min(p2[0]).max(clip_x0).max(reg_wx0);
                    let max_x = p0[0].max(p1[0]).max(p2[0]).min(clip_x1).min(reg_wx1);
                    let min_y = p0[1].min(p1[1]).min(p2[1]).max(clip_y0).max(reg_wy0);
                    let max_y = p0[1].max(p1[1]).max(p2[1]).min(clip_y1).min(reg_wy1);
                    if max_x <= min_x || max_y <= min_y {
                        continue;
                    }

                    let ix0 = ((min_x - ox).floor() as i32).max(x0 as i32) as u32;
                    let ix1 = ((max_x - ox).ceil() as i32).min(x1 as i32) as u32;
                    let iy0 = ((min_y - oy).floor() as i32).max(y0 as i32) as u32;
                    let iy1 = ((max_y - oy).ceil() as i32).min(y1 as i32) as u32;

                    let tl0 = is_top_left(p1, p2);
                    let tl1 = is_top_left(p2, p0);
                    let tl2 = is_top_left(p0, p1);

                    for y in iy0..iy1 {
                        let py = oy + y as f32 + 0.5;
                        if py < clip_y0 || py >= clip_y1 {
                            continue;
                        }
                        let row_off = (y - y0) as usize * rw;
                        for x in ix0..ix1 {
                            let px = ox + x as f32 + 0.5;
                            if px < clip_x0 || px >= clip_x1 {
                                continue;
                            }
                            let p = [px, py];
                            let w0 = edge_fn(p1, p2, p);
                            if w0 < 0.0 || (w0 == 0.0 && !tl0) {
                                continue;
                            }
                            let w1 = edge_fn(p2, p0, p);
                            if w1 < 0.0 || (w1 == 0.0 && !tl1) {
                                continue;
                            }
                            let w2 = edge_fn(p0, p1, p);
                            if w2 < 0.0 || (w2 == 0.0 && !tl2) {
                                continue;
                            }
                            let b0 = (w0 * inv_area) as f32;
                            let b1 = (w1 * inv_area) as f32;
                            let b2 = (w2 * inv_area) as f32;
                            let col = [
                                b0 * c0[0] + b1 * c1[0] + b2 * c2[0],
                                b0 * c0[1] + b1 * c1[1] + b2 * c2[1],
                                b0 * c0[2] + b1 * c1[2] + b2 * c2[2],
                                b0 * c0[3] + b1 * c1[3] + b2 * c2[3],
                            ];
                            screen_blend_u8(&mut buf[row_off + (x - x0) as usize], col);
                        }
                    }
                }
            }
            OpticsDrawBatch::Strokes { first, end } => {
                for s in &geom.strokes[first as usize..end as usize] {
                    let ax = s.endpoints[0];
                    let ay = s.endpoints[1];
                    let bx = s.endpoints[2];
                    let by = s.endpoints[3];
                    let r = s.params[0].max(1e-4);
                    let soft = s.params[1] > 0.5;
                    let pad = r + 1.5;

                    let min_x = ax.min(bx) - pad;
                    let max_x = ax.max(bx) + pad;
                    let min_y = ay.min(by) - pad;
                    let max_y = ay.max(by) + pad;

                    let bx0 = min_x.max(clip_x0).max(reg_wx0);
                    let bx1 = max_x.min(clip_x1).min(reg_wx1);
                    let by0 = min_y.max(clip_y0).max(reg_wy0);
                    let by1 = max_y.min(clip_y1).min(reg_wy1);
                    if bx1 <= bx0 || by1 <= by0 {
                        continue;
                    }

                    let ix0 = ((bx0 - ox).floor() as i32).max(x0 as i32) as u32;
                    let ix1 = ((bx1 - ox).ceil() as i32).min(x1 as i32) as u32;
                    let iy0 = ((by0 - oy).floor() as i32).max(y0 as i32) as u32;
                    let iy1 = ((by1 - oy).ceil() as i32).min(y1 as i32) as u32;

                    let abx = bx - ax;
                    let aby = by - ay;
                    let ab_len2 = abx * abx + aby * aby;
                    let seg_len = ab_len2.sqrt();
                    let unit_x = if seg_len > 1e-6 { abx / seg_len } else { 1.0 };
                    let unit_y = if seg_len > 1e-6 { aby / seg_len } else { 0.0 };
                    let dx_span = if unit_y.abs() > 1e-6 {
                        pad / unit_y.abs()
                    } else {
                        f32::INFINITY
                    };

                    for y in iy0..iy1 {
                        let py = oy + y as f32 + 0.5;
                        if py < clip_y0 || py >= clip_y1 {
                            continue;
                        }
                        let (row_x0, row_x1) = if dx_span.is_finite() {
                            let centre = ax + (py - ay) * unit_x / unit_y;
                            let lo = (centre - dx_span).max(bx0);
                            let hi = (centre + dx_span).min(bx1);
                            if hi <= lo {
                                continue;
                            }
                            (
                                ((lo - ox).floor() as i32).max(ix0 as i32) as u32,
                                ((hi - ox).ceil() as i32).min(ix1 as i32) as u32,
                            )
                        } else {
                            (ix0, ix1)
                        };
                        let row_off = (y - y0) as usize * rw;
                        for x in row_x0..row_x1 {
                            let px = ox + x as f32 + 0.5;
                            if px < clip_x0 || px >= clip_x1 {
                                continue;
                            }
                            let t = if ab_len2 > 1e-12 {
                                ((px - ax) * abx + (py - ay) * aby) / ab_len2
                            } else {
                                0.0
                            }
                            .clamp(0.0, 1.0);
                            let dx = px - (ax + abx * t);
                            let dy = py - (ay + aby * t);
                            let d = (dx * dx + dy * dy).sqrt();
                            let cov = if soft {
                                let q = (1.0 - d / r).max(0.0);
                                q * q
                            } else {
                                (r + 0.5 - d).clamp(0.0, 1.0)
                            };
                            if cov <= 0.0 {
                                continue;
                            }
                            let a_out = (s.color[3] * cov).clamp(0.0, 1.0);
                            let src = [
                                s.color[0] * a_out,
                                s.color[1] * a_out,
                                s.color[2] * a_out,
                                a_out,
                            ];
                            premul_over_u8(&mut buf[row_off + (x - x0) as usize], src);
                        }
                    }
                }
            }
        }
    }

    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spectrum_spec() -> OpticsSpec {
        OpticsSpec {
            centre: [280, 360],
            height: 320,
            apex: 60,
            rise: 25,
            red_index: 1470,
            dispersion: 160,
            bounces: 2,
            warm: [255, 240, 207, 255],
        }
    }

    fn rect(x: f32, y: f32, width: f32, height: f32) -> RectF {
        RectF {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn optics_shaders_validate_and_translate_for_both_gpu_tiers() {
        let ribbon = compile_optics_ribbon(None).expect("ribbon shader compiles");
        assert!(!ribbon.spirv.is_empty());
        assert_eq!(ribbon.glsl_es.len(), 2);

        let stroke = compile_optics_stroke(None).expect("stroke shader compiles");
        assert!(!stroke.spirv.is_empty());
        assert_eq!(stroke.glsl_es.len(), 2);
    }

    #[test]
    fn glass_refracts_by_wavelength_and_reflects_intercepted_band() {
        let bench = Bench::new(V(1920.0, 1080.0), spectrum_spec());
        let red = bench.ray(700.0, &[]);
        let violet = bench.ray(400.0, &[]);
        assert_eq!(red.legs.len(), 3);
        assert_eq!(red.legs[0].face, Face::Glass(0));
        assert_eq!(red.legs[1].face, Face::Glass(1));
        assert_eq!(red.legs[0], violet.legs[0]);
        // Snell's law at first face, incidence 55 degrees.
        let normal = V(30_f64.to_radians().cos(), 0.5);
        let glass = red.legs[1].end - red.legs[1].start;
        assert!(
            ((glass.dot(normal.normal()) / glass.length()).abs() * 1.47
                - 55_f64.to_radians().sin())
            .abs()
                < 1e-6
        );
        assert!(violet.legs[2].end.1 - red.legs[2].end.1 > 330.0);

        let a = rect(1450.0, 100.0, 300.0, 490.0);
        let b = rect(730.0, 650.0, 470.0, 300.0);
        let one = bench.ray(700.0, &[a]);
        let two = bench.ray(700.0, &[a, b]);
        assert_eq!(one.legs[2].face, Face::Mirror(0, 0));
        assert_eq!(one.legs[2], two.legs[2]);
        assert_eq!(two.legs[3].face, Face::Mirror(1, 1));
        assert_eq!(two.legs[4].face, Face::Edge(0));
        assert!(two
            .legs
            .windows(2)
            .all(|pair| pair[1].energy < pair[0].energy));
        assert_eq!(bench.ray(400.0, &[a]).legs, violet.legs);
        let rays = bench.trace(&[a, b]);
        assert!((34..=MAX_RAYS).contains(&rays.len()));
        assert!(rays
            .windows(2)
            .all(|pair| pair[0].wavelength > pair[1].wavelength));
    }

    #[test]
    fn closed_shutter_produces_empty_geometry_and_open_bench_renders_light() {
        let bounds = rect(0.0, 0.0, 640.0, 360.0);
        let closed = ActiveOptics {
            bounds,
            world_rect: bounds,
            clip: [0.0, 0.0, 640.0, 360.0],
            opacity: 1.0,
            spec: spectrum_spec(),
            walls: &[rect(0.0, 0.0, 40.0, 360.0)],
        };
        assert!(build_geometry(&closed).is_empty());

        let open = ActiveOptics {
            walls: &[rect(450.0, 40.0, 120.0, 160.0)],
            ..closed
        };
        let geom = build_geometry(&open);
        assert!(!geom.is_empty());
        assert!(!geom.ribbons.is_empty());
        assert!(!geom.strokes.is_empty());

        let pixels = rasterize_region_cpu(&geom, open.clip, [0, 0, 640, 360], [0, 0]);
        let lit = pixels.iter().filter(|p| p[3] > 0).count();
        assert!(lit > 1000, "expected illuminated beam pixels, got {lit}");
    }

    #[test]
    fn corner_ties_blocked_sources_thin_obstacles_and_total_reflection_are_bounded() {
        let mut bench = Bench::new(V(1920.0, 1080.0), spectrum_spec());
        assert!(bench
            .ray(520.0, &[rect(0.0, 0.0, 40.0, 1080.0)])
            .legs
            .is_empty());
        let blocked = bench.ray(520.0, &[rect(390.0, 100.0, 300.0, 500.0)]);
        assert_eq!(blocked.legs[0].face, Face::Mirror(0, 0));
        assert_eq!(blocked.legs[1].face, Face::Edge(0));
        let point = bench.ray(513.0, &[]).legs[2];
        let y = point.start.1
            + (point.end.1 - point.start.1) * (1650.0 - point.start.0)
                / (point.end.0 - point.start.0);
        let rays = bench.trace(&[rect(1650.0, y as i32 as f32, 1.0, 1.0)]);
        assert!(rays
            .iter()
            .any(|r| matches!(r.legs[2].face, Face::Mirror(..))));
        bench.source = V(0.0, 0.0);
        bench.direction = V(0.6, 0.8);
        let corner = bench.ray(510.0, &[rect(150.0, 200.0, 100.0, 40.0)]);
        assert_eq!(corner.legs[0].face, Face::Mirror(0, 0));
        assert_eq!(corner.legs.len(), 2);
        assert!(V(0.8, 0.6).transmit(V(0.0, 1.0), 1.5).is_none());

        let mut other = spectrum_spec();
        other.apex = 68;
        other.rise = 15;
        other.centre = [480, 550];
        other.height = 225;
        other.red_index = 1700;
        let wide = Bench::new(V(920.0, 900.0), other);
        let trapped = wide.ray(403.0, &[]);
        assert_eq!(trapped.legs[2].face, Face::Glass(2));
        assert!(trapped.legs[2].end.1 > trapped.legs[2].start.1);
        for ray in wide.trace(&[
            rect(100.0, 810.0, 800.0, 40.0),
            rect(470.0, 0.0, 50.0, 100.0),
        ]) {
            assert!(ray.legs.len() <= 8);
            for leg in ray.legs {
                assert!((leg.end - leg.start).length() > 1e-6);
                assert!((-1e-6..=920.000001).contains(&leg.end.0));
                assert!((-1e-6..=900.000001).contains(&leg.end.1));
            }
        }
    }
}
