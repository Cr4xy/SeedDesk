//! High-resolution GPU wave-field simulation and native-resolution shading.
//!
//! A [`seeddesk_scene::NodeKind::WaveField`] describes a reactive water surface
//! bounded to one output rectangle, displaced by ordinary visible window walls.
//! Rather than streaming low-resolution CPU bitmaps over IPC, each render
//! target keeps a persistent `RGBA32F` simulation grid (`r = h_curr`,
//! `g = h_prev`, `b = dry`) alongside an `RGBA8` wall mask, steps a single-pass
//! damped Verlet wave equation at a resolution-scaled tick rate, and shades the
//! surface directly at the display's native pixel resolution using cubic
//! B-spline heightfield derivatives and analytical crossing wavelets.
//!
//! When waves decay below the settlement threshold, the basin clears to flat
//! water and stops requesting frames until a window wall moves again.

use anyhow::Context;
use bytemuck::{Pod, Zeroable};
use seeddesk_scene::{ColorRgba, EvaluatedNode, NodeId, NodeKind, RectF};
use sha2::{Digest, Sha256};

use crate::quality::{AccessibilityOverrides, QualityBudget};
use crate::wgsl::{
    validate_and_compile_with_policy, CompiledShader, DiskShaderCache, ShaderPolicy,
};

/// Reference longest-side cell count that `WaveField.speed`, `ripples`, and
/// surface slope scaling are authored in.
pub const REF_SIDE: f32 = 160.0;
/// Base tick frequency at [`REF_SIDE`].
pub const BASE_HZ: u64 = 120;
const SECOND_US: u64 = 1_000_000;
/// Kelvin-Voigt velocity diffusion suppressing cell-scale checkerboard ringing.
/// With `c <= 0.5`, `8 * (c^2 + 2 * DIFFUSION) <= 2.40 < 4.0`.
pub const DIFFUSION: f32 = 0.025;

/// Longest simulation grid side on GPU tiers at Ultra/High quality (`800x450` on 16:9).
pub const GPU_SIM_SIDE_HIGH: u32 = 800;
/// Longest simulation grid side on GPU tiers at Medium quality (`480x270` on 16:9).
pub const GPU_SIM_SIDE_MEDIUM: u32 = 480;
/// Longest simulation grid side on GPU tiers at Low/Minimal quality (`320x180` on 16:9).
pub const GPU_SIM_SIDE_LOW: u32 = 320;
/// Longest simulation grid side on the Tier 0 CPU software backend.
pub const CPU_SIM_SIDE: u32 = 160;

/// Simulation modes passed in `WaveFieldStepUniform.sim.w`.
pub const STEP_MODE_INIT: f32 = 0.0;
pub const STEP_MODE_DISPLACE: f32 = 1.0;
pub const STEP_MODE_ADVANCE: f32 = 2.0;
pub const STEP_MODE_CLEAR_WAVES: f32 = 3.0;

/// Entry points for [`WAVE_STEP_WGSL`].
pub const WAVE_STEP_VERTEX_ENTRY: &str = "vs_wave_step";
pub const WAVE_STEP_FRAGMENT_ENTRY: &str = "fs_wave_step";
/// Entry points for [`WAVE_DISPLAY_WGSL`].
pub const WAVE_DISPLAY_VERTEX_ENTRY: &str = "vs_wave_display";
pub const WAVE_DISPLAY_FRAGMENT_ENTRY: &str = "fs_wave_display";

/// Uniform block for [`WAVE_STEP_WGSL`] at `@group(0) @binding(0)` (`std140`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct WaveFieldStepUniform {
    /// `sim_w`, `sim_h`, `band` (displacement spread in cells), `mode` (`0` init, `1` displace, `2` advance).
    pub sim: [f32; 4],
    /// `c2` (`(speed / 120)^2`), `gamma` (`exp(-damping / hz)`), `diffusion`, `displacement`.
    pub physics: [f32; 4],
}

/// Uniform block for [`WAVE_DISPLAY_WGSL`] at `@group(0) @binding(0)` (`std140`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct WaveFieldDisplayUniform {
    /// Target width, target height, `0.0` (naga adjusts GLES Y), linear target flag (`1.0` for FP16).
    pub target_size: [f32; 4],
    /// Output rectangle in target pixels: left, top, right, bottom.
    pub rect: [f32; 4],
    /// Clip rectangle in target pixels: left, top, right, bottom.
    pub clip: [f32; 4],
    /// `sim_w`, `sim_h`, sub-tick `fraction` (`0..1`), gradient scale (`7.0 * scale`).
    pub sim: [f32; 4],
    /// Reference ripple dimensions (`ref_w`, `ref_h`), pass opacity, unused.
    pub ripple_scale: [f32; 4],
    /// Straight sRGB base desktop colour (`r, g, b, 1`).
    pub base: [f32; 4],
    /// Straight sRGB trough colour (`r, g, b, 1`).
    pub trough: [f32; 4],
    /// Straight sRGB swell colour (`r, g, b, 1`).
    pub swell: [f32; 4],
    /// Straight sRGB crest colour (`r, g, b, 1`).
    pub crest: [f32; 4],
}

/// Single-pass Verlet wave-equation shader: handles basin initialization,
/// boundary displacement when walls move, and damped wave propagation with
/// reflecting dry walls and screen edges.
pub const WAVE_STEP_WGSL: &str = r#"
struct WaveStep {
    sim: vec4<f32>,
    physics: vec4<f32>,
}

@group(0) @binding(0) var<uniform> step_u: WaveStep;
@group(1) @binding(0) var state_tex: texture_2d<f32>;
@group(1) @binding(1) var mask_tex: texture_2d<f32>;

struct StepOut {
    @builtin(position) position: vec4<f32>,
}

@vertex
fn vs_wave_step(@builtin(vertex_index) index: u32) -> StepOut {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 1.0,  1.0),
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0,  1.0),
        vec2<f32>( 1.0, -1.0),
    );
    return StepOut(vec4<f32>(corners[index], 0.0, 1.0));
}

fn clamp_coord(p: vec2<i32>, size: vec2<i32>) -> vec2<i32> {
    return clamp(p, vec2<i32>(0), size - vec2<i32>(1));
}

fn load_state(p: vec2<i32>, size: vec2<i32>) -> vec4<f32> {
    return textureLoad(state_tex, clamp_coord(p, size), 0);
}

fn load_dry(p: vec2<i32>, size: vec2<i32>) -> bool {
    return textureLoad(mask_tex, clamp_coord(p, size), 0).r > 0.5;
}

