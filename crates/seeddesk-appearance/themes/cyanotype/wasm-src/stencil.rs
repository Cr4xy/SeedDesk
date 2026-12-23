//! The dragonfly stencil a carried window holds over the sheet.
//!
//! One figure gives both what is seen and what the paper receives: the same
//! wing cells, body, tail rings and legs are drawn as the amber cut-out
//! ([`draw`]) and averaged over the print's cells ([`Stencil::cut`]). The
//! figure is drawn in its own units, stencil widths, from its top left corner;
//! it is [`ASPECT`] as high as wide. Its wings are worked out once
//! ([`Figure`]), for the right side, and mirrored for the left.

use seeddesk_theme_kit::math::sqrt;
use seeddesk_theme_kit::rand::{hash_cell, hash_f32};
use seeddesk_theme_sdk::{rgba_u32, DecorationLayer, PathStyle, Stroke};

use crate::print::{CELL_COLUMNS, STENCIL_CELLS};
use crate::Outline;

/// How high the stencil is for its width.
pub const ASPECT: f32 = 2.0 / 3.0;

/// How much light each part passes on to the paper, from 0 to 1: the front
/// cells of a wing most, as their film is thickest.
const FILM_LIGHT: [f32; 3] = [0.90, 0.82, 0.74];
const BODY_LIGHT: f32 = 1.0;
const LEG_LIGHT: f32 = 0.94;

/// The cut-out: amber brass towards the tail, paler where the light comes
/// through the wings, and only a trace of it between their cells.
const BODY: u32 = rgba_u32(0xff, 0xcf, 0x86, 0xff);
const FILM: [u32; 3] = [
    rgba_u32(0xff, 0xd9, 0x9a, 0xe8),
    rgba_u32(0xff, 0xdc, 0xa3, 0xd6),
    rgba_u32(0xff, 0xe0, 0xad, 0xc4),
];
const VEINS: u32 = rgba_u32(0xff, 0xd4, 0x8f, 0x24);

/// The banks of cells between a wing's long veins, how many cells each has
/// and where it begins. The first is the narrow one along the leading edge.
const BANKS: usize = 5;
const CELLS: [i32; BANKS] = [8, 11, 9, 12, 10];
const BANK: [f32; BANKS + 1] = [0.0, 0.13, 0.33, 0.56, 0.79, 1.0];
/// Which film the banks are cut from.
const FILMS: [(usize, core::ops::Range<usize>); 3] = [(0, 0..2), (1, 2..4), (2, 4..5)];
/// How much of the wing the first cells leave to the body, and the last to
/// the tip.
const ROOT: f32 = 0.055;
const TIP: f32 = 0.996;
/// Half a vein's width, in stencil widths.
const VEIN: f32 = 0.0017;
/// A leg's width.
const LEG: f32 = 0.0024;
/// Each leg's root, knee and foot, on the right side.
const LEGS: [[[f32; 2]; 3]; 3] = [
    [[0.012, 0.215], [0.050, 0.180], [0.058, 0.146]],
    [[0.018, 0.275], [0.056, 0.318], [0.060, 0.362]],
    [[0.012, 0.290], [0.040, 0.356], [0.040, 0.410]],
];
/// The thorax and an eye: middle and half width and height.
const THORAX: ([f32; 2], [f32; 2]) = ([0.0, 0.251], [0.030, 0.052]);
const EYE: ([f32; 2], [f32; 2]) = ([0.0145, 0.186], [0.0135, 0.0155]);
const RINGS: usize = 9;
/// Cells a wing has in all its banks, and points along each of its edges.
const WING_CELLS: usize = 50;
const EDGE_POINTS: usize = 17;
/// Left, top, right and bottom of the body with its legs, in stencil widths.
const BODY_BOUNDS: [f32; 4] = [0.43, 0.14, 0.57, 0.66];
/// How far the ovals' cubic handles reach, for a quarter circle.
const BOW: f32 = 0.5523;

