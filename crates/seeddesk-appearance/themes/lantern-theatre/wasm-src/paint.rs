//! Cut-paper shadow-theatre renderer for Lantern Theatre on `DecorationLayer::Background`.
//!
//! Renders the complete layered paper stage:
//! 1. Sunset-lake backcloth (stepped sky/water gradients, glowing three-ring paper sun,
//!    tapered dusk clouds, three backlit hill ranges, sun glade, lake ripples, far reed
//!    banks, and dark front shore with grass tufts).
//! 2. Stationary stage wings (six hanging paper lanterns with warm glows, bamboo ribs,
//!    and tassels; foreground sedge/bulrush framing; reflected water depth glints).
//! 3. Articulated paper-cut heron shadow puppet with brass pins, bowed neck, layered
//!    folded wings, pitching head and beak, and waterline foot ripples.
//!
//! Every `VectorPath` is partitioned or bounded to stay well below `MAX_VECTOR_TILE_DIMENSION`
//! (2048 device px) even at 3x HiDPI on 2560x1440, every stroke uses `LineJoin::Bevel`, and
//! total scene overdraw stays comfortably within `SANDBOX_FRAME_FILL_OUTPUTS` (6 outputs).

use seeddesk_theme_kit::geom2d::ellipse;
use seeddesk_theme_kit::math::{clamp, clamp01, floor, lerp, sin, sin_cos, sqrt};
use seeddesk_theme_sdk::{
    emit_rect, emit_sdf_box, rgba_u32, scale_factor, DecorationLayer, LineCap, LineJoin, PathStyle,
    Rect, Stroke, VectorPathBuilder,
};

use crate::rig::{Pose, V};

const LAYER: DecorationLayer = DecorationLayer::Background;

/// Design horizon height in 720-unit stage coordinates (matching `cloth.rs`).
const HORIZON_UNIT: f32 = 382.0;
const SUN_X_FRAC: f32 = 904.0 / 1280.0;
const SUN_Y_UNIT: f32 = 277.0;

/// Maximum logical width of any scenic vector chunk (hills, shore, clouds, banks)
/// so every vector tile stays <= 1500 device px even at 3x HiDPI on 2560x1440.
const MAX_CHUNK_LOGICAL: f32 = 460.0;

/// Maximum logical stage scale for the heron, hanging lanterns, and foreground wings.
pub const MAX_STAGE_SCALE: f32 = 1.55;

/// Path builder scratch size (well within `MAX_SANDBOX_VECTOR_PATH_COMMANDS = 128`).
pub type PathScratch = VectorPathBuilder<96>;

/// An opaque RGB pigment from Lantern Theatre's eight-colour paper palette.
#[derive(Clone, Copy)]
struct Ink([u8; 3]);

impl Ink {
    fn mix(self, other: Self, t: f32) -> Self {
        let t = clamp01(t);
        let blend =
            |a: u8, b: u8| -> u8 { clamp(lerp(a as f32, b as f32, t) + 0.5, 0.0, 255.0) as u8 };
        Self([
            blend(self.0[0], other.0[0]),
            blend(self.0[1], other.0[1]),
            blend(self.0[2], other.0[2]),
        ])
    }

    const fn packed(self, alpha: u8) -> u32 {
        rgba_u32(self.0[0], self.0[1], self.0[2], alpha)
    }

    fn rgba(self, alpha: f32) -> [f32; 4] {
        let inv = 1.0 / 255.0;
        [
            self.0[0] as f32 * inv,
            self.0[1] as f32 * inv,
            self.0[2] as f32 * inv,
            clamp01(alpha),
        ]
    }
}

// Lantern Theatre's eight paper-cut colours from `lantern-theatre.json`:
// ink, dusk, amber, sun, hill, paper, shade, trim.
const INK: Ink = Ink([0x20, 0x15, 0x2e]);
const DUSK: Ink = Ink([0x62, 0x33, 0x52]);
const AMBER: Ink = Ink([0xf8, 0x9a, 0x51]);
const SUN: Ink = Ink([0xff, 0xe5, 0x96]);
const HILL: Ink = Ink([0xa5, 0x4c, 0x55]);
const PAPER: Ink = Ink([0xff, 0xf4, 0xd5]);
const SHADE: Ink = Ink([0xbf, 0x8d, 0x88]);
const TRIM: Ink = Ink([0xf8, 0x82, 0x34]);

/// Logical scale of the puppet and foreground stage wings for an output of `(vw, vh)`.
#[inline]
pub fn stage_scale(vw: f32, vh: f32) -> f32 {
    (vw / 1060.0).min(vh / 720.0).min(MAX_STAGE_SCALE)
}

/// Deterministic lattice noise in `[-1.0, 1.0]`, matching `scenery::lattice`.
fn lattice(x: i32, y: i32, seed: u32) -> f32 {
    let mut n = (x as u32).wrapping_mul(0x9e37_79b1)
        ^ (y as u32).wrapping_mul(0x85eb_ca77)
        ^ seed.wrapping_mul(0xc2b2_ae3d);
    n = (n ^ (n >> 15)).wrapping_mul(0x2c1b_3c6d);
    n = (n ^ (n >> 12)).wrapping_mul(0x297a_2d39);
    (n ^ (n >> 15)) as f32 / (u32::MAX / 2) as f32 - 1.0
}

fn smooth01(t: f32) -> f32 {
    let t = clamp01(t);
    t * t * (3.0 - 2.0 * t)
}

/// 1D gradient noise in `[-1.0, 1.0]`, matching `scenery::wander`.
fn wander(x: f32, seed: u32) -> f32 {
    let cell = floor(x);
    let t = x - cell;
    let i = cell as i32;
    let a = lattice(i, 0, seed) * t;
    let b = lattice(i + 1, 0, seed) * (t - 1.0);
    2.0 * (a + (b - a) * smooth01(t))
}

fn sky_color(y_unit: f32) -> Ink {
    let sample = |y: f32| {
        if y < 143.0 {
            DUSK.mix(HILL, y / 143.0)
        } else {
            HILL.mix(AMBER, (y - 143.0) / 185.0)
        }
    };
    let a = sample(y_unit - 16.0);
    let b = sample(y_unit);
    let c = sample(y_unit + 16.0);
    a.mix(c, 0.5).mix(b, 0.5)
}