@fragment
fn fs_wave_step(input: StepOut) -> @location(0) vec4<f32> {
    let size = max(vec2<i32>(step_u.sim.xy), vec2<i32>(1));
    let p = clamp_coord(vec2<i32>(floor(input.position.xy)), size);
    let mode = step_u.sim.w;

    if mode < 0.5 {
        let dry = load_dry(p, size);
        return vec4<f32>(0.0, 0.0, select(0.0, 1.0, dry), 1.0);
    }

    if mode > 2.5 {
        let dry = load_state(p, size).b;
        return vec4<f32>(0.0, 0.0, dry, 1.0);
    }

    let gamma = step_u.physics.y;

    if mode < 1.5 {
        if load_dry(p, size) {
            return vec4<f32>(0.0, 0.0, 1.0, 1.0);
        }
        let s = load_state(p, size);
        let dry_prev = s.b > 0.5;
        let band = clamp(i32(round(step_u.sim.z)), 1, 4);
        let band_f = f32(band);
        let dirs = array<vec2<i32>, 4>(
            vec2<i32>(-1, 0),
            vec2<i32>( 1, 0),
            vec2<i32>( 0, -1),
            vec2<i32>( 0,  1),
        );
        var adv_w = 0.0;
        var ret_w = 0.0;
        for (var dir_i: i32 = 0; dir_i < 4; dir_i += 1) {
            let dir = dirs[dir_i];
            for (var d: i32 = 1; d <= 4; d += 1) {
                if d > band {
                    break;
                }
                let q = p + dir * d;
                if q.x < 0 || q.y < 0 || q.x >= size.x || q.y >= size.y {
                    break;
                }
                let q_dry_curr = load_dry(q, size);
                let q_dry_prev = load_state(q, size).b > 0.5;
                let w = f32(band + 1 - d) / band_f;
                if q_dry_curr {
                    if !q_dry_prev {
                        adv_w = max(adv_w, w);
                    }
                    break;
                }
                if dry_prev && !q_dry_prev {
                    ret_w = max(ret_w, w);
                    break;
                }
            }
        }
        let amount = step_u.physics.w;
        var impulse = 0.0;
        if adv_w > 0.0 {
            impulse = amount * adv_w;
        } else if dry_prev && ret_w > 0.0 {
            impulse = -amount * ret_w;
        }
        let inv_gamma = 1.0 / max(gamma, 0.001);
        let h_new = clamp(s.r + impulse, -2.0, 2.0);
        let hp_new = clamp(s.g + impulse * inv_gamma, -2.0, 2.0);
        return vec4<f32>(h_new, hp_new, 0.0, 1.0);
    }

    // Mode 2: single damped Verlet wave step with zero-flux dry boundaries.
    let s = load_state(p, size);
    if s.b > 0.5 {
        return vec4<f32>(0.0, 0.0, 1.0, 1.0);
    }
    let h = s.r;
    let hp = s.g;
    let v = h - gamma * hp;
    let w_nb = load_state(p + vec2<i32>(-1, 0), size);
    let e_nb = load_state(p + vec2<i32>( 1, 0), size);
    let n_nb = load_state(p + vec2<i32>( 0, -1), size);
    let s_nb = load_state(p + vec2<i32>( 0,  1), size);

    var lap_h = 0.0;
    var lap_v = 0.0;
    if w_nb.b <= 0.5 {
        lap_h += w_nb.r - h;
        lap_v += (w_nb.r - gamma * w_nb.g) - v;
    }
    if e_nb.b <= 0.5 {
        lap_h += e_nb.r - h;
        lap_v += (e_nb.r - gamma * e_nb.g) - v;
    }
    if n_nb.b <= 0.5 {
        lap_h += n_nb.r - h;
        lap_v += (n_nb.r - gamma * n_nb.g) - v;
    }
    if s_nb.b <= 0.5 {
        lap_h += s_nb.r - h;
        lap_v += (s_nb.r - gamma * s_nb.g) - v;
    }

    let c2 = step_u.physics.x;
    let diff = step_u.physics.z;
    let h_next = clamp(gamma * (h + v) + c2 * lap_h + diff * lap_v, -2.0, 2.0);
    return vec4<f32>(h_next, h, 0.0, 1.0);
}
"#;

/// Native-resolution water display shader: reconstructs smooth C1 surface
/// normals from the wave heightfield via cubic B-spline derivatives, evaluates
/// crossing wavelets analytically per display pixel, and shades sky reflection
/// and glint across the smooth 4-stop colour ramp.
pub const WAVE_DISPLAY_WGSL: &str = r#"
struct WaveDisplay {
    target_size: vec4<f32>,
    rect: vec4<f32>,
    clip: vec4<f32>,
    sim: vec4<f32>,
    ripple_scale: vec4<f32>,
    base: vec4<f32>,
    trough: vec4<f32>,
    swell: vec4<f32>,
    crest: vec4<f32>,
}

@group(0) @binding(0) var<uniform> wave: WaveDisplay;
@group(1) @binding(0) var state_tex: texture_2d<f32>;

struct DisplayOut {
    @builtin(position) position: vec4<f32>,
}

@vertex
fn vs_wave_display(@builtin(vertex_index) index: u32) -> DisplayOut {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let point = mix(wave.rect.xy, wave.rect.zw, corners[index]);
    let ndc_x = point.x / max(wave.target_size.x, 1.0) * 2.0 - 1.0;
    let y_norm = point.y / max(wave.target_size.y, 1.0) * 2.0;
    let ndc_y = select(1.0 - y_norm, y_norm - 1.0, wave.target_size.z > 0.5);
    return DisplayOut(vec4<f32>(ndc_x, ndc_y, 0.0, 1.0));
}

