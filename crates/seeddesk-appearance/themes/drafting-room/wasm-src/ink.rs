//! The sheet's ruling and the dimensions on it. Straight lines are rectangles
//! that begin and end on device pixels, so they stay crisp at every scale;
//! only what runs diagonally is a path.

use crate::layout::{Axis, Bounds, Dimension, Reserved};
use crate::Grid;
use seeddesk_theme_sdk::{
    emit_background_text, emit_rect, measure_background_text, rgba_u32, unpack_rgba_u32,
    DecorationLayer, LineJoin, PathStyle, Rect, Stroke, VectorPathBuilder,
};

/// Chalk, which also rules the sheet at the strengths below.
const CHALK: [u8; 3] = [0xff, 0xf8, 0xe2];
/// Marks distances that match.
const BRASS: [u8; 3] = [0xff, 0xcf, 0x68];

const BORDER: u8 = 118;
const TICK: u8 = 164;
const MAJOR: u8 = 72;
const MINOR: u8 = 38;

/// Between the ruling's lines, in logical pixels; every fifth is a major one.
const RULING: i32 = 40;
/// The most intervals along one side, however large the display.
const MOST_INTERVALS: i32 = 64;

const DIGIT_SIZE: f32 = 21.0;
const UNIT_SIZE: f32 = DIGIT_SIZE * 0.78;
const UNIT: &str = "px";
/// Of the host's text face, as a share of the size: sets the unit on the
/// digits' own baseline.
const ASCENT: f32 = 0.93;

/// The most digits an `i32` has.
const MOST_DIGITS: usize = 10;

fn colour([r, g, b]: [u8; 3], alpha: u8) -> u32 {
    rgba_u32(r, g, b, alpha)
}

fn fill(grid: Grid, axis: Axis, r: Bounds, rgba: u32) {
    if r.x1 <= r.x0 || r.y1 <= r.y0 {
        return;
    }
    let r = axis.turn(r);
    let [x, y] = [grid.logical(r.x0), grid.logical(r.y0)];
    let rect = Rect::new(x, y, grid.logical(r.x1) - x, grid.logical(r.y1) - y);
    emit_rect(DecorationLayer::Background, rect, unpack_rgba_u32(rgba));
}

/// Rules the sheet: a border, minor lines one device pixel fine, and major
/// ones as thick as the border with a brighter tick at either end.
pub fn paper(grid: Grid, sheet: Bounds) {
    // No thicker than the sheet of a display with hardly any room for one.
    let edge = grid
        .unit()
        .min(sheet.x1 - sheet.x0)
        .min(sheet.y1 - sheet.y0);
    for axis in [Axis::Across, Axis::Down] {
        let r = axis.turn(sheet);
        let line = |x0: i32, x1: i32, y: i32, thick: i32, alpha: u8| {
            let line = Bounds {
                x0,
                y0: y,
                x1,
                y1: y + thick,
            };
            fill(grid, axis, line, colour(CHALK, alpha));
        };
        let inner = (r.x0 + edge, r.x1 - edge);
        // The corners belong to the first pair of borders alone, or they would
        // show through twice.
        let (x0, x1) = match axis {
            Axis::Across => (r.x0, r.x1),
            Axis::Down => inner,
        };
        line(x0, x1, r.y0, edge, BORDER);
        let far = (r.y1 - edge).max(r.y0 + edge);
        line(x0, x1, far, r.y1 - far, BORDER);

        let height = r.y1 - r.y0;
        let interval = grid
            .px(RULING)
            .max((height + MOST_INTERVALS - 1) / MOST_INTERVALS)
            .max(1);
        let tick = grid.px(RULING / 4);
        for n in 1..=height / interval {
            let y = r.y0 + n * interval;
            let major = n % 5 == 0;
            let thick = if major { edge } else { 1 };
            if y + thick > r.y1 - edge {
                break;
            }
            if major && inner.1 - inner.0 > 2 * tick {
                line(inner.0, inner.0 + tick, y, thick, TICK);
                line(inner.0 + tick, inner.1 - tick, y, thick, MAJOR);
                line(inner.1 - tick, inner.1, y, thick, TICK);
            } else {
                line(
                    inner.0,
                    inner.1,
                    y,
                    thick,
                    if major { MAJOR } else { MINOR },
                );
            }
        }
    }
}

/// How large the host draws a digit and the unit, in logical pixels.
#[derive(Clone, Copy)]
pub struct Lettering {
    digit: [f32; 2],
    unit: f32,
}

impl Lettering {
    /// Digits are all as wide as one another.
    pub fn measure() -> Option<Self> {
        Some(Self {
            digit: measure_background_text("0", DIGIT_SIZE).ok()?,
            unit: measure_background_text(UNIT, UNIT_SIZE).ok()?[0],
        })
    }