fn water_color(y_unit: f32) -> Ink {
    let sample = |y: f32| {
        if y < 550.0 {
            HILL.mix(AMBER, (y - HORIZON_UNIT) / 130.0)
        } else {
            AMBER.mix(DUSK, (y - 550.0) / 149.0)
        }
    };
    let base = sample(y_unit - 12.0)
        .mix(sample(y_unit + 12.0), 0.5)
        .mix(sample(y_unit), 0.5);
    let mist = 0.28 * (1.0 - clamp01((y_unit - HORIZON_UNIT) / 14.0));
    base.mix(AMBER.mix(SUN, 0.2), mist)
}

/// Evaluates the exact height (in 720-units) of hill range `range_idx` at logical `x`.
fn hill_y_unit(range_idx: usize, x_logical: f32, vw: f32, unit: f32) -> f32 {
    let across = (x_logical - vw * 0.5) / unit + 640.0;
    let t = across / 147.0 + range_idx as f32 * 2.5;
    let (s1, _) = sin_cos(t);
    let (_, c2) = sin_cos(t * 2.4);
    let s3 = sin(t * 8.0);
    322.0 + 21.0 * range_idx as f32 + 18.0 * s1 + 11.0 * c2 + 5.0 * s3
}

/// Piecewise shore curve in `(x_frac, y_unit)` matching `cloth.rs::shore`.
const SHORE_PTS: [(f32, f32); 12] = [
    (-0.02, 530.0),
    (0.04, 566.0),
    (0.10, 596.0),
    (0.165, 619.0),
    (0.249, 634.0),
    (0.376, 658.0),
    (0.50, 663.0),
    (0.611, 654.0),
    (0.77, 632.0),
    (0.91, 594.0),
    (0.965, 573.0),
    (1.02, 552.0),
];

fn shore_y_unit(x_frac: f32, x_unit: f32) -> f32 {
    let mut base = SHORE_PTS[SHORE_PTS.len() - 1].1;
    if x_frac <= SHORE_PTS[0].0 {
        base = SHORE_PTS[0].1;
    } else {
        for idx in 0..SHORE_PTS.len() - 1 {
            let (x0, y0) = SHORE_PTS[idx];
            let (x1, y1) = SHORE_PTS[idx + 1];
            if x_frac <= x1 {
                let t = clamp01((x_frac - x0) / (x1 - x0).max(1.0e-4));
                base = lerp(y0, y1, smooth01(t));
                break;
            }
        }
    }
    base + 1.3 * wander(x_unit / 34.0, 501) + 0.35 * wander(x_unit / 11.0, 502)
}

/// Draws the entire Lantern Theatre paper stage for one display.
pub fn draw_stage(pose: Pose, vw: f32, vh: f32, path: &mut PathScratch) {
    let device = scale_factor().max(1.0);
    let unit = vh / 720.0;
    let narrow = (vw / (1280.0 * unit)).min(1.0);
    let s = stage_scale(vw, vh);
    let horizon = snap_px(HORIZON_UNIT * unit, device);
    let sun_cx = SUN_X_FRAC * vw;
    let sun_cy = SUN_Y_UNIT * unit;
    let sun_unit = unit.min(vw / 720.0);

    // 1. Stepped sunset sky bands (non-overlapping from y = 0 to horizon).
    draw_sky_bands(vw, horizon, unit, device);

    // 2. Low sun halo and three crisp paper-cut sun rings behind the hills.
    draw_sun(sun_cx, sun_cy, sun_unit, vw, vh);

    // 3. Tapered paper dusk clouds.
    draw_clouds(vw, unit, narrow, path);

    // 4. Three layered paper hill ranges with warm backlit rims.
    draw_hills(vw, horizon, unit, device, path);

    // 5. Reflective sunset lake bands (non-overlapping from horizon to vh).
    draw_water_bands(vw, vh, horizon, unit, device);

    // 6. Sun's golden glade and perspective lake ripples.
    draw_water_glade_and_ripples(vw, vh, horizon, sun_cx, unit);

    // 7. Far plum-ink reed banks and water reflections.
    draw_far_banks(vw, vh, unit, narrow, path);

    // 8. Dark curved foreground shore with grass tufts.
    draw_shore(vw, vh, unit, device, path);

    // 9. Stationary foreground stage wings: depth glints, sedge wings, and hanging lanterns.
    let water_y = vh * 0.78;
    draw_foreground_depth_glints(vw, vh, water_y, s);
    draw_foreground_sedge_wings(vw, vh, water_y, s, path);
    draw_hanging_lanterns(vw, vh, s, path);

    // 10. Articulated paper-cut heron shadow puppet in front of the wings.
    draw_heron(pose, V(vw * 0.5, water_y), s, vw, vh, path);
}

#[inline]
fn snap_px(value: f32, device: f32) -> f32 {
    floor(value * device + 0.5) / device
}

fn draw_sky_bands(vw: f32, horizon: f32, unit: f32, device: f32) {
    const BANDS: usize = 14;
    let mut prev_y = 0.0;
    for i in 0..BANDS {
        let next_y = if i + 1 == BANDS {
            horizon
        } else {
            snap_px(horizon * (i + 1) as f32 / BANDS as f32, device)
        };
        let h = next_y - prev_y;
        if h > 0.0 {
            let mid_unit = (prev_y + h * 0.5) / unit;
            let _ = emit_rect(
                LAYER,
                Rect::new(0.0, prev_y, vw, h),
                sky_color(mid_unit).rgba(1.0),
            );
            prev_y = next_y;
        }
    }
}

fn draw_water_bands(vw: f32, vh: f32, horizon: f32, unit: f32, device: f32) {
    const BANDS: usize = 12;
    let span = (vh - horizon).max(0.0);
    let mut prev_y = horizon;
    for i in 0..BANDS {
        let next_y = if i + 1 == BANDS {
            vh
        } else {
            snap_px(horizon + span * (i + 1) as f32 / BANDS as f32, device)
        };
        let h = next_y - prev_y;
        if h > 0.0 {
            let mid_unit = (prev_y + h * 0.5) / unit;
            let _ = emit_rect(
                LAYER,
                Rect::new(0.0, prev_y, vw, h),
                water_color(mid_unit).rgba(1.0),
            );
            prev_y = next_y;
        }
    }
}

fn draw_disc(cx: f32, cy: f32, r: f32, color: [f32; 4], vw: f32, vh: f32) {
    if r <= 0.1 || cx + r <= 0.0 || cx - r >= vw || cy + r <= 0.0 || cy - r >= vh {
        return;
    }
    let _ = emit_sdf_box(LAYER, Rect::new(cx - r, cy - r, r * 2.0, r * 2.0), r, color);
}

