//! Nocturnal dusk valley backdrop: seamless integer-snapped twilight sky, soft
//! horizon glow, lattice stars, moon with smooth atmospheric halo, three
//! snow-and-pine mountain chains with full ultrawide skirts, dusk haze, calm
//! valley slope, dark foreground hills, conifer clumps, and telegraph poles.
//!
//! Every vector path is chunked to compact horizontal bands (`<= 640` logical px)
//! so raster tiles stay strictly `<= 2048` device px even at 3x HiDPI on
//! `2560x1440`, `5120x1440`, and `7680x2160`, and every closed fill contour is
//! wound strictly clockwise on screen so `NonZero` winding never punches holes.

use seeddesk_theme_kit::math::{clamp01, floor, sin};
use seeddesk_theme_sdk::{emit_rect, emit_sdf_box, DecorationLayer, PathStyle, Rect};

use crate::paint::{
    blend_rgb, emit_cw_polygon, path_close, path_emit, path_line, path_move, push_cw_polygon,
    rgba_f32, rgba_u32_rgb, PathBudget, DAWN, HILL, LAMP, NIGHT, RED, SKY, STEEL,
    VALLEY_DECOR_LIMIT,
};

const LAYER: DecorationLayer = DecorationLayer::Background;

/// Maximum horizontal samples cached per silhouette profile (`14 * 6 + 1 = 85`).
pub const PROFILE_SAMPLES: usize = 85;
/// Maximum horizontal vector chunks across a display (12 chunks of 640 px at `7680px`).
const MAX_CHUNKS: usize = 14;
/// Target logical width per mountain/hill vector chunk (`<= 640` px -> `<= 1923` dev px at 3x).
const TARGET_CHUNK_W: f32 = 640.0;

type Peak = (f32, f32, f32);

struct ChainSpec {
    foot: f32,
    peaks: &'static [Peak],
    rough: f32,
    trees: f32,
    seed: u32,
    snow_line: Option<f32>,
}

const CHAINS: [ChainSpec; 3] = [
    ChainSpec {
        foot: 0.325,
        peaks: &[
            (0.035, 0.075, 0.20),
            (0.160, 0.085, 0.20),
            (0.450, 0.060, 0.20),
            (0.585, 0.135, 0.22),
            (0.670, 0.085, 0.17),
            (0.865, 0.145, 0.25),
            (0.935, 0.090, 0.18),
        ],
        rough: 0.018,
        trees: 0.0,
        seed: 11,
        snow_line: Some(0.222),
    },
    ChainSpec {
        foot: 0.385,
        peaks: &[
            (0.075, 0.115, 0.23),
            (0.285, 0.150, 0.27),
            (0.365, 0.095, 0.17),
            (0.505, 0.075, 0.20),
            (0.735, 0.125, 0.25),
            (0.800, 0.080, 0.15),
            (0.965, 0.090, 0.22),
        ],
        rough: 0.022,
        trees: 0.0,
        seed: 29,
        snow_line: Some(0.262),
    },
    ChainSpec {
        foot: 0.425,
        peaks: &[
            (0.000, 0.050, 0.20),
            (0.190, 0.085, 0.30),
            (0.420, 0.040, 0.25),
            (0.630, 0.085, 0.33),
            (0.900, 0.080, 0.30),
        ],
        rough: 0.014,
        trees: 0.0125,
        seed: 53,
        snow_line: None,
    },
];

/// Repeatable lattice hash in `[-1, 1]`, matching legacy `scenery::lattice`.
#[inline]
pub fn lattice(x: i32, y: i32, seed: u32) -> f32 {
    let mut n = (x as u32).wrapping_mul(0x9e37_79b1)
        ^ (y as u32).wrapping_mul(0x85eb_ca77)
        ^ seed.wrapping_mul(0xc2b2_ae3d);
    n = (n ^ (n >> 15)).wrapping_mul(0x2c1b_3c6d);
    n = (n ^ (n >> 12)).wrapping_mul(0x297a_2d39);
    (n ^ (n >> 15)) as f32 / (u32::MAX / 2) as f32 - 1.0
}

