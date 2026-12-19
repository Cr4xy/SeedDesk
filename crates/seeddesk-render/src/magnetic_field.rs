//! Native-resolution GPU and CPU shading for [`seeddesk_scene::NodeKind::MagneticField`].
//!
//! Renders Lodestone's magnetic field directly at display pixel resolution in
//! two stateless passes:
//! 1. Full-screen smoky glass and per-pixel anti-aliased metallic iron filings
//!    aligned to the exact dipole field (`MAGNETIC_FILINGS_WGSL`).
//! 2. Smooth, anti-aliased glowing magnetic flux ribbons traced from each pole
//!    with RK2 midpoint integration (`MAGNETIC_FLUX_WGSL`).

use anyhow::Context;
use bytemuck::{Pod, Zeroable};
use seeddesk_scene::{
    ColorRgba, EvaluatedNode, MagneticDipole, NodeKind, RectF, MAX_MAGNETIC_DIPOLES,
};
use sha2::{Digest, Sha256};

use crate::quality::AccessibilityOverrides;
use crate::wgsl::{
    validate_and_compile_with_policy, CompiledShader, DiskShaderCache, ShaderPolicy,
};

pub const FILINGS_VERTEX_ENTRY: &str = "vs_magnetic_filings";
pub const FILINGS_FRAGMENT_ENTRY: &str = "fs_magnetic_filings";
pub const FLUX_VERTEX_ENTRY: &str = "vs_magnetic_flux";
pub const FLUX_FRAGMENT_ENTRY: &str = "fs_magnetic_flux";

/// Uniform block for [`MAGNETIC_FILINGS_WGSL`] at `@group(0) @binding(0)` (`std140`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct MagneticFilingsUniform {
    /// Target width, target height, `0.0` (naga adjusts GLES Y), linear target flag (`1.0` FP16).
    pub target_size: [f32; 4],
    /// Output rectangle in target device pixels: left, top, right, bottom.
    pub rect: [f32; 4],
    /// Clip rectangle in target device pixels: left, top, right, bottom.
    pub clip: [f32; 4],
    /// Logical width, logical height, device scale (`rect_w / logical_w`), pass opacity.
    pub params: [f32; 4],
    /// Filing pitch (logical px), softening (`core^2`), gain (`strength * 225`), dipole count.
    pub field: [f32; 4],
    /// Straight sRGB glass colour (`r, g, b, 1`).
    pub glass: [f32; 4],
    /// Straight sRGB iron filing colour (`r, g, b, 1`).
    pub iron: [f32; 4],
    /// Straight sRGB incandescent filament colour (`r, g, b, 1`).
    pub filament: [f32; 4],
    /// Dipole pairs in output-local logical pixels: `north_x, north_y, south_x, south_y`.
    pub dipoles: [[f32; 4]; MAX_MAGNETIC_DIPOLES],
}

/// Uniform block for [`MAGNETIC_FLUX_WGSL`] at `@group(0) @binding(0)` (`std140`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct MagneticFluxUniform {
    /// Target width, target height, `0.0` (naga adjusts GLES Y), linear target flag (`1.0` FP16).
    pub target_size: [f32; 4],
    /// Output rectangle in target device pixels: left, top, right, bottom.
    pub rect: [f32; 4],
    /// Clip rectangle in target device pixels: left, top, right, bottom.
    pub clip: [f32; 4],
    /// Device scale, pass opacity, unused, unused.
    pub params: [f32; 4],
    /// Straight sRGB glass colour (`r, g, b, 1`).
    pub glass: [f32; 4],
    /// Straight sRGB iron colour (`r, g, b, 1`).
    pub iron: [f32; 4],
    /// Straight sRGB incandescent filament colour (`r, g, b, 1`).
    pub filament: [f32; 4],
}

/// One vertex of a glowing magnetic flux ribbon triangle.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct FluxVertex {
    /// Target device pixel coordinates `(x, y)`.
    pub pos: [f32; 2],
    /// `uv[0]` = signed across-ribbon coordinate in `[-1, 1]`; `uv[1]` = field energy in `[0, 1]`.
    pub uv: [f32; 2],
}

/// Native-resolution smoky glass and oriented metallic iron filings shader.
pub const MAGNETIC_FILINGS_WGSL: &str = r#"
struct MagneticFilings {
    target_size: vec4<f32>,
    rect: vec4<f32>,
    clip: vec4<f32>,
    params: vec4<f32>,
    field: vec4<f32>,
    glass: vec4<f32>,
    iron: vec4<f32>,
    filament: vec4<f32>,
    dipoles: array<vec4<f32>, 8>,
}

