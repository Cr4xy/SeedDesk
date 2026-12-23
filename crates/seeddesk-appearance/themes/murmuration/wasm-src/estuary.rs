//! The calm evening behind the flock: a bright sky around a low sun, rolling
//! hills in haze, the sun's path on the water, and reeds on the near bank.
//!
//! Places down the display are parts of its height. Sizes, and distances from
//! the sun, are parts of [`Easel::unit`], which is the height as well unless
//! the display stands upright: a wide one shows more land, not longer shapes.
//! A curved shape is drawn in pieces that meet on whole device pixels, as one
//! larger than the host's tiles would be blurred.

use seeddesk_theme_kit::math::{clamp, clamp01, floor, sin, smoothstep, sqrt};
use seeddesk_theme_kit::noise::gradient_noise_1d;
use seeddesk_theme_kit::rand::hash_cell;
use seeddesk_theme_sdk::{
    emit_rect, emit_sdf_box, pack_rgba_u32, scale_factor, DecorationLayer, PathStyle, Rect,
    VectorPathBuilder,
};

type Ink = [f32; 3];

const fn ink(rgb: u32) -> Ink {
    let [_, r, g, b] = rgb.to_be_bytes();
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0]
}

const DUSK: Ink = ink(0x0051_4479);
const PEACH: Ink = ink(0x00ff_af80);
const SUN: Ink = ink(0x00ff_f2be);
const WATER: Ink = ink(0x0050_4b76);
const BANK: Ink = ink(0x0023_1d40);

const HORIZON: f32 = 0.763;
/// Where the sun stands: a part of the width, and of the height.
const SUN_AT: [f32; 2] = [0.71, HORIZON - 0.086];
/// The ordinary display the shape of the hills was drawn for.
const ASPECT: f32 = 16.0 / 9.0;

const SKY_BANDS: usize = 44;
const WATER_BANDS: usize = 16;
const HALOS: usize = 11;
/// The widest piece of a shape, in device pixels: below the host's 2048, with
/// room for grass that leans out of its piece.
const PIECE: f32 = 1_900.0;

const LAYER: DecorationLayer = DecorationLayer::Background;

fn mix(a: Ink, b: Ink, share: f32) -> Ink {
    let share = clamp01(share);
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * share)
}

fn solid([r, g, b]: Ink) -> [f32; 4] {
    [r, g, b, 1.0]
}

fn sheer([r, g, b]: Ink, alpha: f32) -> [f32; 4] {
    [r, g, b, clamp01(alpha)]
}

/// Four numbers from 0 to 1, the same ones every time.
fn chances(seed: u32, index: usize) -> [f32; 4] {
    let drawn = hash_cell(seed, [index as i32]);
    drawn.to_be_bytes().map(|byte| f32::from(byte) / 255.0)
}

/// The curve through `points`, which go from left to right, above `x`.
fn curve(points: &[[f32; 2]], x: f32) -> f32 {
    let last = points.len() - 1;
    let after = points.iter().position(|point| point[0] > x);
    let leg = after.unwrap_or(last).clamp(1, last) - 1;
    let [a, b, c, d] =
        [leg.saturating_sub(1), leg, leg + 1, (leg + 2).min(last)].map(|index| points[index]);
    let t = clamp01((x - b[0]) / (c[0] - b[0]));
    let [a, b, c, d] = [a[1], b[1], c[1], d[1]];
    b + 0.5 * t * (c - a + t * (2.0 * a - 5.0 * b + 4.0 * c - d + t * (3.0 * (b - c) + d - a)))
}

/// The top of one chain of hills, `aside` from the sun.
fn ridge(chain: usize, aside: f32) -> f32 {
    let x = aside / ASPECT;
    // Level under the sun, and no higher however wide the display.
    let away = sqrt(x * x + 0.0009) - 0.03;
    let away = away / (1.0 + (away - 0.7).max(0.0));
    let u = (x + SUN_AT[0]) * 13.0 + chain as f32 * 4.0;
    let swell = 0.15 + 0.047 * sin(u) + 0.024 * sin(2.7 * u);
    HORIZON + 0.036 * chain as f32 - 0.009 - away * swell
}

/// A low tongue of land from `from` to `to`, parts of the display's width.
struct Tongue {
    from: f32,
    to: f32,
    top: &'static [[f32; 2]],
    foot: &'static [[f32; 2]],
    ink: Ink,
}