fn draw_pill(cx: f32, cy: f32, hw: f32, hh: f32, color: [f32; 4], vw: f32, vh: f32) {
    if hw <= 0.1 || hh <= 0.1 || cx + hw <= 0.0 || cx - hw >= vw || cy + hh <= 0.0 || cy - hh >= vh
    {
        return;
    }
    let _ = emit_sdf_box(
        LAYER,
        Rect::new(cx - hw, cy - hh, hw * 2.0, hh * 2.0),
        hh.min(hw),
        color,
    );
}

fn draw_sun(cx: f32, cy: f32, sun_unit: f32, vw: f32, vh: f32) {
    let halo_tint = AMBER.mix(SUN, 0.30);
    // Five soft concentric halo steps bloom gently behind the three crisp paper-cut sun rings.
    for (radius, alpha) in [
        (264.0_f32, 0.06_f32),
        (234.0, 0.09),
        (206.0, 0.12),
        (182.0, 0.16),
        (164.0, 0.20),
    ] {
        draw_disc(cx, cy, radius * sun_unit, halo_tint.rgba(alpha), vw, vh);
    }
    draw_disc(
        cx,
        cy,
        151.0 * sun_unit,
        AMBER.mix(SUN, 0.18).rgba(1.0),
        vw,
        vh,
    );
    draw_disc(
        cx,
        cy,
        131.0 * sun_unit,
        AMBER.mix(SUN, 0.37).rgba(1.0),
        vw,
        vh,
    );
    draw_disc(cx, cy, 108.0 * sun_unit, SUN.rgba(1.0), vw, vh);
}

/// Emits one slender pointed cloud strip, splitting cleanly at its centre when wider than
/// `MAX_CHUNK_LOGICAL` so HiDPI vector tiles never exceed 2048 px.
fn emit_cloud_strip(
    cx: f32,
    cy: f32,
    half_w: f32,
    above: f32,
    below: f32,
    vw: f32,
    color: u32,
    path: &mut PathScratch,
) {
    let slender = (half_w * 0.07 / above.max(0.5)).min(1.0);
    let above = (above * slender).max(1.2);
    let below = (below * slender).max(0.8);
    let x_left = clamp(cx - half_w, 0.0, vw);
    let x_right = clamp(cx + half_w, 0.0, vw);
    let span = x_right - x_left;
    if span < 4.0 {
        return;
    }

    let style = PathStyle::filled(color);
    if span <= MAX_CHUNK_LOGICAL {
        let mid_x = (x_left + x_right) * 0.5;
        path.clear();
        path.move_to([x_left, cy])
            .quad_to([mid_x, cy - above * 1.45], [x_right, cy])
            .quad_to([mid_x, cy + below * 1.45], [x_left, cy])
            .close();
        let _ = path.emit(LAYER, &style);
    } else {
        // Split opaque cloud into two subtly overlapped halves (zero visible seam).
        let mid_x = (x_left + x_right) * 0.5;
        let overlap = 1.0;
        let q_left = lerp(x_left, mid_x, 0.55);
        path.clear();
        path.move_to([x_left, cy])
            .quad_to(
                [q_left, cy - above * 1.15],
                [mid_x + overlap, cy - above * 0.72],
            )
            .line_to([mid_x + overlap, cy + below * 0.72])
            .quad_to([q_left, cy + below * 1.15], [x_left, cy])
            .close();
        let _ = path.emit(LAYER, &style);

        let q_right = lerp(x_right, mid_x, 0.55);
        path.clear();
        path.move_to([mid_x - overlap, cy - above * 0.72])
            .quad_to([q_right, cy - above * 1.15], [x_right, cy])
            .quad_to(
                [q_right, cy + below * 1.15],
                [mid_x - overlap, cy + below * 0.72],
            )
            .close();
        let _ = path.emit(LAYER, &style);
    }
}

fn draw_clouds(vw: f32, unit: f32, narrow: f32, path: &mut PathScratch) {
    const SPECS: [(f32, f32, f32, f32); 6] = [
        (298.0, 167.0, 174.0, 4.6),
        (444.5, 188.0, 126.0, 3.8),
        (416.0, 216.0, 46.0, 3.4),
        (888.0, 247.0, 96.0, 3.4),
        (993.5, 258.0, 113.0, 3.0),
        (696.0, 271.0, 146.0, 3.6),
    ];
    let tint = AMBER.mix(SUN, 0.23).packed(255);
    for (x_ref, y_ref, half_ref, deep_ref) in SPECS {
        let cx = x_ref / 1280.0 * vw;
        let cy = y_ref * unit;
        let half = half_ref * narrow * unit;
        let deep = deep_ref * unit;
        emit_cloud_strip(cx, cy, half, deep, deep * 0.5, vw, tint, path);
        emit_cloud_strip(
            cx + half * 0.30,
            cy + deep * 1.1,
            half * 0.48,
            deep * 0.7,
            deep * 0.5,
            vw,
            tint,
            path,
        );
    }
}

fn chunk_count(vw: f32) -> usize {
    let raw = (vw / MAX_CHUNK_LOGICAL) as usize;
    let n = if raw as f32 * MAX_CHUNK_LOGICAL < vw {
        raw + 1
    } else {
        raw
    };
    n.clamp(1, 12)
}

fn draw_hills(vw: f32, horizon: f32, unit: f32, device: f32, path: &mut PathScratch) {
    let chunks = chunk_count(vw);
    let bottom = horizon + 1.0;
    let rim_width = (1.5 * unit).max(1.0 / device);

    for range_idx in 0..3 {
        let paper = AMBER.mix(HILL, 0.34 + 0.28 * range_idx as f32);
        let fill_style = PathStyle::filled(paper.packed(255));
        let rim_color = AMBER.mix(SUN, 0.48 - 0.12 * range_idx as f32).packed(215);
        let rim_style = PathStyle::stroked(Stroke {
            rgba: rim_color,
            width: rim_width,
            cap: LineCap::Butt,
            join: LineJoin::Bevel,
            miter_limit: 2.0,
        });

        for chunk in 0..chunks {
            let x0 = if chunk == 0 {
                0.0
            } else {
                snap_px(vw * chunk as f32 / chunks as f32, device)
            };
            let x1 = if chunk + 1 == chunks {
                vw
            } else {
                snap_px(vw * (chunk + 1) as f32 / chunks as f32, device)
            };
            if x1 - x0 < 1.0 {
                continue;
            }
            const SAMPLES: usize = 12;
            path.clear();
            let mut min_y = bottom;
            for step in 0..=SAMPLES {
                let x = lerp(x0, x1, step as f32 / SAMPLES as f32);
                let y = clamp(hill_y_unit(range_idx, x, vw, unit) * unit, 0.0, bottom);
                min_y = min_y.min(y);
                if step == 0 {
                    path.move_to([x, y]);
                } else {
                    path.line_to([x, y]);
                }
            }
            // Emit the delicate backlit rim along the upper ridge alone.
            if bottom - min_y > 1.0 {
                let _ = path.emit(LAYER, &rim_style);
            }
            // Close straight down to the horizon to fill the paper hill sheet.
            path.line_to([x1, bottom]).line_to([x0, bottom]).close();
            if bottom - min_y > 1.0 {
                let _ = path.emit(LAYER, &fill_style);
            }
        }
    }
}