#[inline]
fn smooth01(t: f32) -> f32 {
    let t = clamp01(t);
    t * t * (3.0 - 2.0 * t)
}

/// 1D gradient noise in roughly `[-1, 1]`, matching legacy `scenery::wander`.
#[inline]
pub fn wander(x: f32, seed: u32) -> f32 {
    let cell = floor(x);
    let t = x - cell;
    let i = cell as i32;
    let a = lattice(i, 0, seed) * t;
    let b = lattice(i + 1, 0, seed) * (t - 1.0);
    2.0 * (a + (b - a) * (t * t * (3.0 - 2.0 * t)))
}

/// Foreground dark hill rim height as a fraction of viewport height, matching legacy `valley::rim`.
#[inline]
fn rim_raw(u: f32, x: f32) -> f32 {
    0.77 + 0.067 * sin(8.0 * u) - 0.03 * sin(19.0 * u)
        + 0.003 * wander(x * 17.0, 81)
        + 0.0014 * wander(x * 60.0, 82)
}

impl ChainSpec {
    fn summit(&self, x: f32, aspect: f32, width_scale: f32) -> (f32, f32) {
        let mut best_aside = x;
        let mut best_h = f32::NEG_INFINITY;
        for &(at, height, width) in self.peaks {
            let aside = x - at * aspect;
            let h = height * (1.0 - aside.abs() / (width * width_scale));
            if h > best_h {
                best_h = h;
                best_aside = aside;
            }
        }
        (best_aside, best_h.max(0.0))
    }

    fn skyline(&self, x: f32, aspect: f32, width_scale: f32) -> (f32, bool) {
        let bent = x + 0.016 * wander(x * 9.0, self.seed ^ 91);
        let (aside, raw_h) = self.summit(bent, aspect, width_scale);
        let rise = raw_h * (0.76 + 1.50 * raw_h);
        let mut wave = 0.19f32;
        let mut strength = self.rough;
        let mut rock = 0.0f32;
        for octave in 0..3u32 {
            let n = wander(x / wave, self.seed + octave);
            rock += strength * if octave < 2 { n } else { 0.5 - 1.7 * n.abs() };
            wave *= 0.47;
            strength *= 0.54;
        }
        let mut top = self.foot - rise - rock * (0.4 + 5.0 * rise).min(1.0);
        if self.trees > 0.0 {
            let step = self.trees * 0.36;
            let cell = floor(x / step) as i32;
            let mut tallest = 0.0f32;
            for i in (cell - 1)..=(cell + 1) {
                let size = 0.62 + 0.38 * lattice(i, 1, self.seed);
                let at = (i as f32 + 0.5 + 0.3 * lattice(i, 2, self.seed)) * step;
                let grove = smooth01((wander(at * 7.0, self.seed ^ 17) + 0.35) * (1.0 / 0.60));
                let canopy = size * grove - (x - at).abs() / (step * 0.85);
                if canopy > tallest {
                    tallest = canopy;
                }
            }
            top -= tallest * self.trees;
        }
        (top.clamp(0.02, 0.98), aside < 0.0)
    }
}

/// Cached silhouette heights (normalized `0..65535` of viewport height) for one
/// display size, rebuilt lazily inside `world_render_output`.
#[derive(Clone, Copy)]
pub struct ValleyCache {
    pub width: f32,
    pub height: f32,
    pub chunks: u8,
    pub samples_per_chunk: u8,
    pub chains_y: [[u16; PROFILE_SAMPLES]; 3],
    pub chains_lit: [[u8; PROFILE_SAMPLES]; 2],
    pub fg_y: [u16; PROFILE_SAMPLES],
    pub fg_max_y: f32,
}

