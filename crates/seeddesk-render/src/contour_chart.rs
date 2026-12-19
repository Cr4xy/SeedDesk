//! Native-resolution GPU and CPU shading for [`seeddesk_scene::NodeKind::ContourChart`].
//!
//! Each ordinary window raises a smooth compact cubic hill over a warped
//! geological datum. Evaluating both height and its analytical gradient directly
//! at every native display pixel yields crisp, anti-aliased bathymetry bands,
//! elevation contour lines, and a three-part engraved coastline at any display
//! resolution or HiDPI scale without low-resolution bitmap upscaling or tile caps.

use anyhow::Context;
use bytemuck::{Pod, Zeroable};
use seeddesk_scene::{
    ColorRgba, ContourBand, EvaluatedNode, NodeKind, RectF, MAX_CONTOUR_CHART_BANDS,
    MAX_CONTOUR_CHART_WALLS,
};
use sha2::{Digest, Sha256};

use crate::quality::AccessibilityOverrides;
use crate::wgsl::{
    validate_and_compile_with_policy, CompiledShader, DiskShaderCache, ShaderPolicy,
};

pub const CONTOUR_VERTEX_ENTRY: &str = "vs_contour_chart";
pub const CONTOUR_FRAGMENT_ENTRY: &str = "fs_contour_chart";

/// Uniform block for [`CONTOUR_CHART_WGSL`] at `@group(0) @binding(0)` (`std140`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct ContourChartUniform {
    /// Target width, target height, `0.0` (naga adjusts GLES Y), linear target flag (`1.0` FP16).
    pub target_size: [f32; 4],
    /// Output rectangle in target device pixels: left, top, right, bottom.
    pub rect: [f32; 4],
    /// Clip rectangle in target device pixels: left, top, right, bottom.
    pub clip: [f32; 4],
    /// Logical width, logical height, device scale (`rect_w / logical_w`), pass opacity.
    pub params: [f32; 4],
    /// Warp roughness (`0..=1`), influence reach in logical px, band count, wall count.
    pub chart: [f32; 4],
    /// Straight sRGB deep sea colour (`r, g, b, 1`).
    pub deep: [f32; 4],
    /// Straight sRGB light ink / depth contour colour (`r, g, b, 1`).
    pub ink: [f32; 4],
    /// Straight sRGB dark coast / land contour colour (`r, g, b, 1`).
    pub coast: [f32; 4],
    /// Sorted altitude bands: `r, g, b, level`.
    pub bands: [[f32; 4]; MAX_CONTOUR_CHART_BANDS],
    /// Precomputed window hills in output-local logical coordinates: `cx, cy, rx, ry`.
    pub walls: [[f32; 4]; MAX_CONTOUR_CHART_WALLS],
}

/// Native-resolution analytical contour chart shader.
pub const CONTOUR_CHART_WGSL: &str = r#"
struct ContourChart {
    target_size: vec4<f32>,
    rect: vec4<f32>,
    clip: vec4<f32>,
    params: vec4<f32>,
    chart: vec4<f32>,
    deep: vec4<f32>,
    ink: vec4<f32>,
    coast: vec4<f32>,
    bands: array<vec4<f32>, 10>,
    walls: array<vec4<f32>, 16>,
}

@group(0) @binding(0) var<uniform> chart: ContourChart;

struct ChartOut {
    @builtin(position) position: vec4<f32>,
}

@vertex
fn vs_contour_chart(@builtin(vertex_index) index: u32) -> ChartOut {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let point = mix(chart.rect.xy, chart.rect.zw, corners[index]);
    let ndc_x = point.x / max(chart.target_size.x, 1.0) * 2.0 - 1.0;
    let y_norm = point.y / max(chart.target_size.y, 1.0) * 2.0;
    let ndc_y = select(1.0 - y_norm, y_norm - 1.0, chart.target_size.z > 0.5);
    return ChartOut(vec4<f32>(ndc_x, ndc_y, 0.0, 1.0));
}