fn tongues() -> [Tongue; 3] {
    let hazy = |share: f32| mix(BANK, WATER, share);
    [
        Tongue {
            from: 0.0,
            to: 0.265,
            top: &[
                [-0.02, 0.8],
                [0.05, 0.806],
                [0.12, 0.818],
                [0.2, 0.826],
                [0.265, 0.836],
            ],
            foot: &[[-0.02, 0.846], [0.09, 0.843], [0.18, 0.838], [0.265, 0.836]],
            ink: mix(hazy(0.62), PEACH, 0.14),
        },
        Tongue {
            from: 0.82,
            to: 1.0,
            top: &[[0.82, 0.884], [0.89, 0.873], [0.96, 0.86], [1.02, 0.852]],
            foot: &[[0.82, 0.884], [0.89, 0.887], [0.96, 0.892], [1.02, 0.896]],
            ink: mix(hazy(0.5), PEACH, 0.08),
        },
        Tongue {
            from: 0.0,
            to: 0.345,
            top: &[
                [-0.02, 0.858],
                [0.06, 0.863],
                [0.15, 0.881],
                [0.25, 0.895],
                [0.345, 0.914],
            ],
            foot: &[[-0.02, 0.932], [0.12, 0.925], [0.24, 0.917], [0.345, 0.914]],
            ink: hazy(0.3),
        },
    ]
}

/// The near bank, from which the reeds grow.
const NEAR_BANK: [[f32; 2]; 9] = [
    [-0.02, 0.915],
    [0.08, 0.922],
    [0.2, 0.941],
    [0.34, 0.957],
    [0.5, 0.972],
    [0.64, 0.972],
    [0.78, 0.952],
    [0.9, 0.928],
    [1.02, 0.914],
];

struct Easel {
    width: f32,
    height: f32,
    unit: f32,
    /// Device pixels to a logical one.
    device: f32,
}

impl Easel {
    /// The nearest edge between two device pixels.
    fn crisp(&self, value: f32) -> f32 {
        floor(value * self.device + 0.5) / self.device
    }

    /// Fills the whole width from `top` to `bottom`, parts of the height.
    fn band(&self, top: f32, bottom: f32, color: [f32; 4]) {
        let top = self.crisp(top * self.height);
        let high = self.crisp(bottom * self.height) - top;
        if high > 0.0 {
            emit_rect(LAYER, Rect::new(0.0, top, self.width, high), color);
        }
    }

    /// A box with round ends around `x`, a logical place, and `y`, a part of
    /// the height.
    fn pill(&self, x: f32, y: f32, [wide, high]: [f32; 2], color: [f32; 4]) {
        let wide = wide * self.unit;
        let high = (high * self.unit).max(1.0 / self.device);
        let left = x - wide * 0.5;
        if left < self.width && left + wide > 0.0 {
            let rect = Rect::new(left, y * self.height - high * 0.5, wide, high);
            emit_sdf_box(LAYER, rect, high.min(wide) * 0.5, color);
        }
    }

    /// Fills what lies between two lines from `from` to `to`, all in parts of
    /// the display.
    fn land(
        &self,
        [from, to]: [f32; 2],
        color: Ink,
        top: impl Fn(f32) -> f32,
        foot: impl Fn(f32) -> f32,
        foot_points: usize,
    ) {
        const MOST: usize = 24;
        let style = PathStyle::filled(pack_rgba_u32(solid(color)));
        let (from, to) = (from * self.width, to * self.width);
        let pieces = ((to - from) * self.device / PIECE) as usize + 1;
        let edge = |piece: usize| {
            self.crisp(from + (to - from) * piece as f32 / pieces as f32) / self.width
        };
        let mut path = VectorPathBuilder::<{ 2 * MOST + 2 }>::new();
        let foot_points = foot_points / pieces + 1;
        // A point for each so much of the height, in however many pieces.
        let points = (to - from) / (self.unit * 0.055) / pieces as f32;
        let points = (points as usize + 1).clamp(2, MOST);
        for piece in 0..pieces {
            let (left, right) = (edge(piece), edge(piece + 1));
            let line = |index: usize, of: usize| left + (right - left) * index as f32 / of as f32;
            let point = |x: f32, y: f32| [x * self.width, y * self.height];
            path.clear();
            path.move_to(point(left, top(left)));
            let first = line(1, points);
            let mut next = point(first, top(first));
            let mut tallest = (foot(left) - top(left)).max(foot(first) - next[1] / self.height);
            for index in 1..points {
                let bend = next;
                let x = line(index + 1, points);
                let y = top(x);
                next = point(x, y);
                tallest = tallest.max(foot(x) - y);
                // Rounded at each point, and through the last.
                let end = if index + 1 == points {
                    next
                } else {
                    [(bend[0] + next[0]) * 0.5, (bend[1] + next[1]) * 0.5]
                };
                path.quad_to(bend, end);
            }
            // Hills lie below the horizon in places.
            if tallest * self.height * self.device < 0.5 {
                continue;
            }
            for index in (0..=foot_points).rev() {
                let x = line(index, foot_points);
                path.line_to(point(x, foot(x)));
            }
            // One the host refuses is only missing from the picture.
            let _ = path.emit(LAYER, &style);
        }
    }