/// A point on a wing: `along` it from the body to the tip, and `back` from
/// its leading edge, from the body's middle line.
fn on_wing(hind: bool, along: f32, back: f32) -> [f32; 2] {
    let u = along;
    let bow = sqrt(u * (1.0 - u));
    let (long, spine, half) = if hind {
        (
            0.441,
            0.27 + 0.20 * u - 0.015 * bow,
            bow * (0.126 + 0.037 * u),
        )
    } else {
        (
            0.473,
            0.252 - 0.13 * u - 0.06 * bow,
            bow * (0.068 + 0.115 * u),
        )
    };
    [0.011 + long * u, spine + (2.0 * back - 1.0) * half]
}

/// From the body's middle line to the stencil's own units.
fn side(side: f32, [x, y]: [f32; 2]) -> [f32; 2] {
    [0.5 + side * x, y]
}

/// Every cell of one wing as a four-cornered piece of film, with the film it
/// is cut from.
fn wing_cells(hind: bool, flank: f32, mut cell: impl FnMut(usize, [[f32; 2]; 4])) {
    let place = |along: f32, back: f32| side(flank, on_wing(hind, along, back));
    for (film, banks) in FILMS {
        for bank in banks {
            let cells = CELLS[bank];
            // The cross veins stand unevenly and lean toward the tip.
            let cross = |at: i32, lean: f32| {
                if at <= 0 {
                    return ROOT;
                }
                if at >= cells {
                    return TIP;
                }
                let uneven = hash_f32(hash_cell(bank as u32, [at, i32::from(hind)])) - 0.5;
                let even = (at as f32 + 0.45 * uneven + lean) / cells as f32;
                ROOT + (TIP - ROOT) * even
            };
            for at in 0..cells {
                let middle = (cross(at, 0.0) + cross(at + 1, 0.0)) * 0.5;
                let half = on_wing(hind, middle, 1.0)[1] - on_wing(hind, middle, 0.5)[1];
                let gap = VEIN / (2.0 * half);
                let (front, back) = (BANK[bank] + gap, BANK[bank + 1] - gap);
                if back <= front {
                    continue;
                }
                let gap = VEIN / 0.45;
                cell(
                    film,
                    [
                        place(cross(at, 0.0) + gap, front),
                        place(cross(at + 1, 0.0) - gap, front),
                        place(cross(at + 1, 0.22) - gap, back),
                        place(cross(at, 0.22) + gap, back),
                    ],
                );
            }
        }
    }
}

/// The tail's rings, with the light between them.
fn rings(mut ring: impl FnMut([[f32; 2]; 4])) {
    for at in 0..RINGS {
        let from = 0.309 + 0.0385 * at as f32;
        let to = from + 0.0338;
        let wide = 0.0138 - 0.00065 * at as f32;
        let narrow = wide - 0.0022;
        ring([
            side(1.0, [-narrow, from]),
            side(1.0, [narrow, from]),
            side(1.0, [wide, to]),
            side(1.0, [-wide, to]),
        ]);
    }
}

/// The thorax and both eyes: middle and half width and height.
fn ovals() -> [([f32; 2], [f32; 2]); 3] {
    let (eye, size) = EYE;
    [
        (side(1.0, THORAX.0), THORAX.1),
        (side(-1.0, eye), size),
        (side(1.0, eye), size),
    ]
}

/// Both wings of the right side, worked out once: the hind wing first, each
/// as its cells with the film they are cut from, and its outline, the leading
/// edge out to the tip and the trailing edge back.
pub struct Figure {
    cells: [[[[f32; 2]; 4]; WING_CELLS]; 2],
    films: [[u8; WING_CELLS]; 2],
    counts: [usize; 2],
    edges: [[[f32; 2]; 2 * EDGE_POINTS]; 2],
    /// Left, top, right and bottom of each wing.
    bounds: [[f32; 4]; 2],
    made: bool,
}