    pub fn reserved(self, grid: Grid) -> Reserved {
        Reserved {
            digit: grid.near(self.digit[0]) + 1,
            rest: grid.near(self.unit + self.digit[0] * 2.0),
            height: grid.near(self.digit[1]),
        }
    }

    fn space(self) -> f32 {
        self.digit[0] * 0.5
    }
}

/// Draws one dimension: an extension line and an arrowhead at either edge, a
/// rule between them that breaks for the reading, and two slashes across each
/// arm where the distance beside it is the same.
pub fn dimension(grid: Grid, lettering: Lettering, line: Dimension) {
    let mut text = [0; MOST_DIGITS];
    let digits = write_number(line.length(), &mut text);
    let digits_width = lettering.digit[0] * digits.len() as f32;
    let width = digits_width + lettering.space() + lettering.unit;

    let middle = (line.start + line.end) / 2;
    // The lettering stays upright, so downwards its height breaks the rule.
    let half = match line.axis {
        Axis::Across => grid.near(width / 2.0),
        Axis::Down => grid.near(lettering.digit[1] / 2.0),
    };
    let unit = grid.unit();
    let air = grid.px(6);
    let arms = [
        (line.start + grid.px(3), middle - half - air, 1),
        (line.end - grid.px(3), middle + half + air, -1),
    ];
    if arms.iter().any(|(tip, stop, way)| (stop - tip) * way < air) {
        return;
    }

    let ink = colour(if line.equal { BRASS } else { CHALK }, 255);
    let point = |along: f32, across: f32| {
        let [along, across] = [along / grid.scale, across / grid.scale];
        match line.axis {
            Axis::Across => [along, across],
            Axis::Down => [across, along],
        }
    };
    let track = line.track as f32;
    let rule = |x0: i32, x1: i32, y0: i32, thick: i32| {
        let r = Bounds {
            x0: x0.min(x1),
            y0,
            x1: x0.max(x1),
            y1: y0 + thick,
        };
        fill(grid, line.axis, r, ink);
    };
    for (tip, stop, way) in arms {
        let length = (stop - tip) * way;
        rule(tip, stop, line.track - unit / 2, unit);
        rule(tip, tip + unit * way, line.track - grid.px(13), grid.px(26));

        let head = grid
            .px(12)
            .min(if line.equal { length / 2 } else { length });
        let base = (tip + head * way) as f32;
        let flare = (3 * unit) as f32;
        // Every mark is a path of its own: one path is drawn as one picture as
        // large as all it holds, here nearly the whole distance. One the host
        // refuses leaves the rest of the dimension readable.
        let _ = VectorPathBuilder::<4>::new()
            .move_to(point(tip as f32, track))
            .line_to(point(base, track - flare))
            .line_to(point(base, track + flare))
            .close()
            .emit(DecorationLayer::Background, &PathStyle::filled(ink));

        if line.equal {
            // Two slashes and the gap between them take five widths, however
            // little the arrowhead leaves of the arm.
            let spare = (length - head) as f32;
            let thick = ((2 * unit) as f32).min(spare / 5.0);
            let rise = (5 * unit) as f32;
            let centre = base + spare / 2.0 * way as f32;
            let mut slashes = VectorPathBuilder::<4>::new();
            for x in [centre - thick, centre + thick] {
                slashes
                    .move_to(point(x - thick, track + rise))
                    .line_to(point(x + thick, track - rise));
            }
            // Straight strokes have no joins, but the host makes room for the
            // longest a mitred one could have.
            let stroke = Stroke {
                join: LineJoin::Bevel,
                ..Stroke::new(ink, thick / grid.scale)
            };
            let _ = slashes.emit(DecorationLayer::Background, &PathStyle::stroked(stroke));
        }
    }

    let [x, y] = match line.axis {
        Axis::Across => [middle, line.track],
        Axis::Down => [line.track, middle],
    };
    let left = grid.logical(x) - width / 2.0;
    let top = grid.logical(y) - lettering.digit[1] / 2.0;
    let chalk = colour(CHALK, 255);
    let on_pixel = |x: f32, y: f32| [grid.logical(grid.near(x)), grid.logical(grid.near(y))];
    let _ = emit_background_text(digits, on_pixel(left, top), DIGIT_SIZE, chalk);
    let _ = emit_background_text(
        UNIT,
        on_pixel(
            left + digits_width + lettering.space(),
            top + ASCENT * (DIGIT_SIZE - UNIT_SIZE),
        ),
        UNIT_SIZE,
        chalk,
    );
}

/// `value` in decimal, at the end of `text`.
fn write_number(value: i32, text: &mut [u8; MOST_DIGITS]) -> &str {
    let mut rest = value.unsigned_abs();
    let mut at = text.len();
    while at > 0 && (rest > 0 || at == text.len()) {
        at -= 1;
        text[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
    }
    core::str::from_utf8(&text[at..]).unwrap_or_default()
}