fn draw_water_glade_and_ripples(vw: f32, vh: f32, horizon: f32, sun_cx: f32, unit: f32) {
    // 1. Perspective ripples scattered across the lake.
    let light = AMBER.mix(SUN, 0.49);
    let shade = HILL.mix(DUSK, 0.39);
    const RIPPLES: i32 = 36;
    for i in 0..RIPPLES {
        let frac = (i as f32 + 0.5) / RIPPLES as f32;
        let near = frac * sqrt(frac);
        let raw_place = i as f32 * 0.618_034 + 0.04 * lattice(i, 0, 301);
        let place = raw_place - floor(raw_place);
        let size = 0.5 + 0.5 * lattice(i, 1, 301);
        let cx = place * vw;
        let cy = horizon + (6.0 + 255.0 * near) * unit;
        let hw = (10.0 + 54.0 * size * size) * (0.32 + near) * unit;
        let hh = (0.7 + 1.45 * near) * (0.75 + 0.5 * size) * unit;
        let dark = lattice(i, 2, 301) > 0.5 - 0.5 * place;
        let ink = if dark { shade } else { light };
        let alpha = 0.50 + 0.42 * near;
        draw_pill(cx, cy, hw, hh, ink.rgba(alpha), vw, vh);
    }

    // 2. The sun's luminous golden path over the lake.
    const GLADE: i32 = 28;
    for i in 0..GLADE {
        let near = i as f32 / (GLADE - 1) as f32;
        let gap = 0.75 + 1.45 * near;
        let stray = i % 3 == 2;
        let wide = 100.0 - 60.0 * sqrt(near);
        let (drift, half_base) = if stray {
            (wide * 1.02 * lattice(i, 0, 401), wide * 0.32)
        } else {
            (wide * 0.28 * lattice(i, 0, 401), wide * 0.80)
        };
        let hw = half_base * (1.0 + 0.38 * lattice(i, 1, 401)) * unit;
        let jitter = 0.5 * gap * lattice(i, 2, 401);
        let cx = sun_cx + drift * unit;
        let cy = horizon + (2.0 + 216.0 * near * (0.45 + 0.55 * near) + jitter) * unit;
        let hh = gap * (1.0 + 0.30 * lattice(i, 3, 401)) * unit;
        let ink = SUN.mix(AMBER, near * 0.78);
        draw_pill(cx, cy, hw, hh, ink.rgba(0.92), vw, vh);
    }
}

/// Appends one tapered curving sedge blade (4 commands: `MoveTo`, `QuadTo`, `QuadTo`, `Close`).
fn push_blade(path: &mut PathScratch, foot: [f32; 2], reach: [f32; 2], half_w: f32) {
    if path.remaining() < 4 {
        return;
    }
    let len = sqrt(reach[0] * reach[0] + reach[1] * reach[1]).max(1.0);
    let nx = -reach[1] / len * half_w;
    let ny = reach[0] / len * half_w;
    let tip = [foot[0] + reach[0], foot[1] + reach[1]];
    let mid_x = foot[0] + reach[0] * 0.34;
    let mid_y = foot[1] + reach[1] * 0.68;
    path.move_to([foot[0] - nx, foot[1] - ny])
        .quad_to([mid_x - nx * 0.45, mid_y - ny * 0.45], tip)
        .quad_to(
            [mid_x + nx * 0.45, mid_y + ny * 0.45],
            [foot[0] + nx, foot[1] + ny],
        )
        .close();
}

/// Emits one sedge-and-bulrush bank anchored at the left (`side > 0`) or right (`side < 0`) edge.
#[allow(clippy::too_many_arguments)]
fn emit_sedge_bank(
    vw: f32,
    vh: f32,
    base_y: f32,
    side: f32,
    scale_x: f32,
    scale_y: f32,
    seed: u32,
    color: u32,
    blade_count: i32,
    path: &mut PathScratch,
) {
    let place = |ux: f32, uy: f32| -> [f32; 2] {
        let sx = ux * scale_x;
        let x = if side > 0.0 { sx } else { vw - sx };
        [clamp(x, 0.0, vw), clamp(base_y + uy * scale_y, 0.0, vh)]
    };

    let style = PathStyle::filled(color);

    // 1. Cut-paper peninsula tongue.
    const UPPER: [(f32, f32); 7] = [
        (0.0, -44.0),
        (52.0, -35.0),
        (110.0, -21.0),
        (170.0, -13.0),
        (230.0, -4.0),
        (282.0, 5.0),
        (312.0, 8.0),
    ];
    const LOWER: [(f32, f32); 6] = [
        (262.0, 9.0),
        (205.0, 9.0),
        (150.0, 12.0),
        (96.0, 20.0),
        (48.0, 30.0),
        (0.0, 35.0),
    ];
    path.clear();
    path.move_to(place(UPPER[0].0, UPPER[0].1));
    for &(ux, uy) in &UPPER[1..] {
        path.line_to(place(ux, uy));
    }
    for &(ux, uy) in &LOWER {
        path.line_to(place(ux, uy));
    }
    path.close();
    let _ = path.emit(LAYER, &style);

    // 2. Sedge blades and iconic bulrushes packed into one compact path per bank.
    let ground_y = |ux: f32| -> f32 {
        for idx in 0..UPPER.len() - 1 {
            let (x0, y0) = UPPER[idx];
            let (x1, y1) = UPPER[idx + 1];
            if ux <= x1 {
                let t = clamp01((ux - x0) / (x1 - x0).max(1.0e-4));
                return lerp(y0, y1, t) + 3.0;
            }
        }
        UPPER[UPPER.len() - 1].1 + 3.0
    };

    path.clear();
    for i in 0..blade_count {
        if path.remaining() < 10 {
            let _ = path.emit(LAYER, &style);
            path.clear();
        }
        let f = i as f32 * 0.618_034;
        let frac = f - floor(f);
        let ux = frac * sqrt(frac) * 260.0;
        let size = 0.5 + 0.5 * lattice(i, 0, seed);
        let length = 14.0 + (1.0 - ux / 285.0) * (34.0 + 106.0 * size);
        let bend = lattice(i, 1, seed) * 0.36 + 0.07;
        let half_w = (1.3 + length * 0.012) * scale_x;
        let foot = place(ux, ground_y(ux));
        let is_bulrush = i % 5 == 2 && ux < 210.0;
        let reach_u = if is_bulrush {
            (bend * 0.35 * length, -length)
        } else {
            (bend * length, -length)
        };
        let reach = [reach_u.0 * side * scale_x, reach_u.1 * scale_y];
        push_blade(path, foot, reach, half_w);

        if is_bulrush && path.remaining() >= 6 {
            let club_cx = clamp(foot[0] + reach[0] * 0.80, 0.0, vw);
            let club_cy = clamp(foot[1] + reach[1] * 0.88, 0.0, vh);
            let rx = (2.4 + length * 0.010) * scale_x;
            let ry = (6.5 + length * 0.055) * scale_y;
            let _ = ellipse(path, [club_cx, club_cy], [rx, ry]);
        }
    }
    if !path.is_empty() {
        let _ = path.emit(LAYER, &style);
    }
}