impl Figure {
    pub const fn new() -> Self {
        Self {
            cells: [[[[0.0; 2]; 4]; WING_CELLS]; 2],
            films: [[0; WING_CELLS]; 2],
            counts: [0; 2],
            edges: [[[0.0; 2]; 2 * EDGE_POINTS]; 2],
            bounds: [[0.0; 4]; 2],
            made: false,
        }
    }

    pub fn make(&mut self) {
        if self.made {
            return;
        }
        self.made = true;
        for (wing, hind) in [true, false].into_iter().enumerate() {
            let mut count = 0;
            wing_cells(hind, 1.0, |film, corners| {
                if count < WING_CELLS {
                    self.cells[wing][count] = corners;
                    self.films[wing][count] = film as u8;
                    count += 1;
                }
            });
            self.counts[wing] = count;
            let along = |point: usize| point as f32 / (EDGE_POINTS - 1) as f32;
            let mut bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
            for point in 0..EDGE_POINTS {
                let front = side(1.0, on_wing(hind, along(point), 0.0));
                let back = side(1.0, on_wing(hind, along(EDGE_POINTS - 1 - point), 1.0));
                self.edges[wing][point] = front;
                self.edges[wing][EDGE_POINTS + point] = back;
                for [x, y] in [front, back] {
                    bounds = [
                        bounds[0].min(x),
                        bounds[1].min(y),
                        bounds[2].max(x),
                        bounds[3].max(y),
                    ];
                }
            }
            self.bounds[wing] = bounds;
        }
    }

    /// The cells of one wing on one side, with their films.
    fn wing(&self, wing: usize, flank: f32) -> impl Iterator<Item = (usize, [[f32; 2]; 4])> + '_ {
        let cells = self.cells[wing][..self.counts[wing]].iter();
        let films = self.films[wing].iter();
        cells
            .zip(films)
            .map(move |(corners, film)| (usize::from(*film), corners.map(|p| mirror(flank, p))))
    }
}

/// A point of the right side, on the side `flank` names.
fn mirror(flank: f32, [x, y]: [f32; 2]) -> [f32; 2] {
    [0.5 + flank * (x - 0.5), y]
}

/// Where a stencil `width` wide stands with its top left corner at `at`.
#[derive(Clone, Copy)]
pub struct Place {
    pub at: [f32; 2],
    pub width: f32,
}

impl Place {
    fn point(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        [self.at[0] + x * self.width, self.at[1] + y * self.width]
    }

    /// Whether any of `bounds`, in stencil widths, lies on a display `size`
    /// large: the host would only strike what lies wholly off it.
    fn shows(&self, [left, top, right, bottom]: [f32; 4], size: [f32; 2]) -> bool {
        let [x0, y0] = self.point([left, top]);
        let [x1, y1] = self.point([right, bottom]);
        x1 > 0.0 && y1 > 0.0 && x0 < size[0] && y0 < size[1]
    }
}

fn emit(outline: &Outline, style: &PathStyle) {
    let _ = outline.emit(DecorationLayer::Background, style);
}