@group(0) @binding(0) var<uniform> mag: MagneticFilings;

struct FilingsOut {
    @builtin(position) position: vec4<f32>,
}

@vertex
fn vs_magnetic_filings(@builtin(vertex_index) index: u32) -> FilingsOut {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let point = mix(mag.rect.xy, mag.rect.zw, corners[index]);
    let ndc_x = point.x / max(mag.target_size.x, 1.0) * 2.0 - 1.0;
    let y_norm = point.y / max(mag.target_size.y, 1.0) * 2.0;
    let ndc_y = select(1.0 - y_norm, y_norm - 1.0, mag.target_size.z > 0.5);
    return FilingsOut(vec4<f32>(ndc_x, ndc_y, 0.0, 1.0));
}

fn srgb_to_linear(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let hi = max((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-10));
    return select(pow(hi, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

fn hash_u32(x: u32) -> u32 {
    var h = x * 747796405u + 2891336453u;
    h = ((h >> ((h >> 28u) + 4u)) ^ h) * 277803737u;
    return (h >> 22u) ^ h;
}

fn cell_rand(cx: u32, cy: u32, salt: u32) -> f32 {
    let seed = cx * 374761393u + cy * 668265263u + salt * 1442695041u;
    return f32(hash_u32(seed) & 65535u) / 65536.0;
}

fn field_at(p: vec2<f32>, softening: f32, gain: f32, pair_count: i32) -> vec2<f32> {
    var sum = vec2<f32>(0.0, 0.0);
    for (var i: i32 = 0; i < 8; i += 1) {
        if i >= pair_count {
            break;
        }
        let d = mag.dipoles[i];
        let rn = p - d.xy;
        let sn = dot(rn, rn) + softening;
        let rs = p - d.zw;
        let ss = dot(rs, rs) + softening;
        let cn = rn / (sn * sqrt(sn));
        let cs = rs / (ss * sqrt(ss));
        sum += cn - cs;
    }
    return sum * gain;
}

@fragment
fn fs_magnetic_filings(input: FilingsOut) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    if any(p < mag.clip.xy) || any(p >= mag.clip.zw) {
        discard;
    }
    let rect_size = max(mag.rect.zw - mag.rect.xy, vec2<f32>(1.0));
    let uv = clamp((p - mag.rect.xy) / rect_size, vec2<f32>(0.0), vec2<f32>(1.0));

    let logical_w = max(mag.params.x, 1.0);
    let logical_h = max(mag.params.y, 1.0);
    let scale = max(mag.params.z, 0.25);
    let opacity = clamp(mag.params.w, 0.0, 1.0);
    let pitch = max(mag.field.x, 1.0);
    let softening = max(mag.field.y, 1.0);
    let gain = mag.field.z;
    let pair_count = i32(mag.field.w + 0.5);

    var grain = 0.0;
    if pair_count > 0 {
        let local = uv * vec2<f32>(logical_w, logical_h);
        let base_cell = vec2<i32>(floor(local / pitch));
        for (var dy: i32 = -1; dy <= 1; dy += 1) {
            let cy_i = base_cell.y + dy;
            if cy_i < 0 {
                continue;
            }
            let cy_u = u32(cy_i);
            for (var dx: i32 = -1; dx <= 1; dx += 1) {
                let cx_i = base_cell.x + dx;
                if cx_i < 0 {
                    continue;
                }
                let cx_u = u32(cx_i);
                let jx = cell_rand(cx_u, cy_u, 1u);
                let jy = cell_rand(cx_u, cy_u, 2u);
                let variation = cell_rand(cx_u, cy_u, 3u);
                let centre = (vec2<f32>(f32(cx_i), f32(cy_i)) + vec2<f32>(jx, jy)) * pitch;
                let half_len = pitch * (0.36 + 0.48 * variation);
                let rel = local - centre;
                let max_r = half_len + 1.5;
                if dot(rel, rel) > max_r * max_r {
                    continue;
                }
                let v = field_at(centre, softening, gain, pair_count);
                let power = length(v);
                if power < 0.014 {
                    continue;
                }
                let dir = v / power;
                let along = clamp(dot(rel, dir), -half_len, half_len);
                let perp = length(rel - dir * along);
                let end_t = abs(along) / max(half_len, 1e-4);
                let half_w = (0.72 - 0.30 * end_t * end_t) * scale;
                let cov = clamp(0.5 + half_w - perp * scale, 0.0, 1.0);
                if cov > 0.0 {
                    let strength = (power / (power + 0.5)) * (0.30 + 0.58 * variation);
                    grain = max(grain, strength * cov);
                }
            }
        }
    }

    let rgb = clamp(mix(mag.glass.rgb, mag.iron.rgb, clamp(grain, 0.0, 1.0)), vec3<f32>(0.0), vec3<f32>(1.0));
    if mag.target_size.w > 0.5 {
        return vec4<f32>(srgb_to_linear(rgb) * opacity, opacity);
    }
    return vec4<f32>(rgb * opacity, opacity);
}
"#;

/// Native-resolution anti-aliased glowing magnetic flux ribbon shader.
pub const MAGNETIC_FLUX_WGSL: &str = r#"
struct MagneticFlux {
    target_size: vec4<f32>,
    rect: vec4<f32>,
    clip: vec4<f32>,
    params: vec4<f32>,
    glass: vec4<f32>,
    iron: vec4<f32>,
    filament: vec4<f32>,
}

@group(0) @binding(0) var<uniform> flux: MagneticFlux;

struct FluxIn {
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
}

struct FluxOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_magnetic_flux(v: FluxIn) -> FluxOut {
    let ndc_x = v.pos.x / max(flux.target_size.x, 1.0) * 2.0 - 1.0;
    let y_norm = v.pos.y / max(flux.target_size.y, 1.0) * 2.0;
    let ndc_y = select(1.0 - y_norm, y_norm - 1.0, flux.target_size.z > 0.5);
    return FluxOut(vec4<f32>(ndc_x, ndc_y, 0.0, 1.0), v.uv);
}

fn srgb_to_linear(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let hi = max((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-10));
    return select(pow(hi, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

@fragment
fn fs_magnetic_flux(input: FluxOut) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    if any(p < flux.clip.xy) || any(p >= flux.clip.zw) || any(p < flux.rect.xy) || any(p >= flux.rect.zw) {
        discard;
    }
    let d = abs(input.uv.x);
    let window = max(1.0 - d * d, 0.0);
    let raw_glow = window * window * exp(-2.4 * d * d);
    let glow = max((raw_glow - 0.025) / 0.975, 0.0);
    let f = clamp(input.uv.y * glow, 0.0, 1.0);
    let alpha = clamp(f * 1.15, 0.0, 1.0) * clamp(flux.params.y, 0.0, 1.0);
    if alpha <= 0.004 {
        discard;
    }
    let steel_t = clamp(f * (255.0 / 144.0), 0.0, 1.0);
    let rgb = clamp(
        mix(mix(flux.glass.rgb, flux.iron.rgb, steel_t), flux.filament.rgb, f),
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
    if flux.target_size.w > 0.5 {
        return vec4<f32>(srgb_to_linear(rgb) * alpha, alpha);
    }
    return vec4<f32>(rgb * alpha, alpha);
}
"#;

fn magnetic_cache_key(tag: &[u8], source: &str, policy: &ShaderPolicy) -> String {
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

fn compile_magnetic_shader(
    tag: &[u8],
    source: &str,
    cache: Option<&DiskShaderCache>,
) -> anyhow::Result<CompiledShader> {
    let policy = ShaderPolicy::built_in();
    let key = magnetic_cache_key(tag, source, &policy);
    if let Some(cache) = cache {
        if let Some(hit) = cache.get_by_storage_key(&key) {
            return Ok(hit.shader);
        }
    }
    let compiled = validate_and_compile_with_policy(source, &policy)
        .context("compile built-in magnetic field shader")?;
    if let Some(cache) = cache {
        let _ = cache.put_by_storage_key(&key, &compiled, None);
    }
    Ok(compiled)
}

/// Validates and translates [`MAGNETIC_FILINGS_WGSL`] for Tier 2 and Tier 1.
pub fn compile_magnetic_filings(cache: Option<&DiskShaderCache>) -> anyhow::Result<CompiledShader> {
    compile_magnetic_shader(
        b"seeddesk-magnetic-filings-v1",
        MAGNETIC_FILINGS_WGSL,
        cache,
    )
}

/// Validates and translates [`MAGNETIC_FLUX_WGSL`] for Tier 2 and Tier 1.
pub fn compile_magnetic_flux(cache: Option<&DiskShaderCache>) -> anyhow::Result<CompiledShader> {
    compile_magnetic_shader(b"seeddesk-magnetic-flux-v1", MAGNETIC_FLUX_WGSL, cache)
}

/// Whether accessibility overrides allow a [`NodeKind::MagneticField`] to draw.
///
/// Matches [`crate::contour_chart::contour_chart_allowed`]: desktop already
/// removes the magnetic field when Screen effects are disabled, while captures
/// and passive warning badges keep built-in Lodestone complete beside its
/// compasses and pole caps.
#[must_use]
pub fn magnetic_field_allowed(overrides: AccessibilityOverrides) -> bool {
    !overrides.high_contrast && !overrides.reduce_motion
}

/// Borrowed view of an active [`NodeKind::MagneticField`] visible on a viewport.
#[derive(Clone, Copy, Debug)]
pub struct ActiveMagneticField<'a> {
    pub bounds: RectF,
    pub world_rect: RectF,
    pub clip: [f32; 4],
    pub opacity: f32,
    pub pitch: f32,
    pub core: f32,
    pub strength: f32,
    pub step: f32,
    pub glass: ColorRgba,
    pub iron: ColorRgba,
    pub filament: ColorRgba,
    pub dipoles: &'a [MagneticDipole],
}

/// Extracts an active magnetic field from `node` when it intersects `viewport`.
#[must_use]
pub fn active_from_node<'a>(
    node: &'a EvaluatedNode,
    viewport: [u32; 2],
    opacity: f32,
) -> Option<ActiveMagneticField<'a>> {
    let NodeKind::MagneticField {
        bounds,
        pitch,
        core,
        strength,
        step,
        glass,
        iron,
        filament,
        dipoles,
    } = &node.kind
    else {
        return None;
    };
    if bounds.is_empty() || opacity <= 0.0 {
        return None;
    }
    let vp = RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32);
    let world_rect = node.world_transform.transform_rect_aabb(*bounds);
    world_rect.intersect(vp)?;
    let clip = match node.clip {
        Some(c) => [
            c.x.max(0.0),
            c.y.max(0.0),
            c.right().min(vp.width),
            c.bottom().min(vp.height),
        ],
        None => [0.0, 0.0, vp.width, vp.height],
    };
    if clip[2] <= clip[0] || clip[3] <= clip[1] {
        return None;
    }
    Some(ActiveMagneticField {
        bounds: *bounds,
        world_rect,
        clip,
        opacity: opacity.clamp(0.0, 1.0),
        pitch: *pitch,
        core: *core,
        strength: *strength,
        step: *step,
        glass: *glass,
        iron: *iron,
        filament: *filament,
        dipoles,
    })
}

/// Builds the filings uniform block shared by all three tiers.
#[must_use]
pub fn filings_uniform(
    viewport: [u32; 2],
    use_fp16: bool,
    active: &ActiveMagneticField<'_>,
) -> MagneticFilingsUniform {
    let logical_w = active.bounds.width.max(1.0);
    let logical_h = active.bounds.height.max(1.0);
    let rect_w = (active.world_rect.right() - active.world_rect.x).max(1.0);
    let scale = (rect_w / logical_w).max(0.25);

    let mut dipoles = [[0.0f32; 4]; MAX_MAGNETIC_DIPOLES];
    let pair_count = active.dipoles.len().min(MAX_MAGNETIC_DIPOLES);
    for (dst, dipole) in dipoles
        .iter_mut()
        .zip(active.dipoles.iter().take(pair_count))
    {
        *dst = [
            dipole.north[0],
            dipole.north[1],
            dipole.south[0],
            dipole.south[1],
        ];
    }

    MagneticFilingsUniform {
        target_size: [
            viewport[0] as f32,
            viewport[1] as f32,
            0.0,
            if use_fp16 { 1.0 } else { 0.0 },
        ],
        rect: [
            active.world_rect.x,
            active.world_rect.y,
            active.world_rect.right(),
            active.world_rect.bottom(),
        ],
        clip: active.clip,
        params: [logical_w, logical_h, scale, active.opacity],
        field: [
            active.pitch,
            active.core * active.core,
            active.strength * 225.0,
            pair_count as f32,
        ],
        glass: [active.glass.0[0], active.glass.0[1], active.glass.0[2], 1.0],
        iron: [active.iron.0[0], active.iron.0[1], active.iron.0[2], 1.0],
        filament: [
            active.filament.0[0],
            active.filament.0[1],
            active.filament.0[2],
            1.0,
        ],
        dipoles,
    }
}

/// Builds the flux ribbon uniform block shared by all three tiers.
#[must_use]
pub fn flux_uniform(
    viewport: [u32; 2],
    use_fp16: bool,
    active: &ActiveMagneticField<'_>,
) -> MagneticFluxUniform {
    let logical_w = active.bounds.width.max(1.0);
    let rect_w = (active.world_rect.right() - active.world_rect.x).max(1.0);
    let scale = (rect_w / logical_w).max(0.25);
    MagneticFluxUniform {
        target_size: [
            viewport[0] as f32,
            viewport[1] as f32,
            0.0,
            if use_fp16 { 1.0 } else { 0.0 },
        ],
        rect: [
            active.world_rect.x,
            active.world_rect.y,
            active.world_rect.right(),
            active.world_rect.bottom(),
        ],
        clip: active.clip,
        params: [scale, active.opacity, 0.0, 0.0],
        glass: [active.glass.0[0], active.glass.0[1], active.glass.0[2], 1.0],
        iron: [active.iron.0[0], active.iron.0[1], active.iron.0[2], 1.0],
        filament: [
            active.filament.0[0],
            active.filament.0[1],
            active.filament.0[2],
            1.0,
        ],
    }
}

#[inline]
fn hash_u32(x: u32) -> u32 {
    let mut h = x.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    h = ((h >> ((h >> 28) + 4)) ^ h).wrapping_mul(277_803_737);
    (h >> 22) ^ h
}

#[inline]
fn cell_rand(cx: u32, cy: u32, salt: u32) -> f32 {
    let seed = cx
        .wrapping_mul(374_761_393)
        .wrapping_add(cy.wrapping_mul(668_265_263))
        .wrapping_add(salt.wrapping_mul(1_442_695_041));
    (hash_u32(seed) & 65_535) as f32 / 65_536.0
}

#[inline]
fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
fn eval_dipole_field(dipoles: &[[f32; 4]], p: [f32; 2], softening: f32, gain: f32) -> [f32; 2] {
    let mut sum = [0.0f32; 2];
    for d in dipoles {
        let rnx = p[0] - d[0];
        let rny = p[1] - d[1];
        let sn = rnx * rnx + rny * rny + softening;
        let inv_n = (sn * sn.sqrt()).recip();

        let rsx = p[0] - d[2];
        let rsy = p[1] - d[3];
        let ss = rsx * rsx + rsy * rsy + softening;
        let inv_s = (ss * ss.sqrt()).recip();

        sum[0] += rnx * inv_n - rsx * inv_s;
        sum[1] += rny * inv_n - rsy * inv_s;
    }
    [sum[0] * gain, sum[1] * gain]
}

/// CPU mirror of [`MAGNETIC_FILINGS_WGSL`] returning straight-alpha sRGB `[r, g, b, a]`.
#[must_use]
pub fn shade_filings_pixel(u: &MagneticFilingsUniform, px: f32, py: f32) -> [f32; 4] {
    let rect_w = (u.rect[2] - u.rect[0]).max(1.0);
    let rect_h = (u.rect[3] - u.rect[1]).max(1.0);
    let uv_x = ((px - u.rect[0]) / rect_w).clamp(0.0, 1.0);
    let uv_y = ((py - u.rect[1]) / rect_h).clamp(0.0, 1.0);

    let logical_w = u.params[0].max(1.0);
    let logical_h = u.params[1].max(1.0);
    let scale = u.params[2].max(0.25);
    let opacity = u.params[3].clamp(0.0, 1.0);
    let pitch = u.field[0].max(1.0);
    let softening = u.field[1].max(1.0);
    let gain = u.field[2];
    let pair_count = ((u.field[3] + 0.5) as usize).min(MAX_MAGNETIC_DIPOLES);
    let dipoles = &u.dipoles[..pair_count];

    let mut grain = 0.0f32;
    if pair_count > 0 {
        let local_x = uv_x * logical_w;
        let local_y = uv_y * logical_h;
        let base_x = (local_x / pitch).floor() as i32;
        let base_y = (local_y / pitch).floor() as i32;
        for dy in -1..=1 {
            let cy_i = base_y + dy;
            if cy_i < 0 {
                continue;
            }
            let cy_u = cy_i as u32;
            for dx in -1..=1 {
                let cx_i = base_x + dx;
                if cx_i < 0 {
                    continue;
                }
                let cx_u = cx_i as u32;
                let jx = cell_rand(cx_u, cy_u, 1);
                let jy = cell_rand(cx_u, cy_u, 2);
                let variation = cell_rand(cx_u, cy_u, 3);
                let centre_x = (cx_i as f32 + jx) * pitch;
                let centre_y = (cy_i as f32 + jy) * pitch;
                let half_len = pitch * (0.36 + 0.48 * variation);
                let rel_x = local_x - centre_x;
                let rel_y = local_y - centre_y;
                let max_r = half_len + 1.5;
                if rel_x * rel_x + rel_y * rel_y > max_r * max_r {
                    continue;
                }
                let v = eval_dipole_field(dipoles, [centre_x, centre_y], softening, gain);
                let power = (v[0] * v[0] + v[1] * v[1]).sqrt();
                if power < 0.014 {
                    continue;
                }
                let dir_x = v[0] / power;
                let dir_y = v[1] / power;
                let along = (rel_x * dir_x + rel_y * dir_y).clamp(-half_len, half_len);
                let px_d = rel_x - dir_x * along;
                let py_d = rel_y - dir_y * along;
                let perp = (px_d * px_d + py_d * py_d).sqrt();
                let end_t = along.abs() / half_len.max(1e-4);
                let half_w = (0.72 - 0.30 * end_t * end_t) * scale;
                let cov = (0.5 + half_w - perp * scale).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let strength = (power / (power + 0.5)) * (0.30 + 0.58 * variation);
                    grain = grain.max(strength * cov);
                }
            }
        }
    }

    let glass = [u.glass[0], u.glass[1], u.glass[2]];
    let iron = [u.iron[0], u.iron[1], u.iron[2]];
    let rgb = mix3(glass, iron, grain.clamp(0.0, 1.0));
    [
        rgb[0].clamp(0.0, 1.0),
        rgb[1].clamp(0.0, 1.0),
        rgb[2].clamp(0.0, 1.0),
        opacity,
    ]
}

/// CPU mirror of [`MAGNETIC_FLUX_WGSL`] returning straight-alpha sRGB `[r, g, b, a]`,
/// or `None` when below the discard threshold.
#[must_use]
pub fn shade_flux_fragment(u: &MagneticFluxUniform, across: f32, energy: f32) -> Option<[f32; 4]> {
    let d = across.abs();
    let window = (1.0 - d * d).max(0.0);
    let raw_glow = window * window * (-2.4 * d * d).exp();
    let glow = ((raw_glow - 0.025) / 0.975).max(0.0);
    let f = (energy * glow).clamp(0.0, 1.0);
    let alpha = (f * 1.15).clamp(0.0, 1.0) * u.params[1].clamp(0.0, 1.0);
    if alpha <= 0.004 {
        return None;
    }
    let glass = [u.glass[0], u.glass[1], u.glass[2]];
    let iron = [u.iron[0], u.iron[1], u.iron[2]];
    let filament = [u.filament[0], u.filament[1], u.filament[2]];
    let steel_t = (f * (255.0 / 144.0)).clamp(0.0, 1.0);
    let rgb = mix3(mix3(glass, iron, steel_t), filament, f);
    Some([
        rgb[0].clamp(0.0, 1.0),
        rgb[1].clamp(0.0, 1.0),
        rgb[2].clamp(0.0, 1.0),
        alpha,
    ])
}

/// Traces all 17 flux lanes per pole with midpoint integration at sub-step
/// smoothness and expands them into non-overlapping mitered ribbon triangles in
/// target device pixels.
#[must_use]
pub fn build_flux_ribbons(active: &ActiveMagneticField<'_>) -> Vec<FluxVertex> {
    let pair_count = active.dipoles.len().min(MAX_MAGNETIC_DIPOLES);
    if pair_count == 0 {
        return Vec::new();
    }
    let logical_w = active.bounds.width.max(1.0);
    let logical_h = active.bounds.height.max(1.0);
    let rect_x = active.world_rect.x;
    let rect_y = active.world_rect.y;
    let scale_x = (active.world_rect.right() - rect_x) / logical_w;
    let scale_y = (active.world_rect.bottom() - rect_y) / logical_h;
    let scale = scale_x.min(scale_y).max(0.25);
    let half_w = 2.8 * scale;

    let softening = (active.core * active.core).max(1.0);
    let gain = active.strength * 225.0;
    let mut dipole_arr = [[0.0f32; 4]; MAX_MAGNETIC_DIPOLES];
    let mut poles: Vec<([f32; 2], [f32; 2], f32)> = Vec::with_capacity(pair_count * 2);
    for (i, d) in active.dipoles.iter().take(pair_count).enumerate() {
        dipole_arr[i] = [d.north[0], d.north[1], d.south[0], d.south[1]];
        let dx = d.north[0] - d.south[0];
        let dy = d.north[1] - d.south[1];
        let len = (dx * dx + dy * dy).sqrt();
        if len > 1e-4 {
            let axis = [dx / len, dy / len];
            poles.push((d.north, axis, 1.0));
            poles.push((d.south, [-axis[0], -axis[1]], -1.0));
        }
    }
    if poles.is_empty() {
        return Vec::new();
    }

    let dipoles = &dipole_arr[..pair_count];
    let base_steps = (240 / poles.len().max(1)).min(60);
    let sub_step = (active.step * 0.5).clamp(4.0, 10.0);
    let sub_steps = base_steps * 2;

    let direction = |v: [f32; 2]| -> Option<[f32; 2]> {
        let len = (v[0] * v[0] + v[1] * v[1]).sqrt();
        (len > 0.0001).then(|| [v[0] / len, v[1] / len])
    };
    let to_device =
        |p: [f32; 2]| -> [f32; 2] { [rect_x + p[0] * scale_x, rect_y + p[1] * scale_y] };

    let mut vertices = Vec::with_capacity(poles.len() * 17 * 16 * 6);
    let mut path: Vec<([f32; 2], f32)> = Vec::with_capacity(sub_steps + 2);

    for &(centre, outward, sign) in &poles {
        let across = [-outward[1], outward[0]];
        for lane in -8i32..=8 {
            let angle = lane as f32 * 0.192;
            let (s, c) = angle.sin_cos();
            let mut p = [
                centre[0] + (outward[0] * c + across[0] * s) * 18.0,
                centre[1] + (outward[1] * c + across[1] * s) * 18.0,
            ];
            let mut v = eval_dipole_field(dipoles, p, softening, gain);
            v = [v[0] * sign, v[1] * sign];
            path.clear();

            for _ in 0..sub_steps {
                let Some(t) = direction(v) else { break };
                let mid_p = [
                    p[0] + t[0] * (sub_step * 0.5),
                    p[1] + t[1] * (sub_step * 0.5),
                ];
                let mid_raw = eval_dipole_field(dipoles, mid_p, softening, gain);
                let mid = [mid_raw[0] * sign, mid_raw[1] * sign];
                let Some(u) = direction(mid) else { break };
                let q = [p[0] + u[0] * sub_step, p[1] + u[1] * sub_step];
                let next_raw = eval_dipole_field(dipoles, q, softening, gain);
                let next = [next_raw[0] * sign, next_raw[1] * sign];
                let mid_dot_t = mid[0] * t[0] + mid[1] * t[1];
                let next_dot_t = next[0] * t[0] + next[1] * t[1];
                let t_dot_u = t[0] * u[0] + t[1] * u[1];
                if mid_dot_t < 0.10 || next_dot_t < 0.08 || t_dot_u < 0.86 {
                    break;
                }
                let seg_mid_x = (p[0] + q[0]) * 0.5;
                let seg_mid_y = (p[1] + q[1]) * 0.5;
                if seg_mid_x < 0.0
                    || seg_mid_x >= logical_w
                    || seg_mid_y < 0.0
                    || seg_mid_y >= logical_h
                {
                    break;
                }
                let power = (mid[0] * mid[0] + mid[1] * mid[1]).sqrt();
                let energy = (power * 0.92).min(0.84);
                if path.is_empty() {
                    path.push((to_device(p), energy));
                }
                path.push((to_device(q), energy));
                p = q;
                v = next;
            }

            if path.len() < 2 {
                continue;
            }
            // Add short soft-fade caps at both ends so ribbons emerge smoothly
            // from behind each pole cap and fade cleanly to zero at free tips.
            let cap_len = 2.5 * scale;
            let start_p = path[0].0;
            let start_next = path[1].0;
            let sdx = start_next[0] - start_p[0];
            let sdy = start_next[1] - start_p[1];
            let slen = (sdx * sdx + sdy * sdy).sqrt().max(1e-6);
            path.insert(
                0,
                (
                    [
                        start_p[0] - sdx / slen * cap_len,
                        start_p[1] - sdy / slen * cap_len,
                    ],
                    0.0,
                ),
            );
            let last_idx = path.len() - 1;
            let end_p = path[last_idx].0;
            let end_prev = path[last_idx - 1].0;
            let edx = end_p[0] - end_prev[0];
            let edy = end_p[1] - end_prev[1];
            let elen = (edx * edx + edy * edy).sqrt().max(1e-6);
            path[last_idx].1 *= 0.5;
            path.push((
                [
                    end_p[0] + edx / elen * cap_len,
                    end_p[1] + edy / elen * cap_len,
                ],
                0.0,
            ));

            let n = path.len();
            let mut left = Vec::with_capacity(n);
            let mut right = Vec::with_capacity(n);
            for i in 0..n {
                let normal = if i == 0 {
                    seg_normal(path[0].0, path[1].0)
                } else if i + 1 == n {
                    seg_normal(path[n - 2].0, path[n - 1].0)
                } else {
                    let n0 = seg_normal(path[i - 1].0, path[i].0);
                    let n1 = seg_normal(path[i].0, path[i + 1].0);
                    let mx = n0[0] + n1[0];
                    let my = n0[1] + n1[1];
                    let mlen = (mx * mx + my * my).sqrt();
                    if mlen > 1e-4 {
                        let miter = [mx / mlen, my / mlen];
                        let proj = (miter[0] * n0[0] + miter[1] * n0[1]).max(0.7);
                        let factor = (1.0 / proj).min(1.4);
                        [miter[0] * factor, miter[1] * factor]
                    } else {
                        n0
                    }
                };
                let pt = path[i].0;
                let e = path[i].1;
                left.push(FluxVertex {
                    pos: [pt[0] + normal[0] * half_w, pt[1] + normal[1] * half_w],
                    uv: [-1.0, e],
                });
                right.push(FluxVertex {
                    pos: [pt[0] - normal[0] * half_w, pt[1] - normal[1] * half_w],
                    uv: [1.0, e],
                });
            }

            for i in 0..n - 1 {
                let a = left[i];
                let b = right[i];
                let c = right[i + 1];
                let d = left[i + 1];
                vertices.extend_from_slice(&[a, b, c, a, c, d]);
            }
        }
    }

    vertices
}

#[inline]
fn seg_normal(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = (dx * dx + dy * dy).sqrt().max(1e-6);
    [-dy / len, dx / len]
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_scene::{NodeId, SceneId, SceneNode, SceneTree};

    #[test]
    fn magnetic_field_shaders_compile_for_vulkan_and_gles3() {
        let filings = compile_magnetic_filings(None).expect("filings WGSL compiles");
        assert!(!filings.spirv.is_empty());
        assert!(filings
            .glsl_es
            .iter()
            .any(|ep| ep.name == FILINGS_VERTEX_ENTRY));
        assert!(filings
            .glsl_es
            .iter()
            .any(|ep| ep.name == FILINGS_FRAGMENT_ENTRY));
        let flux = compile_magnetic_flux(None).expect("flux WGSL compiles");
        assert!(!flux.spirv.is_empty());
        assert!(flux.glsl_es.iter().any(|ep| ep.name == FLUX_VERTEX_ENTRY));
        assert!(flux.glsl_es.iter().any(|ep| ep.name == FLUX_FRAGMENT_ENTRY));
    }

    #[test]
    fn filings_and_flux_ribbons_render_cleanly_for_opposing_windows() {
        let mut tree = SceneTree::new(SceneId(1));
        tree.upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::MagneticField {
                bounds: RectF::new(0.0, 0.0, 1280.0, 720.0),
                pitch: 14.0,
                core: 22.0,
                strength: 117.0,
                step: 16.0,
                glass: ColorRgba([0.04, 0.10, 0.13, 1.0]),
                iron: ColorRgba([0.48, 0.82, 0.86, 1.0]),
                filament: ColorRgba([1.0, 0.95, 0.75, 1.0]),
                dipoles: vec![
                    MagneticDipole {
                        north: [456.0, 360.0],
                        south: [64.0, 360.0],
                    },
                    MagneticDipole {
                        north: [1216.0, 360.0],
                        south: [824.0, 360.0],
                    },
                ],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();
        let eval = tree.evaluate(&seeddesk_scene::FrameEvalContext::default());
        let active = active_from_node(&eval.nodes[0], [1280, 720], 1.0).unwrap();
        let u = filings_uniform([1280, 720], false, &active);
        let fu = flux_uniform([1280, 720], false, &active);
        let ribbons = build_flux_ribbons(&active);
        assert!(ribbons.len() >= 600 && ribbons.len().is_multiple_of(3));
        // Brighter than plain glass at least at some filing centres between the poles.
        let mut lit = 0usize;
        for y in 300..420 {
            for x in 460..820 {
                let c = shade_filings_pixel(&u, x as f32 + 0.5, y as f32 + 0.5);
                assert!(c.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
                if c[1] > u.glass[1] + 0.05 {
                    lit += 1;
                }
            }
        }
        assert!(
            lit > 100,
            "iron filings should illuminate between facing poles"
        );
        let core = shade_flux_fragment(&fu, 0.0, 0.8).unwrap();
        assert!(core[0] > fu.iron[0]);
        assert!(shade_flux_fragment(&fu, 1.0, 0.8).is_none());
    }
}