    /// The sky's colour far from the sun, `y` down the display.
    fn air(&self, y: f32) -> Ink {
        let high = (1.0 - y / HORIZON).max(0.0);
        let below = y - SUN_AT[1];
        let glow = 1.0 / (3.36 + 13.0 * below * below);
        mix(mix(DUSK, PEACH, 1.0 - high * high), SUN, glow * 0.7)
    }

    fn sky(&self) {
        for band in 0..SKY_BANDS {
            let edge = |band: usize| HORIZON * band as f32 / SKY_BANDS as f32;
            let middle = (edge(band) + edge(band + 1)) * 0.5;
            self.band(edge(band), edge(band + 1), solid(self.air(middle)));
        }
        let sun = SUN_AT[0] * self.width;
        for halo in 0..HALOS {
            // As wide as the glow is this bright.
            let bright = 0.34 + 0.6 * halo as f32 / (HALOS - 1) as f32;
            let reach = sqrt((1.0 / bright - 1.0) / 4.2);
            // On a display less wide than usual the glow is smaller, or it
            // would take up most of what one picture may cover.
            let reach = reach * (self.width / ASPECT / self.unit).min(1.0);
            let size = [reach * 2.0, reach * 2.0 / 1.45];
            self.pill(sun, SUN_AT[1], size, sheer(SUN, 0.046));
        }
        self.wisps();
        let disc = (self.width.min(self.height) * 0.065).min(128.0) * 2.0 / self.unit;
        self.pill(sun, SUN_AT[1], [disc; 2], solid(mix(SUN, PEACH, 0.08)));
    }

    /// High clouds drawn out along the wind.
    fn wisps(&self) {
        const WISPS: usize = 26;
        for wisp in 0..WISPS {
            let [x, y, long, thick] = chances(720, wisp);
            // They gather on the side away from the sun.
            let x = x * (0.35 + 0.65 * x);
            let y = 0.15 + 0.42 * y + 0.03 * x;
            let long = 0.18 + 0.5 * long;
            let alpha = 0.055 + 0.05 * (1.0 - x);
            for (share, drop) in [(1.0, 0.0), (0.62, 0.0035)] {
                let size = [long * share, (0.004 + 0.007 * thick) * (1.4 - share * 0.7)];
                let shift = (1.0 - share) * 0.3 * long * self.unit;
                self.pill(x * self.width + shift, y - drop, size, sheer(SUN, alpha));
            }
        }
    }

    fn water(&self) {
        let deep = 1.0 - HORIZON;
        for band in 0..WATER_BANDS {
            // Thin bands near the horizon, wide ones near the shore.
            let edge = |band: usize| {
                let part = band as f32 / WATER_BANDS as f32;
                HORIZON + deep * part * (0.4 + 0.6 * part)
            };
            let depth = ((edge(band) + edge(band + 1)) * 0.5 - HORIZON) / deep;
            let color = mix(WATER, PEACH, 0.84 - depth);
            self.band(edge(band), edge(band + 1), solid(color));
        }
    }

    fn hills(&self) {
        for chain in 0..3 {
            let color = mix(BANK, PEACH, 0.66 - 0.217 * chain as f32);
            let foot = HORIZON + 0.012 * chain as f32;
            let top = |x: f32| {
                let aside = (x - SUN_AT[0]) * self.width / self.unit;
                ridge(chain, aside).min(foot)
            };
            self.land([0.0, 1.0], color, top, |_| foot, 0);
            // Haze lies along their feet.
            for reach in [0.045, 0.028, 0.013] {
                let alpha = 0.1 - 0.025 * chain as f32;
                self.band(foot - reach, foot, sheer(mix(PEACH, SUN, 0.25), alpha));
            }
        }
        // They stand on their heads in the water.
        for (reach, alpha) in [(0.05, 0.13), (0.034, 0.13), (0.018, 0.13)] {
            let foot = HORIZON + 0.024;
            self.band(foot, foot + reach, sheer(mix(BANK, PEACH, 0.42), alpha));
        }
    }