impl ValleyCache {
    pub const EMPTY: Self = Self {
        width: 0.0,
        height: 0.0,
        chunks: 0,
        samples_per_chunk: 0,
        chains_y: [[0; PROFILE_SAMPLES]; 3],
        chains_lit: [[0; PROFILE_SAMPLES]; 2],
        fg_y: [0; PROFILE_SAMPLES],
        fg_max_y: 0.0,
    };

    #[inline]
    pub fn matches(&self, width: f32, height: f32) -> bool {
        self.chunks != 0 && self.width == width && self.height == height
    }

    pub fn invalidate(&mut self) {
        self.chunks = 0;
    }

    pub fn rebuild(&mut self, width: f32, height: f32) {
        self.width = width;
        self.height = height;
        let raw_chunks = ((width / TARGET_CHUNK_W) + 0.999) as usize;
        let chunks = raw_chunks.clamp(2, MAX_CHUNKS);
        let spc = ((PROFILE_SAMPLES - 1) / chunks).clamp(6, 14);
        self.chunks = chunks as u8;
        self.samples_per_chunk = spc as u8;

        let total = chunks * spc;
        let inv_total = 1.0 / total as f32;
        let aspect = (width / height.max(1.0)).clamp(0.5, 4.5);
        // Widen mountain ridges gracefully on ultrawide ratios so peaks span
        // panoramic displays continuously without isolated flat gaps.
        let width_scale = (aspect * (1.0 / 1.778)).clamp(1.0, 2.2);
        let mut fg_max = 0.77f32;
        for i in 0..=total {
            let u = i as f32 * inv_total;
            let x = u * aspect;
            for c in 0..3 {
                let (v, lit) = CHAINS[c].skyline(x, aspect, width_scale);
                self.chains_y[c][i] = (clamp01(v) * 65535.0 + 0.5) as u16;
                if c < 2 {
                    self.chains_lit[c][i] = u8::from(lit);
                }
            }
            let r = rim_raw(u, x).clamp(0.55, 0.96);
            if r > fg_max {
                fg_max = r;
            }
            self.fg_y[i] = (r * 65535.0 + 0.5) as u16;
        }
        self.fg_max_y = floor(fg_max * height + 2.0).min(height);
    }

    #[inline]
    fn y_of(&self, sample: u16) -> f32 {
        (sample as f32 * (1.0 / 65535.0)) * self.height
    }

    /// O(1) interpolated foreground hill rim y-coordinate at horizontal fraction `u`.
    #[inline]
    pub fn rim_y_at_u(&self, u: f32) -> f32 {
        let total = self.chunks as usize * self.samples_per_chunk as usize;
        if total == 0 {
            return self.height * 0.77;
        }
        let f = clamp01(u) * total as f32;
        let i0 = (f as usize).min(total);
        let i1 = (i0 + 1).min(total);
        let frac = f - i0 as f32;
        let y0 = self.y_of(self.fg_y[i0]);
        let y1 = self.y_of(self.fg_y[i1]);
        y0 + (y1 - y0) * frac
    }
}

/// Paints the full dusk sky, stars, moon, clouds, three mountain chains, dusk
/// mist veil, valley slope, foreground dark hills, telegraph poles, and conifers.
pub fn draw_valley(valley: &ValleyCache, ctx: &mut PathBudget) {
    let w = valley.width;
    let h = valley.height;
    if w <= 0.0 || h <= 0.0 || valley.chunks == 0 {
        return;
    }

    let sky_end = floor(h * 0.44).min(valley.fg_max_y);
    draw_sky_and_slope(w, h, sky_end, valley.fg_max_y);
    draw_stars_moon_and_clouds(w, h);
    draw_mountain_chains(valley, sky_end, ctx);
    draw_foreground_hills(valley, ctx);
    draw_poles_and_conifers(valley, ctx);
}