/// Draws the stencil at `place` on a display `size` large.
pub fn draw(figure: &Figure, place: Place, size: [f32; 2], outline: &mut Outline) {
    let fill = |rgba| PathStyle::filled(rgba);
    for wing in 0..2 {
        for flank in [-1.0, 1.0] {
            let [left, top, right, bottom] = figure.bounds[wing];
            let bounds = [
                0.5 + flank * (left - 0.5),
                top,
                0.5 + flank * (right - 0.5),
                bottom,
            ];
            let bounds = [
                bounds[0].min(bounds[2]),
                top,
                bounds[0].max(bounds[2]),
                bottom,
            ];
            if !place.shows(bounds, size) {
                continue;
            }
            // The whole wing, as faint as the veins between its cells.
            outline.clear();
            for (at, point) in figure.edges[wing].iter().enumerate() {
                let point = place.point(mirror(flank, *point));
                if at == 0 {
                    outline.move_to(point);
                } else {
                    outline.line_to(point);
                }
            }
            outline.close();
            emit(outline, &fill(VEINS));

            for (film, rgba) in FILM.iter().enumerate() {
                outline.clear();
                for (of, corners) in figure.wing(wing, flank) {
                    if of == film {
                        outline.move_to(place.point(corners[0]));
                        for corner in &corners[1..] {
                            outline.line_to(place.point(*corner));
                        }
                        outline.close();
                    }
                }
                emit(outline, &fill(*rgba));
            }
        }
    }
    if !place.shows(BODY_BOUNDS, size) {
        return;
    }

    outline.clear();
    for flank in [-1.0, 1.0] {
        for [root, knee, foot] in LEGS {
            outline
                .move_to(place.point(side(flank, root)))
                .line_to(place.point(side(flank, knee)))
                .line_to(place.point(side(flank, foot)));
        }
    }
    let legs = Stroke::new(BODY, (place.width * LEG).max(0.8)).rounded();
    emit(outline, &PathStyle::stroked(legs));

    outline.clear();
    for (middle, [wide, high]) in ovals() {
        let at = |right: f32, down: f32| {
            place.point([middle[0] + right * wide, middle[1] + down * high])
        };
        outline
            .move_to(at(1.0, 0.0))
            .cubic_to(at(1.0, BOW), at(BOW, 1.0), at(0.0, 1.0))
            .cubic_to(at(-BOW, 1.0), at(-1.0, BOW), at(-1.0, 0.0))
            .cubic_to(at(-1.0, -BOW), at(-BOW, -1.0), at(0.0, -1.0))
            .cubic_to(at(BOW, -1.0), at(1.0, -BOW), at(1.0, 0.0))
            .close();
    }
    rings(|corners| {
        outline.move_to(place.point(corners[0]));
        for corner in &corners[1..] {
            outline.line_to(place.point(*corner));
        }
        outline.close();
    });
    emit(outline, &fill(BODY));
}

/// The stencil's columns and rows of print cells, and the column its middle
/// line runs along the left of.
pub const COLUMNS: usize = STENCIL_CELLS as usize;
pub const ROWS: usize = (STENCIL_CELLS * ASPECT) as usize + 1;
const MIDDLE: usize = COLUMNS / 2;
/// How many lines each row of cells is measured along.
const LINES: usize = 2;

/// How much light the stencil passes on to each cell of the print it covers,
/// from 0 to 255, and in which columns of each row it passes any.
pub struct Stencil {
    pub figure: Figure,
    pub light: [u16; COLUMNS * ROWS],
    pub spans: [[u16; 2]; ROWS],
    pub cut: bool,
}

impl Stencil {
    pub const fn new() -> Self {
        Self {
            figure: Figure::new(),
            light: [0; COLUMNS * ROWS],
            spans: [[0; 2]; ROWS],
            cut: false,
        }
    }

    /// Averages the figure over the print's cells, once.
    pub fn cut(&mut self) {
        if self.cut {
            return;
        }
        self.cut = true;
        self.figure.make();
        // The right half only, which the left mirrors exactly.
        for wing in 0..2 {
            for at in 0..self.figure.counts[wing] {
                let film = usize::from(self.figure.films[wing][at]);
                let corners = self.figure.cells[wing][at];
                self.polygon(&corners, FILM_LIGHT[film]);
            }
        }
        rings(|corners| self.polygon(&corners, BODY_LIGHT));
        for (middle, half) in ovals() {
            if middle[0] >= 0.5 {
                self.oval(middle, half, BODY_LIGHT);
            }
        }
        for [root, knee, foot] in LEGS {
            for [from, to] in [[root, knee], [knee, foot]] {
                self.line(side(1.0, from), side(1.0, to), LEG_LIGHT);
            }
        }
        for row in 0..ROWS {
            let (left, right) = self.light[row * COLUMNS..(row + 1) * COLUMNS].split_at_mut(MIDDLE);
            for (to, from) in left.iter_mut().zip(right.iter().rev()) {
                *to = *from;
            }
            let [_, end] = self.spans[row];
            self.spans[row] = if end as usize > MIDDLE {
                [(COLUMNS - end as usize) as u16, end]
            } else {
                [0, 0]
            };
        }
    }