fn srgb_to_linear(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let hi = max((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-10));
    return select(pow(hi, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

fn bspline_w(f: f32) -> vec4<f32> {
    let om = 1.0 - f;
    let f2 = f * f;
    let f3 = f2 * f;
    return vec4<f32>(
        om * om * om / 6.0,
        (3.0 * f3 - 6.0 * f2 + 4.0) / 6.0,
        (-3.0 * f3 + 3.0 * f2 + 3.0 * f + 1.0) / 6.0,
        f3 / 6.0,
    );
}

fn bspline_dw(f: f32) -> vec4<f32> {
    let om = 1.0 - f;
    let f2 = f * f;
    return vec4<f32>(
        -0.5 * om * om,
        1.5 * f2 - 2.0 * f,
        -1.5 * f2 + f + 0.5,
        0.5 * f2,
    );
}

fn ripples(x: f32, y: f32) -> f32 {
    let swell = sin(0.09 * x + 0.26 * y) + 0.7 * cos(0.16 * x - 0.13 * y);
    let wind = y + 1.4 * swell + 0.36 * sin(0.41 * x + 0.18 * y);
    return 0.48 * sin(1.21 * wind + 0.14 * x)
        + 0.32 * sin(1.78 * y - 0.43 * x + swell)
        + 0.20 * cos(2.57 * y + 0.73 * x - wind * 0.32);
}

fn ramp_colour(level: f32) -> vec3<f32> {
    if level <= 256.0 {
        return mix(wave.trough.rgb, wave.base.rgb, clamp(level / 256.0, 0.0, 1.0));
    }
    if level <= 384.0 {
        return mix(wave.base.rgb, wave.swell.rgb, clamp((level - 256.0) / 128.0, 0.0, 1.0));
    }
    return mix(wave.swell.rgb, wave.crest.rgb, clamp((level - 384.0) / 128.0, 0.0, 1.0));
}

@fragment
fn fs_wave_display(input: DisplayOut) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    if any(p < wave.clip.xy) || any(p >= wave.clip.zw) {
        discard;
    }
    let rect_size = max(wave.rect.zw - wave.rect.xy, vec2<f32>(1.0));
    let uv = clamp((p - wave.rect.xy) / rect_size, vec2<f32>(0.0), vec2<f32>(1.0));

    let sim_size_f = max(wave.sim.xy, vec2<f32>(1.0));
    let sim_size = max(vec2<i32>(sim_size_f), vec2<i32>(1));
    let max_c = sim_size - vec2<i32>(1);
    let frac_t = wave.sim.z;
    let grad_scale = wave.sim.w;

    let g = uv * sim_size_f - vec2<f32>(0.5);
    let base_i = vec2<i32>(floor(g));
    let f = g - floor(g);
    let wx = bspline_w(f.x);
    let wy = bspline_w(f.y);
    let dwx = bspline_dw(f.x);
    let dwy = bspline_dw(f.y);

    let center_c = clamp(vec2<i32>(floor(g + vec2<f32>(0.5))), vec2<i32>(0), max_c);
    let center_s = textureLoad(state_tex, center_c, 0);
    let center_h = select(mix(center_s.g, center_s.r, frac_t), 0.0, center_s.b > 0.5);

    var dh_dx = 0.0;
    var dh_dy = 0.0;
    for (var j: i32 = 0; j < 4; j += 1) {
        let wy_j = wy[j];
        let dwy_j = dwy[j];
        var row_h = 0.0;
        var row_dh_dx = 0.0;
        let cy = clamp(base_i.y + j - 1, 0, max_c.y);
        for (var i: i32 = 0; i < 4; i += 1) {
            let cx = clamp(base_i.x + i - 1, 0, max_c.x);
            let s = textureLoad(state_tex, vec2<i32>(cx, cy), 0);
            let h = select(mix(s.g, s.r, frac_t), center_h, s.b > 0.5);
            row_h += wx[i] * h;
            row_dh_dx += dwx[i] * h;
        }
        dh_dx += wy_j * row_dh_dx;
        dh_dy += dwy_j * row_h;
    }

    let dx = -grad_scale * dh_dx;
    let dy = -grad_scale * dh_dy;

    let ref_pos = uv * wave.ripple_scale.xy + vec2<f32>(dx, dy);
    let ripple = ripples(ref_pos.x, ref_pos.y);

    let along = 0.6 * dx + 0.8 * dy;
    let across = 0.8 * dx - 0.6 * dy;
    let slope = dx * dx + dy * dy;
    let facing = along / sqrt(1.0 + slope);
    let offset = along + 0.28 * ripple - 0.76;
    let glint = 1.0 / (1.0 + 12.0 * offset * offset + 1.3 * across * across);
    let sky = 269.0 + 24.0 * ripple + 72.0 * facing;
    let scatter = 47.0 * slope / (1.0 + slope);
    let level = clamp(sky + scatter + 143.0 * glint * glint, 0.0, 512.0);

    let rgb = clamp(ramp_colour(level), vec3<f32>(0.0), vec3<f32>(1.0));
    let alpha = clamp(wave.ripple_scale.z, 0.0, 1.0);
    if wave.target_size.w > 0.5 {
        return vec4<f32>(srgb_to_linear(rgb) * alpha, alpha);
    }
    return vec4<f32>(rgb * alpha, alpha);
}
"#;

fn wave_cache_key(tag: &[u8], source: &str, policy: &ShaderPolicy) -> String {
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

fn compile_wave_shader(
    tag: &[u8],
    source: &str,
    cache: Option<&DiskShaderCache>,
) -> anyhow::Result<CompiledShader> {
    let policy = ShaderPolicy::built_in();
    let key = wave_cache_key(tag, source, &policy);
    if let Some(cache) = cache {
        if let Some(hit) = cache.get_by_storage_key(&key) {
            return Ok(hit.shader);
        }
    }
    let compiled = validate_and_compile_with_policy(source, &policy)
        .context("built-in wave field shader failed validation")?;
    if let Some(cache) = cache {
        let _ = cache.put_by_storage_key(&key, &compiled, None);
    }
    Ok(compiled)
}

/// Validates and translates [`WAVE_STEP_WGSL`] for Tier 2 (SPIR-V) and Tier 1 (GLSL ES 3.00).
pub fn compile_wave_step(cache: Option<&DiskShaderCache>) -> anyhow::Result<CompiledShader> {
    compile_wave_shader(b"seeddesk-wave-step-v1", WAVE_STEP_WGSL, cache)
}

/// Validates and translates [`WAVE_DISPLAY_WGSL`] for Tier 2 (SPIR-V) and Tier 1 (GLSL ES 3.00).
pub fn compile_wave_display(cache: Option<&DiskShaderCache>) -> anyhow::Result<CompiledShader> {
    compile_wave_shader(b"seeddesk-wave-display-v1", WAVE_DISPLAY_WGSL, cache)
}

/// Whether accessibility overrides allow a [`NodeKind::WaveField`] to run.
///
/// Matches [`crate::effects::EffectFamily::Background`] for `protected_wallpaper`:
/// a host-verified status mark or microphone badge keeps the wave underlay
/// running while blocking screen overlays, whereas genuine `screen_effects_off`,
/// `high_contrast`, `reduce_motion`, exclusive planes, and captures strip it.
#[must_use]
pub fn wave_field_allowed(overrides: AccessibilityOverrides) -> bool {
    !overrides.high_contrast
        && !overrides.reduce_motion
        && (!overrides.screen_effects_off || overrides.protected_wallpaper)
}

/// Target simulation grid longest side for the active quality budget and tier.
#[must_use]
pub fn target_sim_side(budget: QualityBudget, is_gpu: bool) -> u32 {
    if !is_gpu {
        return CPU_SIM_SIDE;
    }
    if budget.allow_material_passes && budget.ping_pong_scale >= 0.9 {
        GPU_SIM_SIDE_HIGH
    } else if budget.allow_material_passes {
        GPU_SIM_SIDE_MEDIUM
    } else {
        GPU_SIM_SIDE_LOW
    }
}

/// Simulation grid dimensions for a rendered output extent in physical pixels.
#[must_use]
pub fn grid_size(extent: [u32; 2], target_side: u32) -> [u32; 2] {
    let longest = extent[0].max(extent[1]).max(1);
    let side = target_side.min(longest).max(1);
    let w = ((u64::from(extent[0]) * u64::from(side)) / u64::from(longest)).max(1) as u32;
    let h = ((u64::from(extent[1]) * u64::from(side)) / u64::from(longest)).max(1) as u32;
    [w, h]
}

/// Ratio of the simulation grid's longest edge to [`REF_SIDE`], at least `1.0`
/// so tiny test viewports keep the reference tick rate and gradient scale.
#[must_use]
pub fn sim_scale(sim_size: [u32; 2]) -> f32 {
    let longest = sim_size[0].max(sim_size[1]).max(1) as f32;
    (longest / REF_SIDE).max(1.0)
}

/// Tick frequency scaled with [`sim_scale`] so waves cross the display at the
/// same physical speed regardless of grid resolution while keeping `c <= 0.5`.
#[must_use]
pub fn sim_hz(sim_size: [u32; 2]) -> u64 {
    ((BASE_HZ as f32) * sim_scale(sim_size))
        .round()
        .max(BASE_HZ as f32) as u64
}

/// Maximum PDE substeps integrated in a single frame (~100 ms of simulation);
/// longer gaps retire old waves cleanly in one go.
#[must_use]
pub fn max_steps_for_hz(hz: u64) -> u64 {
    (hz / 10).max(12)
}

/// Absolute simulation tick count for a timestamp in microseconds.
#[must_use]
pub fn tick_of(now_us: u64, hz: u64) -> u64 {
    ((u128::from(now_us) * u128::from(hz)) / u128::from(SECOND_US)) as u64
}

/// Sub-tick interpolation fraction `0..1` for a timestamp in microseconds.
#[must_use]
pub fn fraction_of(now_us: u64, hz: u64) -> f32 {
    let rem = (u128::from(now_us) * u128::from(hz)) % u128::from(SECOND_US);
    (rem as f32) / (SECOND_US as f32)
}

/// Maps one window wall rectangle in `bounds`'s space onto integer simulation
/// grid cell edges `[left, top, right, bottom]` in `0..=sim_size`.
#[must_use]
pub fn wall_cell_rect(bounds: RectF, sim_size: [u32; 2], wall: RectF) -> Option<[u32; 4]> {
    if bounds.width <= 0.0 || bounds.height <= 0.0 || wall.width <= 0.0 || wall.height <= 0.0 {
        return None;
    }
    let map = |value: f32, origin: f32, extent: f32, cells: u32| -> u32 {
        let norm = ((value - origin) / extent).clamp(0.0, 1.0);
        (norm * cells as f32).round().clamp(0.0, cells as f32) as u32
    };
    let left = map(wall.x, bounds.x, bounds.width, sim_size[0]);
    let right = map(wall.right(), bounds.x, bounds.width, sim_size[0]);
    let top = map(wall.y, bounds.y, bounds.height, sim_size[1]);
    let bottom = map(wall.bottom(), bounds.y, bounds.height, sim_size[1]);
    (right > left && bottom > top).then_some([left, top, right, bottom])
}

/// Borrowed view of an active [`NodeKind::WaveField`] visible on a viewport.
#[derive(Clone, Copy, Debug)]
pub struct ActiveWaveField<'a> {
    pub node_id: NodeId,
    pub bounds: RectF,
    pub world_rect: RectF,
    pub clip: [f32; 4],
    pub opacity: f32,
    pub base: ColorRgba,
    pub crest: ColorRgba,
    pub swell: ColorRgba,
    pub trough: ColorRgba,
    pub speed: f32,
    pub damping: f32,
    pub displacement: f32,
    pub walls: &'a [RectF],
}

/// Target physical pixel extent of a wave field's world rectangle.
#[must_use]
pub fn target_extent(world_rect: RectF) -> [u32; 2] {
    [
        world_rect.width.round().max(1.0) as u32,
        world_rect.height.round().max(1.0) as u32,
    ]
}

/// Extracts an [`ActiveWaveField`] view from `node` with `opacity` already
/// adjusted for any enclosing group layers.
#[must_use]
pub fn active_from_node<'a>(
    node: &'a EvaluatedNode,
    viewport: [u32; 2],
    opacity: f32,
) -> Option<ActiveWaveField<'a>> {
    let NodeKind::WaveField {
        bounds,
        base,
        crest,
        swell,
        trough,
        speed,
        damping,
        displacement,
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
    Some(ActiveWaveField {
        node_id: node.id,
        bounds: *bounds,
        world_rect,
        clip,
        opacity: opacity.clamp(0.0, 1.0),
        base: *base,
        crest: *crest,
        swell: *swell,
        trough: *trough,
        speed: *speed,
        damping: *damping,
        displacement: *displacement,
        walls,
    })
}

/// Returns the active wave-field node intersecting `viewport`, if any and if
/// allowed by `overrides`.
#[must_use]
pub fn active_wave_field<'a>(
    nodes: &'a [EvaluatedNode],
    viewport: [u32; 2],
    overrides: AccessibilityOverrides,
) -> Option<ActiveWaveField<'a>> {
    if !wave_field_allowed(overrides) {
        return None;
    }
    for node in nodes {
        if let Some(active) = active_from_node(node, viewport, node.effective_opacity) {
            return Some(active);
        }
    }
    None
}

