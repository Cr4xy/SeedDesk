//! The paper with its torn edge, the coating brushed onto it, the print it
//! shows once washed and the marks printed in its margin.

use seeddesk_theme_kit::geom2d::ellipse;
use seeddesk_theme_kit::math::{clamp, clamp01, floor, lerp, sqrt};
use seeddesk_theme_kit::rand::{hash_cell, hash_f32};
use seeddesk_theme_sdk::{
    emit_material_pass, emit_rect, pack_rgba_u32, DecorationLayer, LineJoin, PathStyle, Rect,
    Stroke,
};

use crate::print::{CELL_COLUMNS, MOST_HALF_DOSES, STENCIL_CELLS};
use crate::stencil::{self, ASPECT};
use crate::Outline;

const BACKGROUND: DecorationLayer = DecorationLayer::Background;

const fn hex(rgb: u32, alpha: f32) -> [f32; 4] {
    let [_, r, g, b] = rgb.to_be_bytes();
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, alpha]
}

/// Left, top, right and bottom.
pub type Area = [f32; 4];

const PAPER: [f32; 4] = hex(0xff_f4d7, 1.0);
const SHADOW: [f32; 4] = hex(0x05_1a29, 0.17);
const EMULSION: [f32; 4] = hex(0x08_2957, 1.0);
const INK: [f32; 4] = hex(0x0e_679e, 1.0);
const CYAN: [f32; 4] = hex(0x5e_d6e7, 1.0);
const IVORY: [f32; 4] = hex(0xff_fce5, 1.0);
const GOLD: [f32; 4] = hex(0xff_c164, 1.0);

/// Left of the sheet the desktop's icons stand, above and below it the bar
/// may.
const ICONS: f32 = 144.0;
/// The sheet takes at most this much of a display's width, stands this far
/// from its right edge at least, and is never wider than this.
const SHARE: f32 = 0.6;
const RIGHT: f32 = 60.0;
const WIDEST: f32 = 960.0;
/// The bare paper around the coating.
const MARGIN: f32 = 40.0;
/// A smaller display has no room for a sheet.
pub const LEAST_DISPLAY: [f32; 2] = [640.0, 360.0];

/// How far the torn edge and the brush's bristles reach past their line.
const TORN: f32 = 6.5;
const BRISTLES: f32 = 7.0;
/// Between two points of a ragged edge at least, and how many points all four
/// sides share at most.
const LEAST_PITCH: f32 = 13.0;
const POINTS: f32 = 330.0;
/// One outline follows an edge no farther than this, so that it stays sharp
/// and its tile small on a dense display.
const LONGEST: f32 = 540.0;

fn mix(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    core::array::from_fn(|channel| lerp(a[channel], b[channel], t))
}

/// The colour of coating that received this many half doses: the blue first
/// takes ink, then cyan, and at last turns as pale as the paper. The print's
/// material follows the same curve.
fn tone(half_doses: f32) -> [f32; 4] {
    let light = half_doses * half_doses;
    let t = light / (1.0 + light);
    if t < 0.25 {
        mix(EMULSION, INK, sqrt(4.0 * t))
    } else if t < 0.55 {
        mix(INK, CYAN, (t - 0.25) / 0.30)
    } else {
        mix(CYAN, IVORY, clamp01((t - 0.55) / 0.30))
    }
}

pub struct Sheet {
    paper: Area,
    /// Where the paper is coated, on whole device pixels.
    pub coat: Area,
    scale: f32,
}

impl Sheet {
    /// The sheet on a display `width` by `height` at `scale`: right of the
    /// icons, three parts wide to two high, as large as leaves room around.
    pub fn on([width, height]: [f32; 2], scale: f32) -> Option<Self> {
        if !(width >= LEAST_DISPLAY[0] && height >= LEAST_DISPLAY[1] && scale > 0.0) {
            return None;
        }
        let wide = (width * SHARE).min((height - ICONS) / ASPECT).min(WIDEST);
        let high = wide * ASPECT;
        let left = ((width - wide) * 0.8).min(width - wide - RIGHT);
        let top = (height - high) * 0.5;
        let mut sheet = Self {
            paper: [
                left - MARGIN,
                top - MARGIN,
                left + wide + MARGIN,
                top + high + MARGIN,
            ],
            coat: [left, top, left + wide, top + high],
            scale,
        };
        sheet.paper = sheet.paper.map(|edge| sheet.snap(edge));
        sheet.coat = sheet.coat.map(|edge| sheet.snap(edge));
        Some(sheet)
    }