fn draw_far_banks(vw: f32, vh: f32, unit: f32, narrow: f32, path: &mut PathScratch) {
    let bank_ink = DUSK.mix(INK, 0.38);
    let sx = (unit * narrow).min(MAX_STAGE_SCALE);
    let sy = (unit * narrow).min(MAX_STAGE_SCALE);
    for (side, seed) in [(1.0_f32, 601_u32), (-1.0_f32, 611_u32)] {
        let base_y = (419.0 + side * 13.0) * unit;
        // Faint water reflection strips below each bank.
        for i in 0..6 {
            let y_off = (26.0 + 6.5 * i as f32) * sy;
            let hw = (135.0 - 17.0 * i as f32 + 12.0 * lattice(i, side as i32, 451)) * sx;
            let cx_local = hw * 0.82;
            let cx = if side > 0.0 { cx_local } else { vw - cx_local };
            draw_pill(
                cx,
                base_y + y_off,
                hw,
                1.6 * sy,
                bank_ink.rgba(0.46 - 0.06 * i as f32),
                vw,
                vh,
            );
        }
        emit_sedge_bank(
            vw,
            vh,
            base_y,
            side,
            sx,
            sy,
            seed,
            bank_ink.packed(255),
            16,
            path,
        );
    }
}

fn draw_shore(vw: f32, vh: f32, unit: f32, device: f32, path: &mut PathScratch) {
    let chunks = chunk_count(vw);
    let fill_style = PathStyle::filled(INK.packed(255));

    for chunk in 0..chunks {
        let x0 = if chunk == 0 {
            0.0
        } else {
            snap_px(vw * chunk as f32 / chunks as f32, device)
        };
        let x1 = if chunk + 1 == chunks {
            vw
        } else {
            snap_px(vw * (chunk + 1) as f32 / chunks as f32, device)
        };
        if x1 - x0 < 1.0 {
            continue;
        }
        const SAMPLES: usize = 10;
        path.clear();
        let mut min_y = vh;
        for step in 0..=SAMPLES {
            let x = lerp(x0, x1, step as f32 / SAMPLES as f32);
            let y = clamp(shore_y_unit(x / vw, x / unit) * unit, 0.0, vh);
            min_y = min_y.min(y);
            if step == 0 {
                path.move_to([x, y]);
            } else {
                path.line_to([x, y]);
            }
        }
        path.line_to([x1, vh]).line_to([x0, vh]).close();
        if vh - min_y > 0.5 {
            let _ = path.emit(LAYER, &fill_style);
        }

        // Tufted grass blades along this shore chunk.
        path.clear();
        const TUFTS_PER_CHUNK: i32 = 16;
        for j in 0..TUFTS_PER_CHUNK {
            let id = chunk as i32 * TUFTS_PER_CHUNK + j;
            let frac = (j as f32 + 0.5 + 0.35 * lattice(id, 2, 512)) / TUFTS_PER_CHUNK as f32;
            let x = clamp(lerp(x0, x1, frac), x0 + 2.0, x1 - 2.0);
            let grove = smooth01((wander(x / (61.0 * unit), 511) - 0.02) / 0.38);
            if grove <= 0.05 {
                continue;
            }
            let base_y = clamp(shore_y_unit(x / vw, x / unit) * unit + 3.0 * unit, 0.0, vh);
            let tall = (10.0 + 7.5 * lattice(id, 0, 512)) * (0.35 + 0.90 * grove) * unit;
            let lean = tall * (0.14 + 0.45 * lattice(id, 1, 512));
            push_blade(path, [x, base_y], [lean, -tall], 1.4 * unit);
        }
        if !path.is_empty() {
            let _ = path.emit(LAYER, &fill_style);
        }
    }
}

fn draw_foreground_depth_glints(vw: f32, vh: f32, water_y: f32, s: f32) {
    const GLINTS: [(f32, f32, f32); 8] = [
        (-322.0, -12.0, 32.0),
        (-205.0, 17.0, 46.0),
        (-89.0, -20.0, 24.0),
        (-14.0, 11.0, 29.0),
        (83.0, -8.0, 34.0),
        (151.0, 20.0, 27.0),
        (220.0, -15.0, 43.0),
        (304.0, 13.0, 52.0),
    ];
    let ox = vw * 0.5;
    for (x, y, r) in GLINTS {
        let cx = ox + x * s;
        let cy = water_y + y * s;
        draw_pill(cx, cy, r * s, 1.8 * s, SUN.rgba(0.95), vw, vh);
        draw_pill(
            cx + r * 0.18 * s,
            cy + 5.0 * s,
            r * 0.44 * s,
            1.4 * s,
            DUSK.rgba(0.90),
            vw,
            vh,
        );
    }
}

fn draw_foreground_sedge_wings(vw: f32, vh: f32, water_y: f32, s: f32, path: &mut PathScratch) {
    for (side, seed) in [(1.0_f32, 621_u32), (-1.0_f32, 631_u32)] {
        let base_y = water_y + (44.0 + side * 13.0) * s;
        emit_sedge_bank(vw, vh, base_y, side, s, s, seed, INK.packed(255), 20, path);
    }
}