/// Per-render-target wall & clock tracker deciding what simulation work one
/// frame requires and whether the basin is still animating or has settled.
#[derive(Clone, Debug)]
pub struct WaveClock {
    node_id: NodeId,
    bounds: RectF,
    sim_size: [u32; 2],
    /// Mapped integer wall rectangles `[left, top, right, bottom]` from the
    /// last frame, so sub-cell jitter that does not move any grid edge never
    /// triggers spurious wave impulses or GPU passes.
    wall_cells: Vec<[u32; 4]>,
    sample_us: u64,
    tick: u64,
    last_move: Option<u64>,
}

/// Exact sequence of GPU/CPU simulation operations planned for one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct WaveUpdatePlan {
    /// The [`NodeKind::WaveField`] node this plan belongs to on this target.
    pub node_id: NodeId,
    pub sim_size: [u32; 2],
    pub hz: u64,
    /// Clear/initialize the simulation textures with the current wall mask.
    pub init: bool,
    /// Number of damped Verlet wave steps to run *before* applying new walls.
    pub steps_before_walls: u32,
    /// Clear waves to flat water before applying new walls (decayed or long gap).
    pub reset_before_walls: bool,
    /// Rasterize new `wall_cells` into the mask and run one displace pass.
    pub displace: bool,
    /// Mapped integer cell rectangles `[left, top, right, bottom]` for wall rasterization.
    pub wall_cells: Vec<[u32; 4]>,
    /// Sub-tick interpolation fraction `0..1` for the display shader.
    pub fraction: f32,
    /// Whether waves remain active after this frame (so the next refresh must draw).
    pub active_after: bool,
}