/// Integer-snapped horizontal gradient bands overlapped by 1 px so adjacent
/// sky, valley-slope, and foreground stripes never expose subpixel hairlines.
fn draw_sky_and_slope(w: f32, h: f32, sky_end: f32, fg_max_y: f32) {
    let sky_bands = 18usize;
    for i in 0..sky_bands {
        let y0 = floor(sky_end * (i as f32 / sky_bands as f32));
        let y1 = floor(sky_end * ((i + 1) as f32 / sky_bands as f32));
        let v = ((y0 + y1) * 0.5) / h;
        let sunset = (v * 3.75) * (v * 3.75) * 0.72;
        let base = blend_rgb(NIGHT, SKY, v * 6.0 + 0.17);
        let col = blend_rgb(base, DAWN, sunset);
        let band_h = ((y1 - y0).max(1.0) + 1.0).min(h - y0);
        let _ = emit_rect(LAYER, Rect::new(0.0, y0, w, band_h), rgba_f32(col, 1.0));
    }

    // Soft sunset glow concentrated around `u = 0.40` near the horizon.
    let glow_cx = w * 0.40;
    let glow_y = floor(h * 0.24);
    let glow_h = (sky_end - glow_y + 2.0).max(16.0);
    for (frac_w, alpha) in [(0.62f32, 0.08f32), (0.38, 0.09), (0.20, 0.08)] {
        let gw = w * frac_w;
        let _ = emit_sdf_box(
            LAYER,
            Rect::new(glow_cx - gw * 0.5, glow_y, gw, glow_h),
            glow_h * 0.48,
            rgba_f32(DAWN, alpha),
        );
    }

    // Quiet valley slope below the forested ridge, darkening toward the track.
    let slope_span = (fg_max_y - sky_end).max(0.0);
    if slope_span > 0.5 {
        let slope_bands = 12usize;
        for i in 0..slope_bands {
            let y0 = floor(sky_end + slope_span * (i as f32 / slope_bands as f32));
            let y1 = floor(sky_end + slope_span * ((i + 1) as f32 / slope_bands as f32));
            let v = ((y0 + y1) * 0.5) / h;
            let col = blend_rgb(HILL, NIGHT, 0.02 + (v - 0.36) * 1.65);
            let band_h = ((y1 - y0).max(1.0) + 1.0).min(h - y0);
            let _ = emit_rect(LAYER, Rect::new(0.0, y0, w, band_h), rgba_f32(col, 1.0));
        }
    }

    // Dark foreground earth below the lowest foreground hill dip.
    let fg_near = blend_rgb(NIGHT, SKY, 0.35);
    let base_span = (h - fg_max_y).max(0.0);
    if base_span > 0.5 {
        let fg_bands = 4usize;
        for i in 0..fg_bands {
            let y0 = floor(fg_max_y + base_span * (i as f32 / fg_bands as f32));
            let y1 = floor(fg_max_y + base_span * ((i + 1) as f32 / fg_bands as f32));
            let t = 0.35 + 0.65 * ((i as f32 + 0.5) / fg_bands as f32);
            let col = blend_rgb(fg_near, NIGHT, t);
            let band_h = ((y1 - y0).max(1.0) + 1.0).min(h - y0);
            let _ = emit_rect(LAYER, Rect::new(0.0, y0, w, band_h), rgba_f32(col, 1.0));
        }
    }
}