    /// The width of one of the print's cells.
    pub fn cell(&self) -> f32 {
        (self.coat[2] - self.coat[0]) / CELL_COLUMNS as f32
    }

    /// Where the stencil stands, its top left corner in cells, when it hangs
    /// with that corner at `at`.
    pub fn cells_at(&self, at: [f32; 2]) -> [i32; 2] {
        let cell = self.cell();
        [0, 1].map(|axis| floor((at[axis] - self.coat[axis]) / cell + 0.5) as i32)
    }

    /// The stencil, as wide as it is in cells.
    pub fn stencil_width(&self) -> f32 {
        self.cell() * STENCIL_CELLS
    }

    /// The stencil hung beside a window's right edge, `window` being its left,
    /// top, right and bottom on this display, which is `width` wide.
    pub fn stencil_beside(&self, window: Area, width: f32) -> stencil::Place {
        let stencil = self.stencil_width();
        stencil::Place {
            at: [
                window[2].min(width) + 12.0,
                (window[1] + window[3]) * 0.5 - stencil * ASPECT * 0.5,
            ],
            width: stencil,
        }
    }

    /// The nearest edge between two device pixels. Areas that share an edge
    /// share it afterwards too, with no seam between them.
    fn snap(&self, value: f32) -> f32 {
        floor(value * self.scale + 0.5) / self.scale
    }

    fn fill(&self, area: Area, color: [f32; 4]) {
        let [left, top, right, bottom] = area.map(|edge| self.snap(edge));
        if right > left && bottom > top {
            let area = Rect::new(left, top, right - left, bottom - top);
            emit_rect(BACKGROUND, area, color);
        }
    }

    /// The bare paper and its coating, wholly developed.
    pub fn lay(&self, outline: &mut Outline) {
        let [left, top, right, bottom] = self.paper;
        self.fill([left + 5.0, bottom, right + 4.0, bottom + 9.0], SHADOW);
        self.fill([right, top + 5.0, right + 9.0, bottom], SHADOW);
        self.fill(self.paper, PAPER);
        ragged(self.paper, TORN, 0x7061, PAPER, outline);
        self.fill(self.coat, EMULSION);
        ragged(self.coat, BRISTLES, 0x636f, EMULSION, outline);
    }

    /// The print, washed as far as `front` reaches down the coating, from
    /// texture `slot`. Nothing shows ahead of the front, nor without one.
    pub fn print(&self, shader: u64, slot: u32, front: Option<f32>) {
        let [left, top, right, bottom] = self.coat;
        let area = Rect::new(left, top, right - left, bottom - top);
        let shown = f32::from(u8::from(front.is_some()));
        let state = [front.unwrap_or(0.0), slot as f32, right - left, shown];
        let _ = emit_material_pass(BACKGROUND, shader, area, state, None);
    }

    /// The broad strokes the coating was laid on with, and what single
    /// bristles left in them. Fresh silhouettes show them like the blue does.
    pub fn brush(&self) {
        let [left, top, right, bottom] = self.coat;
        let (width, height) = (right - left, bottom - top);
        let strokes = clamp(height / 62.0, 5.0, 18.0) as i32;
        // Where one stroke ends and the next begins, by no even measure.
        let edge = |stroke: i32| {
            let uneven = if stroke % strokes == 0 {
                0.0
            } else {
                0.7 * (hash_f32(hash_cell(0x65, [stroke])) - 0.5)
            };
            (stroke as f32 + uneven) / strokes as f32
        };
        for stroke in 0..strokes {
            let chance = hash_f32(hash_cell(0x62, [stroke]));
            let (high, low) = (edge(stroke), edge(stroke + 1));
            // The middle of the sheet took a little less.
            let middle = clamp01(1.0 - ((high + low) * 0.5 - 0.42).abs() * 2.0);
            let color = if stroke % 2 == 0 {
                hex(0x0e_679e, 0.03 + 0.07 * middle + 0.03 * chance)
            } else {
                hex(0x0e_679e, 0.05 * middle * chance)
            };
            self.fill(
                [left, top + height * high, right, top + height * low],
                color,
            );
        }
        for bristle in 0..strokes * 3 {
            let chance = |kind| hash_f32(hash_cell(0x68, [bristle, kind]));
            let (along, down, long, pale) = (chance(0), chance(1), chance(2), chance(3));
            let start = left + width * (along * 1.2 - 0.2).max(0.0);
            let end = (start + width * (0.12 + 0.6 * long)).min(right);
            let y = top + (height - 4.0) * down;
            let color = if pale < 0.6 {
                hex(0x5e_d6e7, 0.045 + 0.05 * pale)
            } else {
                hex(0x02_1230, 0.16 * pale)
            };
            self.fill([start, y, end, y + 1.0 + 2.0 * long * pale], color);
        }
    }