impl WaveClock {
    /// Whether this target currently has moving waves that must advance on the
    /// next refresh (or draw one final settled frame).
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.last_move.is_some()
    }

    /// Maps `walls` to sorted cell rects and checks whether the entire grid is dry.
    fn map_walls(bounds: RectF, sim_size: [u32; 2], walls: &[RectF]) -> (Vec<[u32; 4]>, bool) {
        let mut cells: Vec<[u32; 4]> = walls
            .iter()
            .filter_map(|&w| wall_cell_rect(bounds, sim_size, w))
            .collect();
        cells.sort_unstable();
        cells.dedup();
        let all_dry = cells
            .iter()
            .any(|&[l, t, r, b]| l == 0 && t == 0 && r >= sim_size[0] && b >= sim_size[1]);
        (cells, all_dry)
    }

    /// Advances or initializes the clock for `active` at `present_time_ns` and
    /// returns the exact simulation plan for this frame.
    pub fn advance(
        slot: &mut Option<Self>,
        active: &ActiveWaveField<'_>,
        sim_size: [u32; 2],
        present_time_ns: u64,
    ) -> WaveUpdatePlan {
        let now_us = present_time_ns / 1_000;
        let hz = sim_hz(sim_size);
        let target = tick_of(now_us, hz);
        let fraction = fraction_of(now_us, hz);
        let (wall_cells, all_dry) = Self::map_walls(active.bounds, sim_size, active.walls);

        let compatible = slot.as_ref().is_some_and(|s| {
            s.node_id == active.node_id && s.bounds == active.bounds && s.sim_size == sim_size
        });
        if !compatible {
            *slot = Some(Self {
                node_id: active.node_id,
                bounds: active.bounds,
                sim_size,
                wall_cells: wall_cells.clone(),
                sample_us: now_us,
                tick: target,
                last_move: None,
            });
            return WaveUpdatePlan {
                node_id: active.node_id,
                sim_size,
                hz,
                init: true,
                steps_before_walls: 0,
                reset_before_walls: false,
                displace: false,
                wall_cells,
                fraction: 0.0,
                active_after: false,
            };
        }

        let state = slot.as_mut().expect("compatible slot present");
        let walls_changed = wall_cells != state.wall_cells;
        if now_us == state.sample_us && !walls_changed {
            return WaveUpdatePlan {
                node_id: active.node_id,
                sim_size,
                hz,
                init: false,
                steps_before_walls: 0,
                reset_before_walls: false,
                displace: false,
                wall_cells,
                fraction: if state.last_move.is_some() {
                    fraction
                } else {
                    0.0
                },
                active_after: state.last_move.is_some(),
            };
        }

        state.sample_us = now_us;
        let steps = target.saturating_sub(state.tick);
        let max_steps = max_steps_for_hz(hz);
        let mut steps_before_walls = 0u32;
        let mut reset_before_walls = false;

        if let Some(last) = state.last_move {
            if target < state.tick
                || steps > max_steps
                || (target - last) as f32 * active.damping >= 6.0 * hz as f32
            {
                reset_before_walls = true;
                state.last_move = None;
            } else {
                steps_before_walls = steps as u32;
            }
        }
        state.tick = target;

        let mut displace = false;
        if walls_changed {
            state.wall_cells = wall_cells.clone();
            displace = true;
            if all_dry {
                state.last_move = None;
            } else {
                state.last_move = Some(target);
            }
        }

        let active_after = state.last_move.is_some();
        WaveUpdatePlan {
            node_id: active.node_id,
            sim_size,
            hz,
            init: false,
            steps_before_walls,
            reset_before_walls,
            displace,
            wall_cells,
            fraction: if active_after { fraction } else { 0.0 },
            active_after,
        }
    }
}

/// Builds the step uniform for one GPU simulation pass (`mode`: `STEP_MODE_*`).
#[must_use]
pub fn step_uniform(
    sim_size: [u32; 2],
    hz: u64,
    active: &ActiveWaveField<'_>,
    mode: f32,
) -> WaveFieldStepUniform {
    let scale = sim_scale(sim_size);
    let band = scale.round().clamp(1.0, 4.0);
    let c = active.speed / (BASE_HZ as f32);
    let gamma = (-active.damping / (hz as f32)).exp();
    WaveFieldStepUniform {
        sim: [sim_size[0] as f32, sim_size[1] as f32, band, mode],
        physics: [c * c, gamma, DIFFUSION, active.displacement],
    }
}

/// Builds the display uniform for [`WAVE_DISPLAY_WGSL`].
#[must_use]
pub fn display_uniform(
    viewport: [u32; 2],
    use_fp16: bool,
    active: &ActiveWaveField<'_>,
    sim_size: [u32; 2],
    fraction: f32,
) -> WaveFieldDisplayUniform {
    let scale = sim_scale(sim_size);
    let longest_sim = sim_size[0].max(sim_size[1]).max(1) as f32;
    let ref_factor = REF_SIDE / longest_sim;
    let ref_w = sim_size[0] as f32 * ref_factor;
    let ref_h = sim_size[1] as f32 * ref_factor;
    WaveFieldDisplayUniform {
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
        sim: [
            sim_size[0] as f32,
            sim_size[1] as f32,
            fraction,
            7.0 * scale,
        ],
        ripple_scale: [ref_w, ref_h, active.opacity, 0.0],
        base: [active.base.0[0], active.base.0[1], active.base.0[2], 1.0],
        trough: [
            active.trough.0[0],
            active.trough.0[1],
            active.trough.0[2],
            1.0,
        ],
        swell: [active.swell.0[0], active.swell.0[1], active.swell.0[2], 1.0],
        crest: [active.crest.0[0], active.crest.0[1], active.crest.0[2], 1.0],
    }
}

/// CPU mirror of the GPU wave simulation and cubic B-spline shading.
///
/// Used by Tier 0 (CPU software rendering), as a fallback for Tier 1 GLES 3
/// contexts lacking floating-point FBO support, and by deterministic physics
/// and tier-parity tests.
#[derive(Clone, Debug)]
pub struct WaveSim {
    pub width: u32,
    pub height: u32,
    /// Interleaved `(h_curr, h_prev, dry, 1.0)` matching the GPU `RGBA32F` layout.
    pub state: Vec<[f32; 4]>,
    scratch: Vec<[f32; 4]>,
    dry_mask: Vec<bool>,
}

impl WaveSim {
    /// Allocates a flat basin of `sim_size` cells with `wall_cells` marked dry.
    #[must_use]
    pub fn new(sim_size: [u32; 2], wall_cells: &[[u32; 4]]) -> Self {
        let count = (sim_size[0] as usize) * (sim_size[1] as usize);
        let mut sim = Self {
            width: sim_size[0],
            height: sim_size[1],
            state: vec![[0.0, 0.0, 0.0, 1.0]; count],
            scratch: vec![[0.0, 0.0, 0.0, 1.0]; count],
            dry_mask: vec![false; count],
        };
        sim.rasterize_mask(wall_cells);
        sim.init_from_mask();
        sim
    }