fn srgb_to_linear(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let hi = max((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-10));
    return select(pow(hi, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

fn sstep(lo: f32, hi: f32, x: f32) -> f32 {
    let t = clamp((x - lo) / max(hi - lo, 1e-6), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

@fragment
fn fs_contour_chart(input: ChartOut) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    if any(p < chart.clip.xy) || any(p >= chart.clip.zw) {
        discard;
    }
    let rect_size = max(chart.rect.zw - chart.rect.xy, vec2<f32>(1.0));
    let uv = clamp((p - chart.rect.xy) / rect_size, vec2<f32>(0.0), vec2<f32>(1.0));

    let logical_w = max(chart.params.x, 1.0);
    let logical_h = max(chart.params.y, 1.0);
    let scale = max(chart.params.z, 0.25);
    let opacity = clamp(chart.params.w, 0.0, 1.0);
    let warp = chart.chart.x;
    let band_count = i32(chart.chart.z + 0.5);
    let wall_count = i32(chart.chart.w + 0.5);

    let x = uv.x * logical_w;
    let y = uv.y * logical_h;
    let short_side = min(logical_w, logical_h);
    let inv_short = 1.0 / max(short_side, 1.0);
    let u = x * inv_short;
    let v = y * inv_short;

    // Oblique geological swells and their exact analytical derivatives.
    let a_ridge = u * 13.0 + v * 16.0;
    let ridge = sin(a_ridge);
    let cr = cos(a_ridge);
    let dr_du = 13.0 * cr;
    let dr_dv = 16.0 * cr;

    let a_reef = u * 31.0 - v * 25.0 + 2.0 * ridge;
    let reef = sin(a_reef);
    let cf = cos(a_reef);
    let df_du = (31.0 + 2.0 * dr_du) * cf;
    let df_dv = (-25.0 + 2.0 * dr_dv) * cf;

    let a_bar = u * 42.0 + v * 32.0 + 1.1 * reef;
    let bar = cos(a_bar);
    let sb = -sin(a_bar);
    let db_du = (42.0 + 1.1 * df_du) * sb;
    let db_dv = (32.0 + 1.1 * df_dv) * sb;

    let a_fold = v * 26.0 - u * 9.0 + 1.4 * ridge;
    let fold = cos(a_fold);
    let sf = -sin(a_fold);
    let dl_du = (-9.0 + 1.4 * dr_du) * sf;
    let dl_dv = (26.0 + 1.4 * dr_dv) * sf;

    let wx = x + warp * short_side * (0.028 * ridge + 0.013 * reef + 0.005 * bar);
    let wy = y + warp * short_side * (0.024 * fold - 0.012 * ridge + 0.006 * bar);
    let dwx_dx = 1.0 + warp * (0.028 * dr_du + 0.013 * df_du + 0.005 * db_du);
    let dwx_dy = warp * (0.028 * dr_dv + 0.013 * df_dv + 0.005 * db_dv);
    let dwy_dx = warp * (0.024 * dl_du - 0.012 * dr_du + 0.006 * db_du);
    let dwy_dy = 1.0 + warp * (0.024 * dl_dv - 0.012 * dr_dv + 0.006 * db_dv);

    var z = -56.0 + warp * (9.0 * ridge + 5.0 * fold + 2.0 * reef + 1.5 * bar);
    var dz_dx = warp * inv_short * (9.0 * dr_du + 5.0 * dl_du + 2.0 * df_du + 1.5 * db_du);
    var dz_dy = warp * inv_short * (9.0 * dr_dv + 5.0 * dl_dv + 2.0 * df_dv + 1.5 * db_dv);

    for (var i: i32 = 0; i < 16; i += 1) {
        if i >= wall_count {
            break;
        }
        let wall = chart.walls[i];
        let wu = (wx - wall.x) * wall.z;
        let wv = (wy - wall.y) * wall.w;
        let t = max(1.0 - wu * wu - wv * wv, 0.0);
        if t > 0.0 {
            z += 160.0 * t * t * t;
            let coeff = -960.0 * t * t;
            let dz_dwx = coeff * wu * wall.z;
            let dz_dwy = coeff * wv * wall.w;
            dz_dx += dz_dwx * dwx_dx + dz_dwy * dwy_dx;
            dz_dy += dz_dwx * dwx_dy + dz_dwy * dwy_dy;
        }
    }

    let grad_px = length(vec2<f32>(dz_dx, dz_dy)) / scale;
    let aa_grad = max(grad_px, 0.08);
    let slope_fade = sstep(0.0, 0.03, grad_px);

    // Sub-pixel anti-aliased altitude bands.
    var colour = chart.deep.rgb;
    var has_coast = false;
    for (var i: i32 = 0; i < 10; i += 1) {
        if i >= band_count {
            break;
        }
        let band = chart.bands[i];
        let edge = clamp(0.5 + (z - band.w) / aa_grad, 0.0, 1.0);
        colour = mix(colour, band.rgb, edge);
        if abs(band.w) < 0.001 {
            has_coast = true;
        }
    }

    // Smooth hillshade relief matching the chart's northwest lighting.
    let cell_step = max(logical_w, logical_h) / 120.0;
    let relief = clamp((dz_dx + dz_dy) * cell_step * 0.024, -0.14, 0.14);
    let tint = select(chart.coast.rgb, chart.ink.rgb, relief > 0.0);
    colour = mix(colour, tint, abs(relief));

    // Crisp native contour lines for all non-zero altitude levels.
    let line_half_w = 0.55 * scale;
    for (var i: i32 = 0; i < 10; i += 1) {
        if i >= band_count {
            break;
        }
        let level = chart.bands[i].w;
        if abs(level) < 0.001 {
            continue;
        }
        let d = abs(z - level) / max(grad_px, 1e-4);
        let cov = clamp(0.5 + line_half_w - d, 0.0, 1.0) * slope_fade;
        if cov > 0.0 {
            let line_col = select(chart.ink.rgb, chart.coast.rgb, level > 0.0);
            let strength = select(0.28, 0.36, level > 0.0);
            colour = mix(colour, line_col, cov * strength);
        }
    }

    // Engraved three-layer shoreline: dark ink core, paper glint, and parallel keyline.
    if has_coast {
        let d = abs(z) / max(grad_px, 1e-4);
        let core = clamp(0.5 + 1.05 * scale - d, 0.0, 1.0);
        let rim = clamp(0.5 + 2.45 * scale - d, 0.0, 1.0);
        let rule = clamp(0.5 + 0.45 * scale - abs(d - 3.75 * scale), 0.0, 1.0);
        let shore_alpha = max(core, max(0.76 * rim, 0.56 * rule)) * slope_fade;
        if shore_alpha > 0.0 {
            let paper = mix(chart.ink.rgb, vec3<f32>(1.0), 0.62);
            let shore_col = mix(chart.coast.rgb, paper, rim * (1.0 - core));
            colour = mix(colour, shore_col, shore_alpha);
        }
    }

    let rgb = clamp(colour, vec3<f32>(0.0), vec3<f32>(1.0));
    if chart.target_size.w > 0.5 {
        return vec4<f32>(srgb_to_linear(rgb) * opacity, opacity);
    }
    return vec4<f32>(rgb * opacity, opacity);
}
"#;

fn contour_cache_key(source: &str, policy: &ShaderPolicy) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"seeddesk-contour-chart-v1");
    hasher.update(source.as_bytes());
    hasher.update(policy.fingerprint().as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Validates and translates [`CONTOUR_CHART_WGSL`] for Tier 2 (SPIR-V) and Tier 1 (GLSL ES 3.00).
pub fn compile_contour_chart(cache: Option<&DiskShaderCache>) -> anyhow::Result<CompiledShader> {
    let policy = ShaderPolicy::built_in();
    let key = contour_cache_key(CONTOUR_CHART_WGSL, &policy);
    if let Some(cache) = cache {
        if let Some(hit) = cache.get_by_storage_key(&key) {
            return Ok(hit.shader);
        }
    }
    let compiled = validate_and_compile_with_policy(CONTOUR_CHART_WGSL, &policy)
        .context("compile built-in contour chart shader")?;
    if let Some(cache) = cache {
        let _ = cache.put_by_storage_key(&key, &compiled, None);
    }
    Ok(compiled)
}

/// Whether accessibility overrides allow a [`NodeKind::ContourChart`] to draw.
///
/// The desktop generation omits contour charts when Screen effects are turned
/// off, while the render daemon sets `screen_effects_off` during captures and
/// under passive warning badges where built-in Archipelago remains visible
/// beside its compass and graduations.
#[must_use]
pub fn contour_chart_allowed(overrides: AccessibilityOverrides) -> bool {
    !overrides.high_contrast && !overrides.reduce_motion
}

/// Borrowed view of an active [`NodeKind::ContourChart`] visible on a viewport.
#[derive(Clone, Copy, Debug)]
pub struct ActiveContourChart<'a> {
    pub bounds: RectF,
    pub world_rect: RectF,
    pub clip: [f32; 4],
    pub opacity: f32,
    pub reach: f32,
    pub roughness: f32,
    pub deep: ColorRgba,
    pub ink: ColorRgba,
    pub coast: ColorRgba,
    pub bands: &'a [ContourBand],
    pub walls: &'a [RectF],
}

/// Extracts an active contour chart from `node` when it intersects `viewport`.
#[must_use]
pub fn active_from_node<'a>(
    node: &'a EvaluatedNode,
    viewport: [u32; 2],
    opacity: f32,
) -> Option<ActiveContourChart<'a>> {
    let NodeKind::ContourChart {
        bounds,
        reach,
        roughness,
        deep,
        ink,
        coast,
        bands,
        walls,
    } = &node.kind
    else {
        return None;
    };
    if bounds.is_empty() || opacity <= 0.0 || bands.is_empty() {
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
    Some(ActiveContourChart {
        bounds: *bounds,
        world_rect,
        clip,
        opacity: opacity.clamp(0.0, 1.0),
        reach: *reach,
        roughness: *roughness,
        deep: *deep,
        ink: *ink,
        coast: *coast,
        bands,
        walls,
    })
}

/// Builds the uniform block shared by Tier 2 Vulkan, Tier 1 GLES3, and Tier 0 CPU.
#[must_use]
pub fn chart_uniform(
    viewport: [u32; 2],
    use_fp16: bool,
    active: &ActiveContourChart<'_>,
) -> ContourChartUniform {
    let logical_w = active.bounds.width.max(1.0);
    let logical_h = active.bounds.height.max(1.0);
    let rect_w = (active.world_rect.right() - active.world_rect.x).max(1.0);
    let scale = (rect_w / logical_w).max(0.25);
    let short_side = logical_w.min(logical_h);
    let reach_px = short_side * active.reach * 0.01;
    let warp = active.roughness * 0.01;

    let mut bands = [[0.0f32; 4]; MAX_CONTOUR_CHART_BANDS];
    let band_count = active.bands.len().min(MAX_CONTOUR_CHART_BANDS);
    for (dst, band) in bands.iter_mut().zip(active.bands.iter().take(band_count)) {
        *dst = [band.fill.0[0], band.fill.0[1], band.fill.0[2], band.level];
    }

    let mut walls = [[0.0f32; 4]; MAX_CONTOUR_CHART_WALLS];
    let wall_count = active.walls.len().min(MAX_CONTOUR_CHART_WALLS);
    for (dst, wall) in walls.iter_mut().zip(active.walls.iter().take(wall_count)) {
        let cx = wall.x + wall.width * 0.5;
        let cy = wall.y + wall.height * 0.5;
        let rx = (wall.width * 0.92 + reach_px).recip();
        let ry = (wall.height * 0.92 + reach_px).recip();
        *dst = [cx, cy, rx, ry];
    }

    ContourChartUniform {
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
        chart: [warp, reach_px, band_count as f32, wall_count as f32],
        deep: [active.deep.0[0], active.deep.0[1], active.deep.0[2], 1.0],
        ink: [active.ink.0[0], active.ink.0[1], active.ink.0[2], 1.0],
        coast: [active.coast.0[0], active.coast.0[1], active.coast.0[2], 1.0],
        bands,
        walls,
    }
}

#[inline]
fn sstep(lo: f32, hi: f32, x: f32) -> f32 {
    let t = ((x - lo) / (hi - lo).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

/// Evaluates height `z` and its exact analytical logical-pixel gradient `(dz/dx, dz/dy)`
/// at output-local logical coordinate `(x, y)` for the uniform's chart and window hills.
#[must_use]
pub fn evaluate_height_and_grad(u: &ContourChartUniform, x: f32, y: f32) -> (f32, f32, f32) {
    let logical_w = u.params[0].max(1.0);
    let logical_h = u.params[1].max(1.0);
    let warp = u.chart[0];
    let wall_count = ((u.chart[3] + 0.5) as usize).min(MAX_CONTOUR_CHART_WALLS);
    let short_side = logical_w.min(logical_h);
    let inv_short = 1.0 / short_side.max(1.0);
    let ux = x * inv_short;
    let vy = y * inv_short;

    let a_ridge = ux * 13.0 + vy * 16.0;
    let (ridge, cr) = a_ridge.sin_cos();
    let dr_du = 13.0 * cr;
    let dr_dv = 16.0 * cr;

    let a_reef = ux * 31.0 - vy * 25.0 + 2.0 * ridge;
    let (reef, cf) = a_reef.sin_cos();
    let df_du = (31.0 + 2.0 * dr_du) * cf;
    let df_dv = (-25.0 + 2.0 * dr_dv) * cf;

    let a_bar = ux * 42.0 + vy * 32.0 + 1.1 * reef;
    let (sb_pos, bar) = a_bar.sin_cos();
    let sb = -sb_pos;
    let db_du = (42.0 + 1.1 * df_du) * sb;
    let db_dv = (32.0 + 1.1 * df_dv) * sb;

    let a_fold = vy * 26.0 - ux * 9.0 + 1.4 * ridge;
    let (sf_pos, fold) = a_fold.sin_cos();
    let sf = -sf_pos;
    let dl_du = (-9.0 + 1.4 * dr_du) * sf;
    let dl_dv = (26.0 + 1.4 * dr_dv) * sf;

    let wx = x + warp * short_side * (0.028 * ridge + 0.013 * reef + 0.005 * bar);
    let wy = y + warp * short_side * (0.024 * fold - 0.012 * ridge + 0.006 * bar);
    let dwx_dx = 1.0 + warp * (0.028 * dr_du + 0.013 * df_du + 0.005 * db_du);
    let dwx_dy = warp * (0.028 * dr_dv + 0.013 * df_dv + 0.005 * db_dv);
    let dwy_dx = warp * (0.024 * dl_du - 0.012 * dr_du + 0.006 * db_du);
    let dwy_dy = 1.0 + warp * (0.024 * dl_dv - 0.012 * dr_dv + 0.006 * db_dv);

    let mut z = -56.0 + warp * (9.0 * ridge + 5.0 * fold + 2.0 * reef + 1.5 * bar);
    let mut dz_dx = warp * inv_short * (9.0 * dr_du + 5.0 * dl_du + 2.0 * df_du + 1.5 * db_du);
    let mut dz_dy = warp * inv_short * (9.0 * dr_dv + 5.0 * dl_dv + 2.0 * df_dv + 1.5 * db_dv);

    for wall in u.walls.iter().take(wall_count) {
        let wu = (wx - wall[0]) * wall[2];
        let wv = (wy - wall[1]) * wall[3];
        let t = (1.0 - wu * wu - wv * wv).max(0.0);
        if t > 0.0 {
            z += 160.0 * t * t * t;
            let coeff = -960.0 * t * t;
            let dz_dwx = coeff * wu * wall[2];
            let dz_dwy = coeff * wv * wall[3];
            dz_dx += dz_dwx * dwx_dx + dz_dwy * dwy_dx;
            dz_dy += dz_dwx * dwx_dy + dz_dwy * dwy_dy;
        }
    }
    (z, dz_dx, dz_dy)
}

/// Evaluates height `z` at output-local logical coordinate `(x, y)` for the
/// uniform's chart and window hills.
#[must_use]
pub fn evaluate_height(u: &ContourChartUniform, x: f32, y: f32) -> f32 {
    evaluate_height_and_grad(u, x, y).0
}

/// CPU mirror of [`CONTOUR_CHART_WGSL`] returning straight-alpha sRGB `[r, g, b, a]`.
#[must_use]
pub fn shade_pixel(u: &ContourChartUniform, px: f32, py: f32) -> [f32; 4] {
    let rect_w = (u.rect[2] - u.rect[0]).max(1.0);
    let rect_h = (u.rect[3] - u.rect[1]).max(1.0);
    let uv_x = ((px - u.rect[0]) / rect_w).clamp(0.0, 1.0);
    let uv_y = ((py - u.rect[1]) / rect_h).clamp(0.0, 1.0);

    let logical_w = u.params[0].max(1.0);
    let logical_h = u.params[1].max(1.0);
    let scale = u.params[2].max(0.25);
    let opacity = u.params[3].clamp(0.0, 1.0);
    let band_count = ((u.chart[2] + 0.5) as usize).min(MAX_CONTOUR_CHART_BANDS);

    let x = uv_x * logical_w;
    let y = uv_y * logical_h;
    let (z, dz_dx, dz_dy) = evaluate_height_and_grad(u, x, y);

    let grad_px = (dz_dx * dz_dx + dz_dy * dz_dy).sqrt() / scale;
    let aa_grad = grad_px.max(0.08);
    let slope_fade = sstep(0.0, 0.03, grad_px);

    let deep = [u.deep[0], u.deep[1], u.deep[2]];
    let ink = [u.ink[0], u.ink[1], u.ink[2]];
    let coast = [u.coast[0], u.coast[1], u.coast[2]];

    let mut colour = deep;
    let mut has_coast = false;
    for band in u.bands.iter().take(band_count) {
        let edge = (0.5 + (z - band[3]) / aa_grad).clamp(0.0, 1.0);
        colour = mix3(colour, [band[0], band[1], band[2]], edge);
        if band[3].abs() < 0.001 {
            has_coast = true;
        }
    }

    let cell_step = logical_w.max(logical_h) / 120.0;
    let relief = ((dz_dx + dz_dy) * cell_step * 0.024).clamp(-0.14, 0.14);
    let tint = if relief > 0.0 { ink } else { coast };
    colour = mix3(colour, tint, relief.abs());

    let line_half_w = 0.55 * scale;
    for band in u.bands.iter().take(band_count) {
        let level = band[3];
        if level.abs() < 0.001 {
            continue;
        }
        let d = (z - level).abs() / grad_px.max(1e-4);
        let cov = (0.5 + line_half_w - d).clamp(0.0, 1.0) * slope_fade;
        if cov > 0.0 {
            let line_col = if level > 0.0 { coast } else { ink };
            let strength = if level > 0.0 { 0.36 } else { 0.28 };
            colour = mix3(colour, line_col, cov * strength);
        }
    }

    if has_coast {
        let d = z.abs() / grad_px.max(1e-4);
        let core = (0.5 + 1.05 * scale - d).clamp(0.0, 1.0);
        let rim = (0.5 + 2.45 * scale - d).clamp(0.0, 1.0);
        let rule = (0.5 + 0.45 * scale - (d - 3.75 * scale).abs()).clamp(0.0, 1.0);
        let shore_alpha = core.max(0.76 * rim).max(0.56 * rule) * slope_fade;
        if shore_alpha > 0.0 {
            let paper = mix3(ink, [1.0, 1.0, 1.0], 0.62);
            let shore_col = mix3(coast, paper, rim * (1.0 - core));
            colour = mix3(colour, shore_col, shore_alpha);
        }
    }

    [
        colour[0].clamp(0.0, 1.0),
        colour[1].clamp(0.0, 1.0),
        colour[2].clamp(0.0, 1.0),
        opacity,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_scene::{NodeId, SceneNode, SceneTree};

    fn sample_bands() -> Vec<ContourBand> {
        vec![
            ContourBand {
                level: -38.0,
                fill: ColorRgba([0.07, 0.31, 0.44, 1.0]),
            },
            ContourBand {
                level: -12.0,
                fill: ColorRgba([0.34, 0.66, 0.65, 1.0]),
            },
            ContourBand {
                level: 0.0,
                fill: ColorRgba([1.0, 0.87, 0.60, 1.0]),
            },
            ContourBand {
                level: 10.0,
                fill: ColorRgba([0.85, 0.72, 0.48, 1.0]),
            },
            ContourBand {
                level: 47.0,
                fill: ColorRgba([0.43, 0.60, 0.47, 1.0]),
            },
        ]
    }

    #[test]
    fn contour_chart_shader_compiles_for_vulkan_and_gles3() {
        let compiled = compile_contour_chart(None).expect("contour chart WGSL compiles");
        assert!(!compiled.spirv.is_empty());
        assert!(compiled
            .glsl_es
            .iter()
            .any(|ep| ep.name == CONTOUR_VERTEX_ENTRY));
        assert!(compiled
            .glsl_es
            .iter()
            .any(|ep| ep.name == CONTOUR_FRAGMENT_ENTRY));
    }

    #[test]
    fn analytical_gradient_matches_finite_differences_and_merges_islands() {
        let mut tree = SceneTree::new(seeddesk_scene::SceneId(1));
        let bounds = RectF::new(0.0, 0.0, 1600.0, 900.0);
        let left = RectF::new(270.0, 360.0, 260.0, 180.0);
        let close = RectF::new(270.0 + 665.0, 360.0, 260.0, 180.0);
        let far = RectF::new(270.0 + 820.0, 360.0, 260.0, 180.0);
        let mut make = |walls: Vec<RectF>| {
            tree.upsert_node(SceneNode::new(
                NodeId(1),
                NodeKind::ContourChart {
                    bounds,
                    reach: 30.0,
                    roughness: 0.0,
                    deep: ColorRgba([0.02, 0.14, 0.24, 1.0]),
                    ink: ColorRgba([0.62, 0.85, 0.85, 1.0]),
                    coast: ColorRgba([0.09, 0.18, 0.21, 1.0]),
                    bands: sample_bands(),
                    walls,
                },
            ))
            .unwrap();
            tree.set_root(Some(NodeId(1))).unwrap();
            let eval = tree.evaluate(&seeddesk_scene::FrameEvalContext::default());
            let active = active_from_node(&eval.nodes[0], [1600, 900], 1.0).unwrap();
            chart_uniform([1600, 900], false, &active)
        };
        let u_far = make(vec![left, far]);
        let u_shelf = make(vec![left, RectF::new(270.0 + 720.0, 360.0, 260.0, 180.0)]);
        let u_close = make(vec![left, close]);
        // Moving islands closer raises the seabed shelf above -25 before raising a dry causeway above 0,
        // and moving them back reopens the strait identically.
        let z_far_mid = evaluate_height(&u_far, 270.0 + 130.0 + 410.0, 450.0);
        let z_shelf_mid = evaluate_height(&u_shelf, 270.0 + 130.0 + 360.0, 450.0);
        let z_close_mid = evaluate_height(&u_close, 270.0 + 130.0 + 332.5, 450.0);
        assert!(z_far_mid < -25.0, "separated islands leave a deep strait");
        assert!(
            z_shelf_mid > -25.0 && z_shelf_mid < 0.0,
            "submerged pass precedes the causeway"
        );
        assert!(z_close_mid > 0.0, "approaching islands form a dry causeway");
        assert_eq!(
            z_far_mid,
            evaluate_height(&make(vec![left, far]), 270.0 + 130.0 + 410.0, 450.0)
        );

        // Analytical gradient agrees with central finite differences even with seabed roughness enabled.
        let mut u_rough = u_close;
        u_rough.chart[0] = 0.84;
        let eps = 0.05;
        for (px, py) in [(480.0, 410.0), (740.0, 450.0), (1100.0, 290.0)] {
            let (_, dx, dy) = evaluate_height_and_grad(&u_rough, px, py);
            let fdx = (evaluate_height(&u_rough, px + eps, py)
                - evaluate_height(&u_rough, px - eps, py))
                / (2.0 * eps);
            let fdy = (evaluate_height(&u_rough, px, py + eps)
                - evaluate_height(&u_rough, px, py - eps))
                / (2.0 * eps);
            assert!(
                (dx - fdx).abs() < 1e-2 && (dy - fdy).abs() < 1e-2,
                "gradient mismatch at ({px},{py}): analytical=({dx},{dy}) fd=({fdx},{fdy})"
            );
        }

        // Every shaded sample stays finite and within [0, 1].
        for y in (0..900).step_by(37) {
            for x in (0..1600).step_by(53) {
                let rgba = shade_pixel(&u_close, x as f32 + 0.5, y as f32 + 0.5);
                assert!(rgba
                    .iter()
                    .all(|c| c.is_finite() && (0.0..=1.0).contains(c)));
            }
        }
    }
}