fn draw_stars_moon_and_clouds(w: f32, h: f32) {
    let moon_cx = w * 0.32;
    let moon_cy = h * 0.148;
    let m_scale = (h / 720.0).clamp(0.65, 1.15);
    let moon_r = 34.0 * m_scale;

    let star_limit_y = h * 0.20;
    let cell = (23.0 * (w / 1280.0).max(1.0)).clamp(23.0, 56.0);
    let cols = (w / cell) as i32;
    let rows = ((star_limit_y / cell) as i32).max(1);
    let mut emitted_stars = 0usize;
    for j in 0..rows {
        for i in 0..cols {
            if emitted_stars >= 24 {
                break;
            }
            if lattice(i, j, 71) > 0.68 {
                let sx = (i as f32 + 0.5 + 0.36 * lattice(i, j, 72)) * cell;
                let sy = (j as f32 + 0.5 + 0.36 * lattice(i, j, 73)) * cell;
                let dx = sx - moon_cx;
                let dy = sy - moon_cy;
                if sx < 4.0
                    || sx > w - 4.0
                    || sy < 3.0
                    || sy > star_limit_y
                    || dx * dx + dy * dy < (moon_r * 1.6) * (moon_r * 1.6)
                {
                    continue;
                }
                let r = (0.85 + 0.55 * lattice(i, j, 74)).max(0.65);
                let alpha = (0.78 * (1.0 - (sy / h) * 4.8)).clamp(0.15, 0.80);
                let _ = emit_sdf_box(
                    LAYER,
                    Rect::new(sx - r, sy - r, r * 2.0, r * 2.0),
                    r,
                    rgba_f32(LAMP, alpha),
                );
                emitted_stars += 1;
            }
        }
    }

    // Soft eight-step translucent moon halo (zero vector paths, silky radial falloff).
    for (mult, alpha) in [
        (4.2f32, 0.020f32),
        (3.5, 0.024),
        (2.9, 0.028),
        (2.4, 0.034),
        (2.0, 0.042),
        (1.65, 0.052),
        (1.38, 0.064),
        (1.18, 0.078),
    ] {
        let hr = moon_r * mult;
        let _ = emit_sdf_box(
            LAYER,
            Rect::new(moon_cx - hr, moon_cy - hr, hr * 2.0, hr * 2.0),
            hr,
            rgba_f32(LAMP, alpha),
        );
    }

    let moon_rgb = blend_rgb(LAMP, RED, 0.08);
    let cloud_rgb = blend_rgb(SKY, RED, 0.42);
    let _ = emit_sdf_box(
        LAYER,
        Rect::new(
            moon_cx - moon_r,
            moon_cy - moon_r,
            moon_r * 2.0,
            moon_r * 2.0,
        ),
        moon_r,
        rgba_f32(moon_rgb, 1.0),
    );
    for (ox, oy, cr) in [
        (-11.0f32, -9.0f32, 11.0f32),
        (7.0, -16.0, 7.0),
        (13.0, 2.0, 9.0),
        (-4.0, 11.0, 6.0),
        (-21.0, 5.0, 5.0),
    ] {
        let r = cr * m_scale;
        let _ = emit_sdf_box(
            LAYER,
            Rect::new(
                moon_cx + ox * m_scale - r,
                moon_cy + oy * m_scale - r,
                r * 2.0,
                r * 2.0,
            ),
            r,
            rgba_f32(cloud_rgb, 0.10),
        );
    }

    for (ox, oy, half, thick) in [
        (-34.0f32, 15.0f32, 62.0f32, 2.6f32),
        (-72.0, 22.0, 50.0, 2.0),
        (58.0, 27.0, 76.0, 2.8),
        (36.0, 35.0, 44.0, 1.8),
    ] {
        let hw = half * m_scale;
        let ht = (thick * m_scale).max(1.2);
        let _ = emit_sdf_box(
            LAYER,
            Rect::new(
                moon_cx + ox * m_scale - hw,
                moon_cy + oy * m_scale - ht,
                hw * 2.0,
                ht * 2.0,
            ),
            ht,
            rgba_f32(cloud_rgb, 0.78),
        );
    }
}

