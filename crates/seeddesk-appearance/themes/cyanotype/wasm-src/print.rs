//! What the paper under a carried stencil receives.
//!
//! The coating keeps a dose in each of its cells: how long light came through
//! the stencil there, times how much came. Neither a frame count nor a frame's
//! length decides it. Light is counted in bins of a fixed length on the
//! carry's own clock, and a stencil that moved between two looks is laid along
//! the straight way between them, one bin at a time, so a pause deepens the
//! print where the stencil rests and a sweep spreads it. Other windows keep
//! the light off what they cover, from the moment they are seen there. Nothing
//! of it shows until the stencil is lifted; then the whole dose is handed to
//! the print's material at once ([`Exposure::develop`]).

use seeddesk_theme_sdk::write_data_texture;

use crate::stencil::{Figure, Stencil, COLUMNS, ROWS};

/// The print's cells across and down the coating, which is two thirds as
/// high as wide.
pub const CELL_COLUMNS: usize = 216;
pub const CELL_ROWS: usize = 144;
const CELLS: usize = CELL_COLUMNS * CELL_ROWS;
/// A stencil is this many cells wide, five ninths of the coating: a whole and
/// even number, so that its middle lies between two cells.
pub const STENCIL_CELLS: f32 = 120.0;

/// The texture the material reads: eight cells to a texel, two to a channel,
/// each in ten bits, so that every channel is a whole number below 2^20,
/// which every tier reads exactly.
pub const TEXELS_ACROSS: u32 = (CELL_COLUMNS / 8) as u32;
pub const TEXELS_DOWN: u32 = CELL_ROWS as u32;
const TEXTURE_FLOATS: usize = CELLS / 2;
const LEVELS: f32 = 1023.0;
const LEVEL_BASE: u32 = 1024;

/// The length of one bin of light.
pub const BIN_MS: f64 = 20.0;
/// How long full light takes to half develop the print.
pub const HALF_DOSE_MS: f64 = 2_350.0;
/// The dose of half development, at full light, in bins times light.
const HALF_DOSE: f32 = (HALF_DOSE_MS / BIN_MS) as f32 * 255.0;
/// Past six half doses the tone no longer changes.
pub const MOST_HALF_DOSES: f32 = 6.0;
const MOST_DOSE: f32 = HALF_DOSE * MOST_HALF_DOSES;
/// Along one stretch of a sweep at most this many places are exposed, and at
/// most this many in all at one step; the rest of the light falls on fewer.
const STRETCH_PLACES: u64 = 4;
const STEP_PLACES: u32 = 4;

/// Which carry an exposure belongs to: the window, the press that took it up,
/// and its size. Another press, or another size, is another carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Carry {
    pub window: u64,
    pub press: u32,
    pub size: [u32; 2],
}

/// Left, top, right and bottom, in cells.
pub type Cells = [i32; 4];

pub struct Exposure {
    stencil: Stencil,
    /// The carry, and where the stencil's top left corner was last seen, in
    /// cells.
    carry: Carry,
    origin: [i32; 2],
    /// When the carry began and when its stencil was last seen there.
    start: f64,
    last: f64,
    /// What the other windows cover, as last seen, and what they were.
    covered: [bool; CELLS],
    shadows: u64,
    /// The dose in each cell, a whole number never above [`MOST_DOSE`]; once
    /// developed, the first half holds the texture made from it.
    dose: [f32; CELLS],
    /// Left, top, right and bottom of every cell that received any; none
    /// while right does not lie past left.
    touched: Cells,
    /// How many more places this step may expose.
    places: u32,
}

const UNTOUCHED: Cells = [0; 4];

impl Exposure {
    /// All of it zero, so that it takes no room in the module's file.
    pub const fn new() -> Self {
        Self {
            stencil: Stencil::new(),
            carry: Carry {
                window: 0,
                press: 0,
                size: [0; 2],
            },
            origin: [0; 2],
            start: 0.0,
            last: 0.0,
            covered: [false; CELLS],
            shadows: 0,
            dose: [0.0; CELLS],
            touched: UNTOUCHED,
            places: 0,
        }
    }

    /// The stencil's figure, to draw it by.
    pub fn figure(&mut self) -> &Figure {
        self.stencil.figure.make();
        &self.stencil.figure
    }

    /// Lets this step expose as many places as any. The world's first step
    /// also cuts the stencil, so that no carry has to wait for it.
    pub fn new_step(&mut self) {
        self.places = STEP_PLACES;
        self.stencil.cut();
    }

    /// A blank sheet under a new carry, its stencil at `origin` at `now`, with
    /// these `shadows`.
    pub fn begin(&mut self, carry: Carry, origin: [i32; 2], now: f64, shadows: &[Cells]) {
        self.stencil.cut();
        self.carry = carry;
        self.origin = origin;
        self.start = now;
        self.last = now;
        self.dose.fill(0.0);
        self.touched = UNTOUCHED;
        self.shadows = !signature(shadows);
        self.shade(shadows, now);
    }

    /// Whether `carry` goes on from what this exposure saw last at `now`.
    pub fn continues(&self, carry: Carry, now: f64) -> bool {
        self.carry == carry && now >= self.last
    }

    /// The stencil was seen at `to` at `now`. One that had rested long before
    /// it was seen elsewhere rested until a bin before.
    pub fn follow(&mut self, to: [i32; 2], now: f64) {
        if to != self.origin && now - self.last > BIN_MS {
            self.expose(self.origin, now - BIN_MS);
        }
        self.expose(to, now);
    }