    /// Executes `plan` on this CPU simulation, reallocating if `sim_size` changed.
    pub fn apply_plan(&mut self, plan: &WaveUpdatePlan, active: &ActiveWaveField<'_>) {
        if [self.width, self.height] != plan.sim_size || plan.init {
            *self = Self::new(plan.sim_size, &plan.wall_cells);
            return;
        }
        let scale = sim_scale(plan.sim_size);
        let band = scale.round().clamp(1.0, 4.0) as i32;
        let c = active.speed / (BASE_HZ as f32);
        let c2 = c * c;
        let gamma = (-active.damping / (plan.hz as f32)).exp();

        if plan.reset_before_walls {
            self.clear_waves();
        } else {
            for _ in 0..plan.steps_before_walls {
                self.step_once(c2, gamma, DIFFUSION);
            }
        }
        if plan.displace {
            self.rasterize_mask(&plan.wall_cells);
            self.displace_once(band, active.displacement, gamma);
        }
    }

    fn rasterize_mask(&mut self, wall_cells: &[[u32; 4]]) {
        let w = self.width as usize;
        let h = self.height as usize;
        let stride = w + 1;
        let mut cov = vec![0i32; stride * (h + 1)];
        for &[l, t, r, b] in wall_cells {
            let l = (l as usize).min(w);
            let r = (r as usize).min(w);
            let t = (t as usize).min(h);
            let b = (b as usize).min(h);
            cov[t * stride + l] += 1;
            cov[b * stride + r] += 1;
            cov[t * stride + r] -= 1;
            cov[b * stride + l] -= 1;
        }
        for y in 0..h {
            let mut row = 0;
            for x in 0..w {
                let ci = y * stride + x;
                row += cov[ci];
                cov[ci] = row + if y == 0 { 0 } else { cov[ci - stride] };
                self.dry_mask[y * w + x] = cov[ci] > 0;
            }
        }
    }

    fn init_from_mask(&mut self) {
        for (cell, &dry) in self.state.iter_mut().zip(&self.dry_mask) {
            *cell = [0.0, 0.0, if dry { 1.0 } else { 0.0 }, 1.0];
        }
    }

    fn clear_waves(&mut self) {
        for cell in &mut self.state {
            cell[0] = 0.0;
            cell[1] = 0.0;
            cell[3] = 1.0;
        }
    }

    fn displace_once(&mut self, band: i32, amount: f32, gamma: f32) {
        let w = self.width as i32;
        let h = self.height as i32;
        let wu = self.width as usize;
        let inv_gamma = 1.0 / gamma.max(0.001);
        let band_f = band as f32;
        let dirs = [(-1, 0), (1, 0), (0, -1), (0, 1)];

        for y in 0..h {
            for x in 0..w {
                let idx = y as usize * wu + x as usize;
                if self.dry_mask[idx] {
                    self.scratch[idx] = [0.0, 0.0, 1.0, 1.0];
                    continue;
                }
                let s = self.state[idx];
                let dry_prev = s[2] > 0.5;
                let mut adv_w = 0.0f32;
                let mut ret_w = 0.0f32;
                for &(dx, dy) in &dirs {
                    for d in 1..=band {
                        let qx = x + dx * d;
                        let qy = y + dy * d;
                        if qx < 0 || qy < 0 || qx >= w || qy >= h {
                            break;
                        }
                        let qidx = qy as usize * wu + qx as usize;
                        let q_dry_curr = self.dry_mask[qidx];
                        let q_dry_prev = self.state[qidx][2] > 0.5;
                        let weight = (band + 1 - d) as f32 / band_f;
                        if q_dry_curr {
                            if !q_dry_prev {
                                adv_w = adv_w.max(weight);
                            }
                            break;
                        }
                        if dry_prev && !q_dry_prev {
                            ret_w = ret_w.max(weight);
                            break;
                        }
                    }
                }
                let impulse = if adv_w > 0.0 {
                    amount * adv_w
                } else if dry_prev && ret_w > 0.0 {
                    -amount * ret_w
                } else {
                    0.0
                };
                let h_new = (s[0] + impulse).clamp(-2.0, 2.0);
                let hp_new = (s[1] + impulse * inv_gamma).clamp(-2.0, 2.0);
                self.scratch[idx] = [h_new, hp_new, 0.0, 1.0];
            }
        }
        std::mem::swap(&mut self.state, &mut self.scratch);
    }

    fn step_once(&mut self, c2: f32, gamma: f32, diffusion: f32) {
        let w = self.width as usize;
        let h = self.height as usize;
        for y in 0..h {
            let y_up = y.saturating_sub(1);
            let y_dn = (y + 1).min(h - 1);
            for x in 0..w {
                let idx = y * w + x;
                let s = self.state[idx];
                if s[2] > 0.5 {
                    self.scratch[idx] = [0.0, 0.0, 1.0, 1.0];
                    continue;
                }
                let cur = s[0];
                let prev = s[1];
                let v = cur - gamma * prev;
                let x_lt = x.saturating_sub(1);
                let x_rt = (x + 1).min(w - 1);
                let neighbours = [
                    self.state[y * w + x_lt],
                    self.state[y * w + x_rt],
                    self.state[y_up * w + x],
                    self.state[y_dn * w + x],
                ];
                let mut lap_h = 0.0f32;
                let mut lap_v = 0.0f32;
                for nb in neighbours {
                    if nb[2] <= 0.5 {
                        lap_h += nb[0] - cur;
                        lap_v += (nb[0] - gamma * nb[1]) - v;
                    }
                }
                let h_next = (gamma * (cur + v) + c2 * lap_h + diffusion * lap_v).clamp(-2.0, 2.0);
                self.scratch[idx] = [h_next, cur, 0.0, 1.0];
            }
        }
        std::mem::swap(&mut self.state, &mut self.scratch);
    }