    /// The marks a printer reads the sheet by: targets in its corners, a
    /// wedge of all tones, a ruler and a scale.
    pub fn print_margin(&self, outline: &mut Outline) {
        let [left, top, right, bottom] = self.coat;
        let half = (left - self.paper[0]) * 0.5;
        let unit = half / 26.0;
        let line = PathStyle::stroked(Stroke {
            join: LineJoin::Bevel,
            ..Stroke::new(pack_rgba_u32(INK), 1.0)
        });
        for [x, y] in [
            [left - half, top - half],
            [right + half, top - half],
            [left - half, bottom + half],
            [right + half, bottom + half],
        ] {
            let (ring, arm) = (5.5 * unit, 10.0 * unit);
            outline.clear();
            let _ = ellipse(outline, [x, y], [ring; 2]);
            outline
                .move_to([x - arm, y])
                .line_to([x + arm, y])
                .move_to([x, y - arm])
                .line_to([x, y + arm]);
            let _ = outline.emit(BACKGROUND, &line);
        }

        let middle = (left + right) * 0.5;
        const WEDGE: usize = 9;
        let patch = 18.0 * unit;
        let first = middle - patch * WEDGE as f32 * 0.5;
        for step in 0..WEDGE {
            let x = first + patch * step as f32;
            let light = step as f32 / (WEDGE - 1) as f32;
            let color = tone(MOST_HALF_DOSES * light * light);
            let y = bottom + half - 5.0 * unit;
            self.fill([x, y, x + patch - 2.0, y + 10.0 * unit], color);
        }

        let (y, arm) = (top - half, 7.0 * unit);
        outline
            .clear()
            .move_to([middle - arm, y])
            .line_to([middle, y - arm])
            .line_to([middle + arm, y])
            .line_to([middle, y + arm])
            .close();
        let _ = outline.emit(BACKGROUND, &PathStyle::filled(pack_rgba_u32(GOLD)));

        let pitch = ((bottom - top) / 44.0).max(16.0);
        let mut mark = 0;
        while (mark as f32) * pitch <= bottom - top {
            let y = top + mark as f32 * pitch;
            let reach = if mark % 5 == 0 { 6.0 } else { 3.0 } * unit;
            let x = right + half;
            self.fill([x - reach, y, x + reach, y + 1.0], INK);
            mark += 1;
        }

        let (x, y) = (left + 14.0 * unit, top - half);
        self.fill([x, y - 1.0, x + 22.0 * unit, y + 2.0], GOLD);
        self.fill([x + 22.0 * unit, y - 1.0, x + 82.0 * unit, y + 2.0], INK);
    }
}

/// Lets a filled area reach unevenly past its four sides, by up to `reach`.
fn ragged(area: Area, reach: f32, seed: u32, color: [f32; 4], outline: &mut Outline) {
    let [left, top, right, bottom] = area;
    let style = PathStyle::filled(pack_rgba_u32(color));
    let around = 2.0 * (right - left + bottom - top);
    let pitch = LEAST_PITCH.max(around / POINTS);
    let points_a_path = ((LONGEST / pitch) as i32).clamp(1, 100);
    for side in 0..4 {
        let across = side < 2;
        let (from, to) = if across { (left, right) } else { (top, bottom) };
        let (line, out) = match side {
            0 => (top, -1.0),
            1 => (bottom, 1.0),
            2 => (left, -1.0),
            _ => (right, 1.0),
        };
        let place = |along: f32, off: f32| {
            let off = line + out * off;
            if across {
                [along, off]
            } else {
                [off, along]
            }
        };
        let points = ((to - from) / pitch) as i32 + 1;
        let along = |point: i32| from + (to - from) * point as f32 / points as f32;
        let mut first = 0;
        while first < points {
            let last = (first + points_a_path).min(points);
            // It begins a pixel inside, where the area covers the seam.
            outline.clear().move_to(place(along(first), -1.0));
            for point in first..=last {
                // Long waves with single fibres on them, none at a corner.
                let wave = hash_f32(hash_cell(seed, [side, point / 4]));
                let fibre = hash_f32(hash_cell(seed, [side, point, 1]));
                let corner = point.min(points - point).min(2) as f32 * 0.5;
                outline.line_to(place(
                    along(point),
                    reach * corner * (0.45 * wave + 0.55 * fibre * fibre),
                ));
            }
            outline.line_to(place(along(last), -1.0)).close();
            let _ = outline.emit(BACKGROUND, &style);
            first = last;
        }
    }
}