fn draw_mountain_chains(valley: &ValleyCache, sky_end: f32, ctx: &mut PathBudget) {
    let w = valley.width;
    let h = valley.height;
    let chunks = valley.chunks as usize;
    let spc = valley.samples_per_chunk as usize;
    let total = chunks * spc;
    let inv_total = 1.0 / total as f32;
    let dusk = |t: f32| blend_rgb(SKY, DAWN, t);

    let chain_colors = [
        (
            dusk(0.23),
            dusk(0.45),
            96u8,
            Some((
                blend_rgb(dusk(0.85), LAMP, 0.35),
                blend_rgb(dusk(0.40), STEEL, 0.25),
            )),
        ),
        (
            blend_rgb(SKY, NIGHT, 0.30),
            dusk(0.24),
            88u8,
            Some((
                blend_rgb(dusk(0.50), STEEL, 0.35),
                blend_rgb(dusk(0.10), STEEL, 0.20),
            )),
        ),
        (
            blend_rgb(HILL, NIGHT, 0.18),
            blend_rgb(HILL, DAWN, 0.07),
            0,
            None,
        ),
    ];

    let mut poly = [[0.0f32; 2]; 20];
    let mut exact_poly = [[0.0f32; 2]; 20];
    let mut sub_poly = [[0.0f32; 2]; 20];
    // Extend every chain's skirt cleanly behind the valley slope so orange
    // horizon sky can never peek out below far or mid mountains on ultrawide.
    let skirt_target = (sky_end + 2.0).min(h);

    for c in 0..3 {
        let (shade_rgb, lit_rgb, lit_alpha, snow_pair) = chain_colors[c];

        // Softly stepped atmospheric dusk haze veil before Chain 2 (avoids hard top edge).
        if c == 2 {
            let haze_rgb = dusk(0.42);
            let y0 = floor(h * 0.30);
            let y1 = floor(h * 0.34);
            let y2 = floor(h * 0.38);
            for (top, bot, alpha) in [
                (y0, y1, 0.045f32),
                (y1, y2, 0.095),
                (y2, skirt_target, 0.14),
            ] {
                let band_h = (bot - top).max(1.0).min(h - top);
                let _ = emit_rect(
                    LAYER,
                    Rect::new(0.0, top, w, band_h),
                    rgba_f32(haze_rgb, alpha),
                );
            }
        }

        for ch in 0..chunks {
            let i0 = ch * spc;
            let i1 = (ch + 1) * spc;
            let x0 = floor(i0 as f32 * inv_total * w + 0.5);
            let x1 = floor(i1 as f32 * inv_total * w + 0.5);
            let x_left = if ch == 0 { 0.0 } else { (x0 - 0.5).max(0.0) };
            let x_right = if ch + 1 == chunks {
                w
            } else {
                (x1 + 0.5).min(w)
            };

            let mut min_y = h;
            let mut max_y = skirt_target;
            let mut n = 0usize;
            for i in i0..=i1 {
                let exact_x = if i == i0 {
                    x0
                } else if i == i1 {
                    x1
                } else {
                    i as f32 * inv_total * w
                };
                let x = if i == i0 {
                    x_left
                } else if i == i1 {
                    x_right
                } else {
                    exact_x
                };
                let y = valley.y_of(valley.chains_y[c][i]);
                if y < min_y {
                    min_y = y;
                }
                if y + 2.0 > max_y {
                    max_y = (y + 2.0).min(h);
                }
                poly[n] = [x, y];
                exact_poly[n] = [exact_x, y];
                n += 1;
            }
            // Keep tile height <= 640 logical px (<= 1920 dev px at 3x) while still
            // reaching past `sky_end` on every aspect ratio up to 7680x2160.
            let bottom = max_y.min(min_y + 640.0).min(h);
            poly[n] = [x_right, bottom];
            poly[n + 1] = [x_left, bottom];
            emit_cw_polygon(
                ctx,
                &poly[..n + 2],
                PathStyle::filled(rgba_u32_rgb(shade_rgb, 255)),
            );

            // Batch all sunlit left-facing flanks inside this chunk into ONE CW path.
            // Uses exact chunk endpoints (zero overlap) and extends down to `bottom`
            // so translucent flanks never double-blend at chunk seams or cut off mid-face.
            if c < 2 && ctx.used < VALLEY_DECOR_LIMIT {
                ctx.buf.clear();
                let mut run_start = None;
                for idx in 0..=spc {
                    let gi = i0 + idx;
                    let is_lit = valley.chains_lit[c][gi] != 0;
                    if is_lit && run_start.is_none() {
                        run_start = Some(idx);
                    }
                    if !is_lit || idx == spc {
                        if let Some(s) = run_start.take() {
                            let e = if is_lit { idx } else { idx - 1 };
                            if e > s {
                                let mut sn = 0usize;
                                for k in s..=e {
                                    sub_poly[sn] = exact_poly[k];
                                    sn += 1;
                                }
                                let bot_rx = if e < spc {
                                    let spur = (bottom - exact_poly[e][1]).max(0.0) * 0.14;
                                    (exact_poly[e][0] + spur).min(exact_poly[e + 1][0])
                                } else {
                                    exact_poly[e][0]
                                };
                                sub_poly[sn] = [bot_rx, bottom];
                                sub_poly[sn + 1] = [exact_poly[s][0], bottom];
                                push_cw_polygon(&mut ctx.buf, &sub_poly[..sn + 2]);
                            }
                        }
                    }
                }
                path_emit(ctx, PathStyle::filled(rgba_u32_rgb(lit_rgb, lit_alpha)));
            }

            // Batch all snow caps above `snow_line` inside this chunk into ONE CW path.
            if let (Some(line_frac), Some((snow_lit, snow_shade))) =
                (CHAINS[c].snow_line, snow_pair)
            {
                if ctx.used < VALLEY_DECOR_LIMIT {
                    let line_y = line_frac * h;
                    ctx.buf.clear();
                    let mut lit_votes = 0usize;
                    let mut total_votes = 0usize;
                    let mut run_start = None;
                    for idx in 0..=spc {
                        let above = exact_poly[idx][1] < line_y - 1.5;
                        if above && run_start.is_none() {
                            run_start = Some(idx);
                        }
                        if !above || idx == spc {
                            if let Some(s) = run_start.take() {
                                let e = if above { idx } else { idx - 1 };
                                if e > s {
                                    let mut sn = 0usize;
                                    for k in s..=e {
                                        sub_poly[sn] = exact_poly[k];
                                        sn += 1;
                                        total_votes += 1;
                                        if valley.chains_lit[c][i0 + k] != 0 {
                                            lit_votes += 1;
                                        }
                                    }
                                    sub_poly[sn] = [exact_poly[e][0], line_y];
                                    sub_poly[sn + 1] = [exact_poly[s][0], line_y];
                                    push_cw_polygon(&mut ctx.buf, &sub_poly[..sn + 2]);
                                }
                            }
                        }
                    }
                    if !ctx.buf.is_empty() {
                        let snow_rgb = if lit_votes * 2 >= total_votes {
                            snow_lit
                        } else {
                            snow_shade
                        };
                        path_emit(ctx, PathStyle::filled(rgba_u32_rgb(snow_rgb, 224)));
                    }
                }
            }
        }
    }
}