    /// The stencil rested where it was last seen until `now`.
    pub fn rest(&mut self, now: f64) {
        self.expose(self.origin, now);
    }

    /// The other windows cover `shadows` from `now` on. The light that came
    /// before falls as they covered it: a new shadow cannot take back light
    /// already received.
    pub fn shade(&mut self, shadows: &[Cells], now: f64) {
        let seen = signature(shadows);
        if seen == self.shadows {
            return;
        }
        self.rest(now);
        self.shadows = seen;
        self.covered.fill(false);
        for &[left, top, right, bottom] in shadows {
            let (from, to) = (left.max(0), right.min(CELL_COLUMNS as i32));
            if from >= to {
                continue;
            }
            for row in top.max(0)..bottom.min(CELL_ROWS as i32) {
                let row = row as usize * CELL_COLUMNS;
                self.covered[row + from as usize..row + to as usize].fill(true);
            }
        }
    }

    /// Lays the light of the time since the stencil was last seen along the
    /// straight way from there to `to`, where it is seen at `now`.
    fn expose(&mut self, to: [i32; 2], now: f64) {
        if !(now > self.last) {
            return;
        }
        // A time a whole number of bins on stays in that bin, whatever the
        // rounding of the times it is measured between.
        let bin = |time: f64| ((time - self.start) / BIN_MS + 1.0e-6) as u64;
        let first = bin(self.last);
        let bins = bin(now).saturating_sub(first);
        if bins > 0 {
            let places = if to == self.origin {
                1
            } else {
                bins.min(STRETCH_PLACES).min(u64::from(self.places.max(1)))
            };
            self.places = self.places.saturating_sub(places as u32);
            let since = self.last - self.start;
            let length = now - self.last;
            for place in 0..places {
                let left = bins * place / places;
                let right = bins * (place + 1) / places;
                // The middle of these bins, on the carry's clock.
                let sample = (first + (left + right).div_ceil(2)) as f64 * BIN_MS;
                let along = ((sample - since) / length).clamp(0.0, 1.0);
                let at = [0, 1].map(|axis| {
                    let from = f64::from(self.origin[axis]);
                    let way = f64::from(to[axis] - self.origin[axis]);
                    let at = from + way * along;
                    (if at < 0.0 { at - 0.5 } else { at + 0.5 }) as i32
                });
                self.add(at, (right - left) as f32);
            }
        }
        self.origin = to;
        self.last = now;
    }

    /// The stencil at `at` passes `bins` of its light to every cell it covers
    /// that no other window does.
    fn add(&mut self, [x, y]: [i32; 2], bins: f32) {
        let stencil = &self.stencil;
        for row in 0..ROWS {
            let down = y + row as i32;
            if down < 0 || down >= CELL_ROWS as i32 {
                continue;
            }
            let [first, end] = stencil.spans[row].map(|column| x + i32::from(column));
            let (first, end) = (first.max(0), end.min(CELL_COLUMNS as i32));
            if first >= end {
                continue;
            }
            let [left, top, right, bottom] = self.touched;
            self.touched = if right <= left {
                [first, down, end, down + 1]
            } else {
                [
                    left.min(first),
                    top.min(down),
                    right.max(end),
                    bottom.max(down + 1),
                ]
            };
            let cells = down as usize * CELL_COLUMNS + first as usize
                ..down as usize * CELL_COLUMNS + end as usize;
            let from = row * COLUMNS + (first - x) as usize;
            let light = &stencil.light[from..from + cells.len()];
            let covered = &self.covered[cells.clone()];
            let doses = self.dose[cells].iter_mut().zip(covered).zip(light);
            for ((dose, covered), light) in doses {
                if !covered {
                    *dose = (*dose + bins * f32::from(*light)).min(MOST_DOSE);
                }
            }
        }
    }

    /// Lifts the stencil at `now` and hands the whole dose to texture `slot`.
    /// Answers whether the host took it. The dose is used up.
    pub fn develop(&mut self, now: f64, slot: u32) -> bool {
        self.rest(now);
        let [left, top, right, bottom] = self.touched;
        // No dose is above the most, so none is above the last level.
        let level = |dose: f32| (dose * (LEVELS / MOST_DOSE) + 0.5) as u32;
        let pairs = CELL_COLUMNS / 2;
        // Each channel takes the two cells at twice its place, so every dose
        // is read before a channel is written over it, row by row.
        for row in 0..CELL_ROWS {
            let channels = row * pairs..(row + 1) * pairs;
            if !(top..bottom).contains(&(row as i32)) {
                self.dose[channels].fill(0.0);
                continue;
            }
            let first = (left.max(0) as usize) / 2;
            let end = (right.max(0) as usize).div_ceil(2).min(pairs);
            for pair in 0..pairs {
                let cell = row * CELL_COLUMNS + pair * 2;
                let mut value = 0;
                if (first..end).contains(&pair) {
                    value = level(self.dose[cell]) * LEVEL_BASE + level(self.dose[cell + 1]);
                }
                self.dose[cell / 2] = value as f32;
            }
        }
        self.touched = UNTOUCHED;
        write_data_texture(
            slot,
            TEXELS_ACROSS,
            TEXELS_DOWN,
            &self.dose[..TEXTURE_FLOATS],
        )
        .is_ok()
    }
}

/// One number for a set of shadows, the same for the same set.
fn signature(shadows: &[Cells]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for value in shadows.iter().flatten() {
        hash = (hash ^ u64::from(*value as u32)).wrapping_mul(0x0100_0000_01b3);
    }
    hash ^ shadows.len() as u64
}