    /// Evaluates the straight sRGB RGBA colour of one pixel centre `(px, py)` in
    /// target coordinates, matching [`WAVE_DISPLAY_WGSL`].
    #[must_use]
    pub fn shade_pixel(&self, uniform: &WaveFieldDisplayUniform, px: f32, py: f32) -> [f32; 4] {
        let rw = (uniform.rect[2] - uniform.rect[0]).max(1.0);
        let rh = (uniform.rect[3] - uniform.rect[1]).max(1.0);
        let uv_x = ((px - uniform.rect[0]) / rw).clamp(0.0, 1.0);
        let uv_y = ((py - uniform.rect[1]) / rh).clamp(0.0, 1.0);

        let sw = self.width as i32;
        let sh = self.height as i32;
        let max_x = (sw - 1).max(0);
        let max_y = (sh - 1).max(0);
        let frac_t = uniform.sim[2];
        let grad_scale = uniform.sim[3];

        let gx = uv_x * self.width as f32 - 0.5;
        let gy = uv_y * self.height as f32 - 0.5;
        let bx = gx.floor() as i32;
        let by = gy.floor() as i32;
        let fx = gx - gx.floor();
        let fy = gy - gy.floor();
        let wx = bspline_w(fx);
        let wy = bspline_w(fy);
        let dwx = bspline_dw(fx);
        let dwy = bspline_dw(fy);

        let ccx = (gx + 0.5).floor() as i32;
        let ccy = (gy + 0.5).floor() as i32;
        let center_s = self.state
            [ccy.clamp(0, max_y) as usize * self.width as usize + ccx.clamp(0, max_x) as usize];
        let center_h = if center_s[2] > 0.5 {
            0.0
        } else {
            center_s[1] + frac_t * (center_s[0] - center_s[1])
        };

        let mut dh_dx = 0.0f32;
        let mut dh_dy = 0.0f32;
        for j in 0..4 {
            let cy = (by + j - 1).clamp(0, max_y) as usize;
            let mut row_h = 0.0f32;
            let mut row_dh_dx = 0.0f32;
            for i in 0..4 {
                let cx = (bx + i - 1).clamp(0, max_x) as usize;
                let s = self.state[cy * self.width as usize + cx];
                let h = if s[2] > 0.5 {
                    center_h
                } else {
                    s[1] + frac_t * (s[0] - s[1])
                };
                row_h += wx[i as usize] * h;
                row_dh_dx += dwx[i as usize] * h;
            }
            dh_dx += wy[j as usize] * row_dh_dx;
            dh_dy += dwy[j as usize] * row_h;
        }

        let dx = -grad_scale * dh_dx;
        let dy = -grad_scale * dh_dy;

        let rx = uv_x * uniform.ripple_scale[0] + dx;
        let ry = uv_y * uniform.ripple_scale[1] + dy;
        let ripple = eval_ripples(rx, ry);

        let along = 0.6 * dx + 0.8 * dy;
        let across = 0.8 * dx - 0.6 * dy;
        let slope = dx * dx + dy * dy;
        let facing = along / (1.0 + slope).sqrt();
        let offset = along + 0.28 * ripple - 0.76;
        let glint = 1.0 / (1.0 + 12.0 * offset * offset + 1.3 * across * across);
        let sky = 269.0 + 24.0 * ripple + 72.0 * facing;
        let scatter = 47.0 * slope / (1.0 + slope);
        let level = (sky + scatter + 143.0 * glint * glint).clamp(0.0, 512.0);

        let rgb = eval_ramp(
            level,
            uniform.trough,
            uniform.base,
            uniform.swell,
            uniform.crest,
        );
        [
            rgb[0].clamp(0.0, 1.0),
            rgb[1].clamp(0.0, 1.0),
            rgb[2].clamp(0.0, 1.0),
            uniform.ripple_scale[2].clamp(0.0, 1.0),
        ]
    }

    /// Current height of cell `(x, y)` for physics verification.
    #[cfg(test)]
    pub(crate) fn level(&self, x: u32, y: u32) -> f32 {
        self.state[y as usize * self.width as usize + x as usize][0]
    }
}

fn bspline_w(f: f32) -> [f32; 4] {
    let om = 1.0 - f;
    let f2 = f * f;
    let f3 = f2 * f;
    [
        om * om * om / 6.0,
        (3.0 * f3 - 6.0 * f2 + 4.0) / 6.0,
        (-3.0 * f3 + 3.0 * f2 + 3.0 * f + 1.0) / 6.0,
        f3 / 6.0,
    ]
}

fn bspline_dw(f: f32) -> [f32; 4] {
    let om = 1.0 - f;
    let f2 = f * f;
    [
        -0.5 * om * om,
        1.5 * f2 - 2.0 * f,
        -1.5 * f2 + f + 0.5,
        0.5 * f2,
    ]
}

fn eval_ripples(x: f32, y: f32) -> f32 {
    let swell = (0.09 * x + 0.26 * y).sin() + 0.7 * (0.16 * x - 0.13 * y).cos();
    let wind = y + 1.4 * swell + 0.36 * (0.41 * x + 0.18 * y).sin();
    0.48 * (1.21 * wind + 0.14 * x).sin()
        + 0.32 * (1.78 * y - 0.43 * x + swell).sin()
        + 0.20 * (2.57 * y + 0.73 * x - wind * 0.32).cos()
}