fn draw_hanging_lanterns(vw: f32, vh: f32, s: f32, path: &mut PathScratch) {
    let ink_fill = PathStyle::filled(INK.packed(255));
    let trim_fill = PathStyle::filled(TRIM.packed(255));
    let sun_fill = PathStyle::filled(SUN.packed(255));

    for side in [1.0_f32, -1.0_f32] {
        let left = side > 0.0;
        let edge = if left { 0.0 } else { vw };
        let heights = if left {
            [86.0_f32, 139.0, 111.0]
        } else {
            [95.0_f32, 147.0, 77.0]
        };
        let xs = [62.0_f32, 146.0, 230.0];
        for (x_off, length) in xs.into_iter().zip(heights) {
            let cx = edge + x_off * side * s;
            let cy = (length + side * 13.0) * s;
            if cx + 40.0 * s < 0.0 || cx - 40.0 * s > vw || cy - 30.0 * s > vh {
                continue;
            }

            // Soft warm ambient lantern glow behind the paper lantern.
            draw_disc(cx, cy, 42.0 * s, AMBER.rgba(0.18), vw, vh);

            // Hanging silk cord from the upper proscenium edge.
            let cord_w = (2.0 * s).max(1.0);
            if cy > 0.0 {
                let _ = emit_rect(
                    LAYER,
                    Rect::new(cx - cord_w * 0.5, 0.0, cord_w, cy),
                    INK.rgba(1.0),
                );
            }

            // Three nested cut-paper ovals: ink frame, warm vermilion-amber body, bright core.
            path.clear();
            let _ = ellipse(path, [cx, cy], [18.0 * s, 27.0 * s]);
            let _ = path.emit(LAYER, &ink_fill);

            path.clear();
            let _ = ellipse(path, [cx, cy], [15.0 * s, 23.0 * s]);
            let _ = path.emit(LAYER, &trim_fill);

            path.clear();
            let _ = ellipse(path, [cx, cy], [9.0 * s, 20.0 * s]);
            let _ = path.emit(LAYER, &sun_fill);

            // Five bamboo cross-ribs.
            let rib_h = (2.0 * s).max(1.0);
            for y_rib in [-19.0_f32, -10.0, 0.0, 10.0, 19.0] {
                let half_rib = if y_rib.abs() > 15.0 {
                    11.5 * s
                } else {
                    14.0 * s
                };
                let _ = emit_rect(
                    LAYER,
                    Rect::new(
                        cx - half_rib,
                        cy + y_rib * s - rib_h * 0.5,
                        half_rib * 2.0,
                        rib_h,
                    ),
                    HILL.rgba(1.0),
                );
            }

            // Hanging tassel cord and burnished trim bead.
            let tassel_w = (3.0 * s).max(1.2);
            let _ = emit_rect(
                LAYER,
                Rect::new(cx - tassel_w * 0.5, cy + 24.0 * s, tassel_w, 20.0 * s),
                INK.rgba(1.0),
            );
            draw_disc(cx, cy + 44.0 * s, 3.2 * s, TRIM.rgba(1.0), vw, vh);
        }
    }
}

/// Appends an exact tapered bowed ribbon (`4 * bow * t * (1 - t)` parabolic offset)
/// into `path` in clockwise screen-space winding (`signed_area > 0`) using two quadratic
/// Beziers (`5` commands total).
fn push_fold(
    path: &mut PathScratch,
    a: V,
    b: V,
    widths: [f32; 2],
    bow: f32,
    map: impl Fn(V) -> [f32; 2],
) {
    let d = b - a;
    let len = d.length().max(1.0);
    let n = d.normal() * (1.0 / len);
    let mid = (a + b) * 0.5;
    let [r0, r1] = widths;
    let r_mid = (r0 + r1) * 0.5;

    let p0_neg = a - n * r0;
    let p1_neg = b - n * r1;
    let ctrl_neg = mid + n * (-r_mid + 2.0 * bow);

    let p1_pos = b + n * r1;
    let p0_pos = a + n * r0;
    let ctrl_pos = mid + n * (r_mid + 2.0 * bow);

    path.move_to(map(p0_neg))
        .quad_to(map(ctrl_neg), map(p1_neg))
        .line_to(map(p1_pos))
        .quad_to(map(ctrl_pos), map(p0_pos))
        .close();
}

/// Appends a clockwise strip of `thickness` between `a` and `b` (`5` commands).
fn push_strip(path: &mut PathScratch, a: V, b: V, thickness: f32, map: impl Fn(V) -> [f32; 2]) {
    let d = b - a;
    let len = d.length().max(0.01);
    let n = d.normal() * (thickness * 0.5 / len);
    path.move_to(map(a - n))
        .line_to(map(b - n))
        .line_to(map(b + n))
        .line_to(map(a + n))
        .close();
}

/// Appends a closed polygon in stage space into `path`, normalizing its screen-space
/// winding to clockwise (`signed_area > 0`) so mirrored poses (`face < 0`, `toe_dir < 0`)
/// and arbitrary vertex listings never cancel under `NonZero` fill.
fn push_poly(path: &mut PathScratch, pts: &[V], map: impl Fn(V) -> [f32; 2]) {
    let n = pts.len();
    if n < 3 || path.remaining() < n + 1 {
        return;
    }
    let mut area2 = 0.0_f32;
    let mut prev = map(pts[n - 1]);
    for &pt in pts {
        let cur = map(pt);
        area2 += prev[0] * cur[1] - cur[0] * prev[1];
        prev = cur;
    }
    if area2 < 0.0 {
        path.move_to(map(pts[n - 1]));
        for &pt in pts[..n - 1].iter().rev() {
            path.line_to(map(pt));
        }
    } else {
        path.move_to(map(pts[0]));
        for &pt in &pts[1..] {
            path.line_to(map(pt));
        }
    }
    path.close();
}

fn emit_poly(pts: &[V], color: u32, map: impl Fn(V) -> [f32; 2], path: &mut PathScratch) {
    path.clear();
    push_poly(path, pts, map);
    if !path.is_empty() {
        let _ = path.emit(LAYER, &PathStyle::filled(color));
    }
}

fn emit_fold(
    a: V,
    b: V,
    widths: [f32; 2],
    bow: f32,
    color: u32,
    map: impl Fn(V) -> [f32; 2],
    path: &mut PathScratch,
) {
    path.clear();
    push_fold(path, a, b, widths, bow, map);
    if !path.is_empty() {
        let _ = path.emit(LAYER, &PathStyle::filled(color));
    }
}

fn emit_strip(
    a: V,
    b: V,
    thickness: f32,
    color: u32,
    map: impl Fn(V) -> [f32; 2],
    path: &mut PathScratch,
) {
    path.clear();
    push_strip(path, a, b, thickness, map);
    if !path.is_empty() {
        let _ = path.emit(LAYER, &PathStyle::filled(color));
    }
}