fn draw_foreground_hills(valley: &ValleyCache, ctx: &mut PathBudget) {
    let w = valley.width;
    let h = valley.height;
    let chunks = valley.chunks as usize;
    let spc = valley.samples_per_chunk as usize;
    let total = chunks * spc;
    let inv_total = 1.0 / total as f32;
    let fg_near = blend_rgb(NIGHT, SKY, 0.35);
    let fg_fill = PathStyle::filled(rgba_u32_rgb(fg_near, 255));
    let mut poly = [[0.0f32; 2]; 20];

    for ch in 0..chunks {
        let i0 = ch * spc;
        let i1 = (ch + 1) * spc;
        let x0 = i0 as f32 * inv_total * w;
        let x1 = i1 as f32 * inv_total * w;
        let x_left = if ch == 0 { 0.0 } else { (x0 - 0.5).max(0.0) };
        let x_right = if ch + 1 == chunks {
            w
        } else {
            (x1 + 0.5).min(w)
        };

        let mut min_y = h;
        let mut n = 0usize;
        for i in i0..=i1 {
            let x = if i == i0 {
                x_left
            } else if i == i1 {
                x_right
            } else {
                i as f32 * inv_total * w
            };
            let y = valley.y_of(valley.fg_y[i]);
            if y < min_y {
                min_y = y;
            }
            poly[n] = [x, y];
            n += 1;
        }
        let bottom = (valley.fg_max_y + 1.0).min(min_y + 580.0).min(h);
        if bottom <= min_y + 0.5 {
            continue;
        }
        poly[n] = [x_right, bottom];
        poly[n + 1] = [x_left, bottom];
        emit_cw_polygon(ctx, &poly[..n + 2], fg_fill);
    }
}