fn eval_ramp(
    level: f32,
    trough: [f32; 4],
    base: [f32; 4],
    swell: [f32; 4],
    crest: [f32; 4],
) -> [f32; 3] {
    let mix3 = |a: [f32; 4], b: [f32; 4], t: f32| {
        let t = t.clamp(0.0, 1.0);
        [
            a[0] + t * (b[0] - a[0]),
            a[1] + t * (b[1] - a[1]),
            a[2] + t * (b[2] - a[2]),
        ]
    };
    if level <= 256.0 {
        mix3(trough, base, level / 256.0)
    } else if level <= 384.0 {
        mix3(base, swell, (level - 256.0) / 128.0)
    } else {
        mix3(swell, crest, (level - 384.0) / 128.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_active(bounds: RectF, walls: &[RectF]) -> ActiveWaveField<'_> {
        ActiveWaveField {
            node_id: NodeId(7),
            bounds,
            world_rect: bounds,
            clip: [0.0, 0.0, bounds.width, bounds.height],
            opacity: 1.0,
            base: ColorRgba([0.03, 0.1, 0.2, 1.0]),
            crest: ColorRgba([0.58, 0.8, 0.82, 1.0]),
            swell: ColorRgba([0.15, 0.4, 0.5, 1.0]),
            trough: ColorRgba([0.0, 0.05, 0.14, 1.0]),
            speed: 60.0,
            damping: 1.0,
            displacement: 0.4,
            walls,
        }
    }

    #[test]
    fn wave_shaders_validate_and_translate_for_vulkan_and_gles3() {
        let step = compile_wave_step(None).expect("wave step shader validates");
        assert!(!step.spirv.is_empty());
        assert_eq!(step.glsl_es.len(), 2);

        let display = compile_wave_display(None).expect("wave display shader validates");
        assert!(!display.spirv.is_empty());
        assert_eq!(display.glsl_es.len(), 2);
    }

    #[test]
    fn cpu_wave_sim_reflects_diffracts_superposes_and_conserves_damped_volume() {
        let bounds = RectF::new(0.0, 0.0, 80.0, 48.0);
        let launch = RectF::new(4.0, 14.0, 11.0, 20.0);
        let closed = RectF::new(33.0, 0.0, 4.0, 48.0);
        let short = RectF::new(33.0, 15.0, 4.0, 18.0);
        let sim_size = [80, 48];

        let mut free_clock = None;
        let mut barrier_clock = None;
        let mut gap_clock = None;
        let mut free_sim = WaveSim::new(sim_size, &[]);
        let mut barrier_sim = WaveSim::new(sim_size, &[]);
        let mut gap_sim = WaveSim::new(sim_size, &[]);

        // Frame 0: establish initial walls (no impulse yet).
        let closed_only = [closed];
        let short_only = [short];
        let init_free = sample_active(bounds, &[]);
        let init_bar = sample_active(bounds, &closed_only);
        let init_gap = sample_active(bounds, &short_only);
        free_sim.apply_plan(
            &WaveClock::advance(&mut free_clock, &init_free, sim_size, 0),
            &init_free,
        );
        barrier_sim.apply_plan(
            &WaveClock::advance(&mut barrier_clock, &init_bar, sim_size, 0),
            &init_bar,
        );
        gap_sim.apply_plan(
            &WaveClock::advance(&mut gap_clock, &init_gap, sim_size, 0),
            &init_gap,
        );

        let mut reflected = 0.0f32;
        let mut behind = 0.0f32;
        let wf = [launch];
        let wb = [launch, closed];
        let wg = [launch, short];
        let af = sample_active(bounds, &wf);
        let ab = sample_active(bounds, &wb);
        let ag = sample_active(bounds, &wg);

        for frame in 0..=72u64 {
            let now_ns = frame * 10_000_000;
            free_sim.apply_plan(
                &WaveClock::advance(&mut free_clock, &af, sim_size, now_ns),
                &af,
            );
            barrier_sim.apply_plan(
                &WaveClock::advance(&mut barrier_clock, &ab, sim_size, now_ns),
                &ab,
            );
            gap_sim.apply_plan(
                &WaveClock::advance(&mut gap_clock, &ag, sim_size, now_ns),
                &ag,
            );
            assert_eq!(barrier_sim.level(38, 24), 0.0);
            if frame == 0 {
                assert_eq!(free_sim.level(15, 24), af.displacement);
                assert_eq!(free_sim.level(19, 24), 0.0);
            }
            if frame > 38 {
                reflected =
                    reflected.max((free_sim.level(26, 24) - barrier_sim.level(26, 24)).abs());
                behind = behind.max(gap_sim.level(38, 24).abs());
            }
        }
        assert!(reflected > 0.005, "full wall reflects wave: {reflected}");
        assert!(behind > 0.001, "waves diffract around short wall: {behind}");
        assert_eq!(gap_sim.level(35, 24), 0.0);
        assert!((gap_sim.level(38, 23) - gap_sim.level(38, 24)).abs() < 0.001);

        // Total water volume decays strictly by damping after a single impulse.
        let total: f32 = (0..48)
            .flat_map(|y| (0..80).map(move |x| (x, y)))
            .map(|(x, y)| barrier_sim.level(x, y))
            .sum();
        let displaced = (11.0 + 20.0) * 2.0 * ab.displacement;
        let expected = displaced * (-86.0f32 / 120.0).exp();
        assert!(
            (total - expected).abs() < 0.01,
            "damped volume {total} vs expected {expected}"
        );
    }

    #[test]
    fn wave_clock_is_refresh_independent_and_settles_to_idle() {
        let bounds = RectF::new(0.0, 0.0, 1920.0, 1080.0);
        let wall = RectF::new(100.0, 120.0, 400.0, 300.0);
        let sim_size = grid_size([1920, 1080], GPU_SIM_SIDE_HIGH);
        assert_eq!(sim_size, [800, 450]);
        assert_eq!(sim_hz(sim_size), 600);

        let mut slow_clock = None;
        let mut fast_clock = None;
        let wall_only = [wall];
        let empty = sample_active(bounds, &[]);
        let moved = sample_active(bounds, &wall_only);

        let p0 = WaveClock::advance(&mut slow_clock, &empty, sim_size, 0);
        assert!(p0.init && !p0.active_after);
        WaveClock::advance(&mut fast_clock, &empty, sim_size, 0);

        // Trigger displacement at t = 0 on both clocks.
        let p_slow = WaveClock::advance(&mut slow_clock, &moved, sim_size, 0);
        let p_fast = WaveClock::advance(&mut fast_clock, &moved, sim_size, 0);
        assert!(p_slow.displace && p_slow.active_after);
        assert!(p_fast.displace && p_fast.active_after);

        // Advance to 340 ms at 50 Hz vs 200 Hz: total ticks must match identically.
        let mut slow_ticks = 0u32;
        let mut fast_ticks = 0u32;
        for step in 1..=17u64 {
            slow_ticks += WaveClock::advance(&mut slow_clock, &moved, sim_size, step * 20_000_000)
                .steps_before_walls;
        }
        for step in 1..=68u64 {
            fast_ticks += WaveClock::advance(&mut fast_clock, &moved, sim_size, step * 5_000_000)
                .steps_before_walls;
        }
        assert_eq!(slow_ticks, fast_ticks);
        assert_eq!(slow_ticks, 204);

        // Past 6 / damping seconds, the basin settles and stops requesting frames.
        let settle = WaveClock::advance(&mut fast_clock, &moved, sim_size, 7_000_000_000);
        assert!(settle.reset_before_walls);
        assert!(!settle.active_after);
        assert!(!fast_clock.as_ref().unwrap().is_active());
    }

    #[test]
    fn wave_shading_interpolates_subtick_and_honors_accessibility_overrides() {
        let bounds = RectF::new(0.0, 0.0, 160.0, 90.0);
        let wall = RectF::new(40.0, 25.0, 24.0, 24.0);
        let sim_size = [160, 90];
        let mut clock = None;
        let mut sim = WaveSim::new(sim_size, &[]);
        let wall_only = [wall];
        let empty = sample_active(bounds, &[]);
        let moved = sample_active(bounds, &wall_only);
        sim.apply_plan(&WaveClock::advance(&mut clock, &empty, sim_size, 0), &empty);
        sim.apply_plan(&WaveClock::advance(&mut clock, &moved, sim_size, 0), &moved);
        let step = WaveClock::advance(&mut clock, &moved, sim_size, 25_000_000);
        sim.apply_plan(&step, &moved);

        let u0 = display_uniform([160, 90], false, &moved, sim_size, 0.0);
        let u1 = display_uniform([160, 90], false, &moved, sim_size, 0.5);
        let mut diff = 0.0f32;
        for y in 20..55 {
            for x in 60..85 {
                let a = sim.shade_pixel(&u0, x as f32 + 0.5, y as f32 + 0.5);
                let b = sim.shade_pixel(&u1, x as f32 + 0.5, y as f32 + 0.5);
                for c in 0..3 {
                    diff = diff.max((a[c] - b[c]).abs());
                }
            }
        }
        assert!(
            diff > 0.002,
            "sub-tick fraction changes shaded water: {diff}"
        );

        let normal = AccessibilityOverrides::default();
        assert!(wave_field_allowed(normal));
        assert!(!wave_field_allowed(AccessibilityOverrides {
            reduce_motion: true,
            ..normal
        }));
        assert!(!wave_field_allowed(AccessibilityOverrides {
            high_contrast: true,
            ..normal
        }));
        assert!(!wave_field_allowed(AccessibilityOverrides {
            screen_effects_off: true,
            ..normal
        }));
        assert!(wave_field_allowed(AccessibilityOverrides {
            screen_effects_off: true,
            protected_wallpaper: true,
            ..normal
        }));
    }
}