fn emit_ellipse(center: [f32; 2], axes: [f32; 2], color: u32, path: &mut PathScratch) {
    path.clear();
    if ellipse(path, center, axes).is_ok() && !path.is_empty() {
        let _ = path.emit(LAYER, &PathStyle::filled(color));
    }
}

fn draw_heron(pose: Pose, origin: V, s: f32, vw: f32, vh: f32, path: &mut PathScratch) {
    let gold = TRIM.mix(SUN, 0.45);
    let cream = SHADE.mix(PAPER, 0.62);
    let map = |pt: V| -> [f32; 2] { [origin.0 + pt.0 * s, origin.1 + pt.1 * s] };

    // Keep cut-paper profiles non-degenerate (minimum edge-on paper thickness) as the heron turns.
    let face = if pose.facing.abs() < 0.06 {
        if pose.facing < 0.0 {
            -0.06
        } else {
            0.06
        }
    } else {
        pose.facing
    };
    let hip = pose.hip;
    let elbow = pose.arm.joint;
    let neck = pose.arm.root;
    let head = pose.arm.tip;

    // 1. Waterline glints and ripple strips anchoring both ankles.
    for leg in pose.legs {
        let x = leg.tip.0;
        let lift = -leg.tip.1;
        let [gx, gy] = map(V(x, 3.0));
        let outer_hw = (33.0 - 0.65 * lift).max(6.0) * s;
        let inner_hw = (27.0 - 0.65 * lift).max(4.0) * s;
        draw_pill(gx, gy, outer_hw, 3.0 * s, DUSK.rgba(0.95), vw, vh);
        draw_pill(gx, gy, inner_hw, 1.6 * s, SUN.rgba(0.95), vw, vh);

        let r1 = map(V(x + 2.5, 10.0));
        draw_pill(r1[0], r1[1], 18.5 * s, 0.9 * s, INK.rgba(0.95), vw, vh);
        let r2 = map(V(x + 9.5, 16.0));
        draw_pill(r2[0], r2[1], 5.5 * s, 1.1 * s, DUSK.rgba(0.92), vw, vh);
        let r3 = map(V(x + 1.0, 21.0));
        draw_pill(r3[0], r3[1], 7.0 * s, 0.8 * s, SUN.rgba(0.92), vw, vh);
    }

    // 2. Back leg (dusk) and front leg (ink), brass knee pins, and shin highlights.
    //    Each overlapping sub-shape is emitted as its own clockwise path so joints and ankles
    //    stay completely solid under NonZero fill in every stride and turn direction.
    for (i, leg) in pose.legs.iter().enumerate() {
        let knee = leg.joint;
        let ankle = leg.tip;
        let colour = if i == 0 { DUSK } else { INK }.packed(255);
        let raw_toe = pose.toes[i];
        let toe_dir = if raw_toe.abs() < 0.08 {
            if raw_toe < 0.0 {
                -0.08
            } else {
                0.08
            }
        } else {
            raw_toe
        };
        let toe = ankle + V(toe_dir * 21.0, 1.0);

        emit_fold(hip, knee, [6.0, 3.1], 0.0, colour, map, path);
        emit_fold(knee, ankle, [3.7, 2.3], 0.0, colour, map, path);
        emit_ellipse(map(knee), [4.9 * s, 4.7 * s], colour, path);
        emit_poly(
            &[
                ankle + V(-7.0 * toe_dir, 1.0),
                ankle + V(0.0, -4.0),
                toe,
                ankle + V(5.0 * toe_dir, 2.0),
            ],
            colour,
            map,
            path,
        );
        emit_strip(
            ankle,
            ankle + V(16.0 * toe_dir, 4.0),
            1.9,
            colour,
            map,
            path,
        );

        let [kx, ky] = map(knee);
        draw_disc(kx, ky, 1.8 * s, gold.rgba(1.0), vw, vh);

        let hi_col = if i == 0 { SHADE } else { TRIM }.packed(255);
        emit_strip(
            knee + V(1.0, 5.0),
            ankle + V(1.0, -3.0),
            1.1,
            hi_col,
            map,
            path,
        );
    }

    // 3. Articulated bowed neck (ink outline + parchment body + paper folds + brass elbow pin).
    for (border, colour) in [(2.8_f32, INK.packed(255)), (0.0_f32, PAPER.packed(255))] {
        emit_fold(
            neck,
            elbow,
            [17.0 + border, 9.0 + border],
            10.0,
            colour,
            map,
            path,
        );
        emit_fold(
            elbow,
            head,
            [9.0 + border, 7.0 + border],
            -10.0,
            colour,
            map,
            path,
        );
        emit_ellipse(
            map(elbow),
            [(9.0 + border) * s, (9.0 + border) * s],
            colour,
            path,
        );
    }
    emit_fold(
        neck + V(-5.0, 0.0),
        elbow,
        [6.0, 2.0],
        9.0,
        SHADE.packed(255),
        map,
        path,
    );
    emit_fold(
        elbow,
        head + V(-3.0, 2.0),
        [2.0, 3.0],
        -11.0,
        cream.packed(255),
        map,
        path,
    );

    let [ex, ey] = map(elbow);
    draw_disc(ex, ey, 4.0 * s, TRIM.rgba(1.0), vw, vh);
    draw_disc(ex, ey, 2.0 * s, SUN.rgba(1.0), vw, vh);

    // 4. Foreshortening body and layered cut-paper wing facets.
    let body = |x: f32, y: f32| hip + V(x * face, y + x * pose.tilt - 12.0);

    // Back torso oval and body outer ink silhouette.
    emit_ellipse(
        map(hip + V(0.0, -14.0)),
        [55.0 * s, 38.0 * s],
        INK.packed(255),
        path,
    );
    emit_poly(
        &[
            body(-106.0, 26.0),
            body(-64.0, -11.0),
            body(-28.0, -36.0),
            body(19.0, -36.0),
            body(49.0, -47.0),
            body(61.0, -6.0),
            body(54.0, 17.0),
            body(29.0, 34.0),
            body(-14.0, 38.0),
            body(-69.0, 20.0),
        ],
        INK.packed(255),
        map,
        path,
    );

    emit_ellipse(
        map(hip + V(0.0, -14.0)),
        [52.0 * s, 35.0 * s],
        SHADE.packed(255),
        path,
    );

    // Parchment body and breast plumes (separate clockwise paths so the breast never hollows).
    emit_poly(
        &[
            body(-86.0, 21.0),
            body(-29.0, -32.0),
            body(18.0, -32.0),
            body(47.0, -43.0),
            body(58.0, -7.0),
            body(50.0, 17.0),
            body(28.0, 31.0),
            body(-10.0, 34.0),
            body(-55.0, 16.0),
        ],
        PAPER.packed(255),
        map,
        path,
    );
    emit_poly(
        &[
            body(53.0, -29.0),
            body(39.0, -7.0),
            body(42.0, 29.0),
            body(58.0, 47.0),
            body(52.0, 22.0),
            body(57.0, 30.0),
            body(55.0, 8.0),
            body(68.0, 21.0),
        ],
        PAPER.packed(255),
        map,
        path,
    );

    emit_poly(
        &[
            body(-72.0, 14.0),
            body(16.0, 19.0),
            body(47.0, 14.0),
            body(24.0, 29.0),
            body(-9.0, 34.0),
        ],
        cream.packed(255),
        map,
        path,
    );

    // Folded wing silhouette and faceted paper overlays.
    emit_poly(
        &[
            body(-113.0, 15.0),
            body(-74.0, -15.0),
            body(-42.0, -34.0),
            body(-20.0, -44.0),
            body(9.0, -42.0),
            body(31.0, -25.0),
            body(32.0, -5.0),
            body(16.0, 9.0),
            body(-42.0, 26.0),
            body(-84.0, 32.0),
            body(-70.0, 18.0),
        ],
        INK.packed(255),
        map,
        path,
    );
    emit_poly(
        &[
            body(-103.0, 11.0),
            body(-48.0, -27.0),
            body(-19.0, -40.0),
            body(9.0, -37.0),
            body(27.0, -23.0),
            body(25.0, -4.0),
            body(-34.0, 12.0),
        ],
        DUSK.packed(255),
        map,
        path,
    );
    emit_poly(
        &[
            body(-77.0, 22.0),
            body(-14.0, -6.0),
            body(29.0, -17.0),
            body(26.0, 0.0),
            body(2.0, 10.0),
        ],
        SHADE.packed(255),
        map,
        path,
    );
    emit_poly(
        &[
            body(-88.0, 7.0),
            body(-50.0, -23.0),
            body(-19.0, -40.0),
            body(7.0, -37.0),
            body(28.0, -22.0),
            body(-23.0, -13.0),
        ],
        cream.packed(255),
        map,
        path,
    );
    emit_poly(
        &[
            body(-73.0, 0.0),
            body(-24.0, -34.0),
            body(0.0, -35.0),
            body(-12.0, -24.0),
        ],
        PAPER.packed(255),
        map,
        path,
    );

    // Three ink feather cuts + one gold feather accent (all clockwise-normalized).
    path.clear();
    for i in [0_usize, 2, 3] {
        let r = i as f32 * 9.0;
        push_poly(
            path,
            &[
                body(-84.0 + r, 10.0 + r * 0.53),
                body(7.0, -18.0 + r * 0.65),
                body(-32.0 + r, 1.0 + r * 0.57),
            ],
            map,
        );
    }
    let _ = path.emit(LAYER, &PathStyle::filled(INK.packed(255)));

    let r1 = 9.0_f32;
    emit_poly(
        &[
            body(-84.0 + r1, 10.0 + r1 * 0.53),
            body(7.0, -18.0 + r1 * 0.65),
            body(-32.0 + r1, 1.0 + r1 * 0.57),
        ],
        gold.packed(255),
        map,
        path,
    );

    // Shoulder brass pin.
    let [sx, sy] = map(body(15.0, -21.0));
    draw_disc(sx, sy, 7.0 * s, INK.rgba(1.0), vw, vh);
    draw_disc(sx, sy, 4.7 * s, gold.rgba(1.0), vw, vh);
    draw_disc(sx, sy, 1.8 * s, TRIM.rgba(1.0), vw, vh);

    // 5. Pitching head, crest plumes, pointed beak, and luminous eye.
    let (sin_p, cos_p) = sin_cos(pose.pitch);
    let at = |x: f32, y: f32| head + V((x * cos_p - y * sin_p) * face, x * sin_p + y * cos_p);

    // Head ink outline, crest plumes, and beak ink silhouette (one path per shape).
    emit_ellipse(map(head), [22.0 * s, 16.0 * s], INK.packed(255), path);
    emit_poly(
        &[
            at(-64.0, 11.0),
            at(-28.0, -10.0),
            at(-7.0, -18.0),
            at(13.0, -15.0),
            at(24.0, -3.0),
            at(-5.0, -5.0),
            at(-31.0, 0.0),
        ],
        INK.packed(255),
        map,
        path,
    );
    emit_poly(
        &[
            at(-58.0, 23.0),
            at(-25.0, 0.0),
            at(-8.0, -6.0),
            at(-15.0, 0.0),
        ],
        INK.packed(255),
        map,
        path,
    );
    emit_poly(
        &[at(14.0, -7.0), at(95.0, 0.0), at(16.0, 9.0), at(7.0, 0.0)],
        INK.packed(255),
        map,
        path,
    );

    // Head parchment fill and crown facet (separate paths so crown never cancels head fill).
    emit_ellipse(map(head), [19.0 * s, 13.0 * s], PAPER.packed(255), path);
    emit_poly(
        &[
            at(-21.0, -9.0),
            at(-4.0, -16.0),
            at(9.0, -14.0),
            at(18.0, -8.0),
            at(-5.0, -10.0),
        ],
        PAPER.packed(255),
        map,
        path,
    );

    // Upper golden beak + lower vermilion beak.
    emit_poly(
        &[at(16.0, -5.0), at(86.0, 0.0), at(11.0, 0.0)],
        gold.packed(255),
        map,
        path,
    );
    emit_poly(
        &[at(12.0, 1.0), at(77.0, 1.0), at(18.0, 6.0)],
        TRIM.packed(255),
        map,
        path,
    );

    // Glowing lantern eye with gaze-tracking pupil and specular glint.
    let eye = at(6.0, -3.0);
    let [eyx, eyy] = map(eye);
    draw_disc(eyx, eyy, 7.0 * s, INK.rgba(1.0), vw, vh);
    draw_disc(eyx, eyy, 5.0 * s, SUN.rgba(1.0), vw, vh);
    let [px, py] = map(eye + V(face * 1.6, pose.pitch * 1.6));
    draw_disc(px, py, 2.7 * s, INK.rgba(1.0), vw, vh);
    let [glx, gly] = map(eye + V(0.0, -2.0));
    draw_disc(glx, gly, 1.0 * s, PAPER.rgba(1.0), vw, vh);
}