/// Conifer clumps and telegraph poles standing along the foreground hill crest.
fn draw_poles_and_conifers(valley: &ValleyCache, ctx: &mut PathBudget) {
    let w = valley.width;
    let h = valley.height;
    let scale = (h / 720.0).clamp(0.65, 1.15);
    let back_rgb = blend_rgb(NIGHT, HILL, 0.34);
    let front_rgb = blend_rgb(NIGHT, HILL, 0.06);

    for n in 0..6i32 {
        let u = 0.095 + n as f32 * 0.16;
        let ground_y = valley.rim_y_at_u(u) + h * 0.045;
        let px = w * u;
        let py = ground_y.max(h * (0.865 + 0.047 * sin(n as f32 * 4.0)));

        if n % 2 == 1 {
            let pole_x = px - 28.0 * scale;
            let pole_h = 102.0 * scale;
            let _ = emit_rect(
                LAYER,
                Rect::new(pole_x - 1.5 * scale, py - pole_h, 3.0 * scale, pole_h),
                rgba_f32(NIGHT, 1.0),
            );
            for bar_y in [83.0f32, 95.0] {
                let y = py - bar_y * scale;
                let _ = emit_rect(
                    LAYER,
                    Rect::new(
                        pole_x - 13.0 * scale,
                        y - 1.5 * scale,
                        26.0 * scale,
                        3.0 * scale,
                    ),
                    rgba_f32(NIGHT, 1.0),
                );
                for ins_x in [18.0f32, 38.0] {
                    let ix = px - ins_x * scale;
                    let _ = emit_rect(
                        LAYER,
                        Rect::new(ix - 1.5 * scale, y - 4.5 * scale, 3.0 * scale, 3.0 * scale),
                        rgba_f32(STEEL, 1.0),
                    );
                }
            }
        }

        // Five crisp 2-tier CW conifers per row (`5 * 8 = 40 <= 96` commands).
        for (row, rgb) in [(0i32, back_rgb), (1i32, front_rgb)] {
            ctx.buf.clear();
            for i in 0..5i32 {
                let ox = ((i - 2) as f32 * 22.0 + row as f32 * 9.0 - 4.0) * scale;
                let tall = (26.0 + ((i * 17 + n * 23 + row * 11) % 36) as f32) * scale;
                let fx = px + ox;
                let fy = py + (4.0 + row as f32 * 7.0) * scale - ox.abs() * 0.14;
                push_cw_conifer(&mut ctx.buf, fx, fy, tall);
            }
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(rgb, 255)));
        }
    }
}

/// Pushes a 2-tier drooping conifer silhouette in strictly clockwise screen order
/// (`8` commands) so overlapping trees add cleanly under `NonZero`.
#[inline(never)]
fn push_cw_conifer(path: &mut crate::paint::PathBuf, fx: f32, fy: f32, tall: f32) {
    if path.remaining() < 8 || tall < 4.0 {
        return;
    }
    let tip = fy - tall;
    let w1 = tall * 0.16;
    let w2 = tall * 0.25;
    let y1 = fy - tall * 0.50;
    let base = fy - tall * 0.04;
    path_move(path, [fx, tip]);
    path_line(path, [fx + w1, y1]);
    path_line(path, [fx + w1 * 0.54, y1 - tall * 0.04]);
    path_line(path, [fx + w2, base]);
    path_line(path, [fx - w2, base]);
    path_line(path, [fx - w1 * 0.54, y1 - tall * 0.04]);
    path_line(path, [fx - w1, y1]);
    path_close(path);
}