    /// The sun's path, and the light on the waves beside it.
    fn glitter(&self) {
        const ROWS: usize = 12;
        const GLINTS: usize = 120;
        const RIPPLES: usize = 44;
        let sun = SUN_AT[0] * self.width;
        let deep = 1.0 - HORIZON;
        let warm = |depth: f32| mix(SUN, PEACH, 0.4 * depth);
        for row in 0..ROWS {
            let far = deep * (row as f32 + 0.5) / ROWS as f32;
            let wide = 0.055 + 0.27 * far;
            for share in [2.3, 1.2] {
                let high = deep / ROWS as f32 * self.height / self.unit;
                let color = sheer(warm(far / deep), 0.075);
                self.pill(sun, HORIZON + far, [wide * share, high], color);
            }
        }
        for glint in 0..GLINTS + RIPPLES {
            let [down, aside, long, bright] = chances(730, glint);
            // The near bank hides the rest.
            let depth = down * (0.3 + 0.6 * down);
            let far = deep * depth;
            let y = HORIZON + 0.004 + far;
            let aside = aside * 2.0 - 1.0;
            let high = 0.0013 + 0.0032 * depth;
            if glint < GLINTS {
                let wide = (0.055 + 0.27 * far) * 1.5;
                let place = sun + aside * wide * self.unit;
                let long = (0.25 + 0.75 * long) * (0.02 + 0.55 * far);
                let alpha = (1.0 - 0.75 * aside * aside) * (0.45 + 0.5 * bright);
                self.pill(place, y, [long, high], sheer(warm(depth), alpha));
            } else {
                let place = (aside * 0.5 + 0.5) * self.width;
                let long = (0.4 + 0.6 * long) * (0.05 + 1.1 * far);
                let color = if bright > 0.45 { PEACH } else { WATER };
                self.pill(place, y, [long, high], sheer(color, 0.24));
            }
        }
    }

    fn banks(&self) {
        for tongue in tongues() {
            let ends = [tongue.from, tongue.to];
            let top = |x: f32| curve(tongue.top, x);
            let foot = |x: f32| curve(tongue.foot, x);
            // The water returns it paler, a little below.
            let paler = mix(tongue.ink, mix(WATER, PEACH, 0.6), 0.6);
            self.land(
                ends,
                paler,
                foot,
                |x| foot(x) + (foot(x) - top(x)) * 0.35,
                8,
            );
            self.land(ends, tongue.ink, top, foot, 5);
            if tongue.from == 0.0 && tongue.to > 0.3 {
                self.reeds(ends, tongue.ink, 0.7, top);
            }
        }
        let top = |x: f32| curve(&NEAR_BANK, x);
        self.reeds([0.0, 1.0], BANK, 1.0, top);
        self.land([0.0, 1.0], BANK, top, |_| 1.0, 0);
    }

    /// Reeds in groves along the line `top`.
    fn reeds(&self, [from, to]: [f32; 2], color: Ink, size: f32, top: impl Fn(f32) -> f32) {
        const MOST: f32 = 110.0;
        const REED: usize = 3;
        let style = PathStyle::filled(pack_rgba_u32(solid(color)));
        let wide = (to - from) * self.width;
        let count = (wide / self.unit * 50.0 / size).min(MOST) as usize;
        let unit = self.unit / 720.0 * size;
        let mut path = VectorPathBuilder::<120>::new();
        let mut began = 0.0;
        let draw = |path: &mut VectorPathBuilder<120>| {
            if !path.is_empty() {
                let _ = path.emit(LAYER, &style);
                path.clear();
            }
        };
        for reed in 0..count {
            let [apart, tall, lean, _] = chances(740, reed);
            let along = (reed as f32 + apart) / count as f32;
            let x = from + (to - from) * along;
            let place = x * self.width;
            let grove = gradient_noise_1d(742, place / self.unit * 7.0);
            let grove = smoothstep(-0.25, 0.4, grove);
            // The thin tip of a tongue stays bare sand.
            let bare = if to < 1.0 {
                smoothstep(1.0, 0.8, along)
            } else {
                1.0
            };
            let tall = (6.0 + 14.0 * tall) * grove * bare * unit;
            if tall < unit {
                continue;
            }
            if path.remaining() < REED || (place - began) * self.device > PIECE * 0.5 {
                draw(&mut path);
            }
            if path.is_empty() {
                began = place;
            }
            let foot = top(x) * self.height + 1.5 * unit;
            let tip = [place + tall * (0.5 * lean - 0.08), foot - tall];
            let half = 0.75 * unit;
            path.move_to([place - half, foot])
                .quad_to([place - half, foot - tall * 0.6], tip)
                .quad_to([place + half, foot - tall * 0.55], [place + half, foot]);
        }
        draw(&mut path);
    }
}

/// Draws the estuary on a display of this size.
pub fn draw([width, height]: [f32; 2]) {
    let easel = Easel {
        width,
        height,
        unit: height.min(width * 0.75),
        device: clamp(scale_factor(), 0.1, 16.0),
    };
    easel.sky();
    easel.water();
    easel.hills();
    easel.glitter();
    easel.banks();
}