    /// Adds `light` over the part of one line from `left` to `right` cells
    /// that each cell of `row` covers.
    fn run(&mut self, row: usize, left: f32, right: f32, light: f32) {
        // Of the right half only.
        let (left, right) = (left.max(MIDDLE as f32), right.min(COLUMNS as f32));
        if row >= ROWS || right <= left {
            return;
        }
        let weight = light * 255.0 / LINES as f32;
        let first = left as usize;
        let mut column = first;
        while (column as f32) < right && column < COLUMNS {
            let covered = right.min(column as f32 + 1.0) - left.max(column as f32);
            let value = &mut self.light[row * COLUMNS + column];
            *value = (*value + (covered * weight + 0.5) as u16).min(255);
            column += 1;
        }
        let span = &mut self.spans[row];
        *span = if span[1] == 0 {
            [first as u16, column as u16]
        } else {
            [span[0].min(first as u16), span[1].max(column as u16)]
        };
    }

    /// The lines through each row of cells a shape lies in.
    fn lines(top: f32, bottom: f32, mut line: impl FnMut(usize, f32)) {
        let first = top.max(0.0) as usize;
        let last = (bottom.max(0.0) as usize + 1).min(ROWS);
        for row in first..last {
            for at in 0..LINES {
                line(row, row as f32 + (at as f32 + 0.5) / LINES as f32);
            }
        }
    }

    /// A shape with straight sides and no dents, in stencil widths.
    fn polygon(&mut self, corners: &[[f32; 2]], light: f32) {
        let mut points = [[0.0f32; 2]; 4];
        for (point, corner) in points.iter_mut().zip(corners) {
            *point = corner.map(|value| value * STENCIL_CELLS);
        }
        let points = &points[..corners.len()];
        let top = points.iter().map(|p| p[1]).fold(f32::MAX, f32::min);
        let bottom = points.iter().map(|p| p[1]).fold(f32::MIN, f32::max);
        Self::lines(top, bottom, |row, y| {
            let mut span = [f32::MAX, f32::MIN];
            for (at, from) in points.iter().enumerate() {
                let to = points[(at + 1) % points.len()];
                let (low, high) = if from[1] < to[1] {
                    (*from, to)
                } else {
                    (to, *from)
                };
                if y < low[1] || y >= high[1] {
                    continue;
                }
                let x = low[0] + (y - low[1]) * (high[0] - low[0]) / (high[1] - low[1]);
                span = [span[0].min(x), span[1].max(x)];
            }
            if span[0] < span[1] {
                self.run(row, span[0], span[1], light);
            }
        });
    }

    fn oval(&mut self, middle: [f32; 2], half: [f32; 2], light: f32) {
        let [x, y] = middle.map(|value| value * STENCIL_CELLS);
        let [wide, high] = half.map(|value| value * STENCIL_CELLS);
        Self::lines(y - high, y + high, |row, line| {
            let down = (line - y) / high;
            if down.abs() < 1.0 {
                let reach = wide * sqrt(1.0 - down * down);
                self.run(row, x - reach, x + reach, light);
            }
        });
    }

    /// A leg's segment, as a thin band across it.
    fn line(&mut self, from: [f32; 2], to: [f32; 2], light: f32) {
        let [dx, dy] = [to[0] - from[0], to[1] - from[1]];
        let length = sqrt(dx * dx + dy * dy);
        if length <= 0.0 {
            return;
        }
        let half = LEG * 0.5 / length;
        let [nx, ny] = [-dy * half, dx * half];
        self.polygon(
            &[
                [from[0] + nx, from[1] + ny],
                [to[0] + nx, to[1] + ny],
                [to[0] - nx, to[1] - ny],
                [from[0] - nx, from[1] - ny],
            ],
            light,
        );
    }
}

// A stencil fits across the print.
const _: () = assert!(COLUMNS < CELL_COLUMNS);
