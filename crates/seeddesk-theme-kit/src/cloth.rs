//! A window of woven cloth, pulled along by the hand that drags it.
//!
//! Nine by nine masses hang together by yarns across and down, by the shear
//! between them and by their stiffness against folding. Each moves in the plane
//! of the window and in and out of it, and the folds that makes show as light
//! and shadow. Keep one [`Cloth`] for each window that is dragged, as
//! [`wobble`](crate::wobble) describes: [`pull`](Cloth::pull) and
//! [`step`](Cloth::step) it in `world_step`, and bend the window by
//! [`warp`](Cloth::warp).
//!
//! A step of 5 ms takes some 35,000 fuel, and a call of [`Cloth::step`] makes
//! at most [`MOST_STEPS`] of them.

use seeddesk_theme_sdk::MAX_WINDOW_LATTICE_EXTENT;

use crate::lattice_curves::Bend;
use crate::math::{clamp, clamp01, finite, lerp, sqrt};

const SIDE: usize = 9;
const POINTS: usize = SIDE * SIDE;
type Vector = [f32; 3];
type Grid = [Vector; POINTS];
const REST: Grid = [[0.0; 3]; POINTS];

const STEP_MS: f32 = 5.0;

/// The most steps one call makes. Time beyond them is let go of, so a display
/// that stalls costs no burst of work.
pub const MOST_STEPS: u32 = 6;

/// How a cloth hangs together. All but `reach` go from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Weave {
    /// How little the yarns that run down and across stretch.
    pub down: f32,
    pub across: f32,
    /// How little it pulls askew.
    pub shear: f32,
    /// How little it folds.
    pub bending: f32,
    /// How soon it comes to rest.
    pub damping: f32,
    /// The farthest any part moves, in pixels: 1 to 512.
    pub reach: f32,
    /// How dark its folds are.
    pub shade: f32,
}

impl Default for Weave {
    fn default() -> Self {
        Self {
            down: 0.6,
            across: 0.6,
            shear: 0.5,
            bending: 0.4,
            damping: 0.4,
            reach: 64.0,
            shade: 0.2,
        }
    }
}

impl Weave {
    fn held(self) -> Self {
        Self {
            down: clamp(self.down, 0.1, 1.0),
            across: clamp(self.across, 0.1, 1.0),
            shear: clamp(self.shear, 0.1, 1.0),
            bending: clamp01(self.bending),
            damping: clamp01(self.damping),
            reach: clamp(self.reach, 1.0, 512.0),
            shade: clamp(self.shade, -1.0, 1.0),
        }
    }
}

/// How far each part of a window of cloth is from its place, and how fast it
/// moves.
#[derive(Clone, Debug, PartialEq)]
pub struct Cloth {
    /// Between two neighbours, in pixels.
    cell: [f32; 2],
    /// The four masses round the place it is held at: they hold still, and so
    /// does that place between them.
    pins: Option<[usize; 4]>,
    offset: Grid,
    velocity: Grid,
    owed_ms: f32,
}

impl Default for Cloth {
    fn default() -> Self {
        Self::new([1.0, 1.0])
    }
}

impl Cloth {
    /// A window of `size` pixels at rest, held nowhere.
    #[must_use]
    pub const fn new(size: [f32; 2]) -> Self {
        let cells = (SIDE - 1) as f32;
        Self {
            cell: [
                clamp(size[0], 32.0, MAX_WINDOW_LATTICE_EXTENT) / cells,
                clamp(size[1], 32.0, MAX_WINDOW_LATTICE_EXTENT) / cells,
            ],
            pins: None,
            offset: REST,
            velocity: REST,
            owed_ms: 0.0,
        }
    }

    /// Takes hold of it at `grip`, a place on it from 0 to 1 each way.
    pub fn hold(&mut self, grip: [f32; 2]) {
        let [col, row] =
            grip.map(|along| ((clamp01(along) * (SIDE - 1) as f32) as usize).min(SIDE - 2));
        let first = row * SIDE + col;
        let pins = [first, first + 1, first + SIDE, first + SIDE + 1];
        for pin in pins {
            self.offset[pin] = [0.0; 3];
            self.velocity[pin] = [0.0; 3];
        }
        self.pins = Some(pins);
    }

    pub const fn let_go(&mut self) {
        self.pins = None;
    }

    /// The window moved by `delta` pixels under the hand: what is not held
    /// stays behind until the yarns pull it along. Cloth held nowhere moves as
    /// one.
    pub fn pull(&mut self, delta: [f32; 2], weave: Weave) {
        let Some(pins) = self.pins else {
            return;
        };
        let (delta, reach) = (delta.map(finite), weave.held().reach);
        for (index, point) in self.offset.iter_mut().enumerate() {
            if !pins.contains(&index) {
                point[0] -= delta[0];
                point[1] -= delta[1];
                hold_within(point, reach);
            }
        }
    }

    /// Moves on by `dt_ms`, in even steps, so it looks the same at every
    /// refresh rate.
    pub fn step(&mut self, weave: Weave, dt_ms: f32) {
        let weave = weave.held();
        let most = STEP_MS * MOST_STEPS as f32;
        self.owed_ms = clamp(self.owed_ms + finite(dt_ms), 0.0, most);
        while self.owed_ms >= STEP_MS {
            self.owed_ms -= STEP_MS;
            self.advance(&weave);
        }
    }

    /// One step. This is most of what a drag costs, so it is written out by
    /// axis: a module is compiled for size, which keeps short loops as loops.
    fn advance(&mut self, weave: &Weave) {
        let mut force = REST;
        self.stretch(weave, &mut force);
        self.fold(weave.bending * 650.0, &mut force);
        // A weak pull home keeps cloth that nothing holds from drifting. With
        // the stiffest weave this stays well within what a step can follow.
        let seconds = STEP_MS * 0.001;
        let decay = 1.0 / (1.0 + seconds * (11.0 + 15.0 * weave.damping));
        let reach = weave.reach;
        let masses = self.offset.iter_mut().zip(&mut self.velocity);
        for ((point, velocity), force) in masses.zip(&force) {
            let moved = |at: f32, speed: f32, force: f32| {
                let speed = decay * (speed + seconds * (force - 395.0 * at));
                (at + seconds * speed, speed)
            };
            let (x, vx) = moved(point[0], velocity[0], force[0]);
            let (y, vy) = moved(point[1], velocity[1], force[1]);
            let (z, vz) = moved(point[2], velocity[2], force[2]);
            *point = [x, y, z];
            *velocity = [vx, vy, vz];
            if hold_within(point, reach) {
                // Only the speed that pushes on outward is lost.
                let outward = dot(*point, *velocity).max(0.0) / (reach * reach);
                *velocity = plus(*velocity, *point, -outward);
            }
        }
        for pin in self.pins.into_iter().flatten() {
            self.offset[pin] = [0.0; 3];
            self.velocity[pin] = [0.0; 3];
        }
    }

    /// Yarns pull their ends together. Those across run over and under those
    /// down, so that stretching lifts the cloth one way and squeezing it folds
    /// it the other.
    fn stretch(&self, weave: &Weave, force: &mut Grid) {
        const TENSION: f32 = 1650.0;
        const WAVE: f32 = 0.36;
        let [width, height] = self.cell;
        let diagonal = sqrt(width * width + height * height);
        let (dx, dy) = (width / diagonal, height / diagonal);
        let (across, down) = (8400.0 * weave.across, 8400.0 * weave.down);
        let shear = 3800.0 * weave.shear;
        for row in 0..SIDE {
            for col in 0..SIDE {
                let at = row * SIDE + col;
                let here = self.offset[at];
                let mut pulled = force[at];
                if col + 1 < SIDE {
                    let [x, y, z] = difference(self.offset[at + 1], here);
                    let stretched = (x + WAVE * z) * across;
                    let pull = [
                        stretched + TENSION * x,
                        TENSION * y,
                        WAVE * stretched + TENSION * z,
                    ];
                    pulled = plus(pulled, pull, 1.0);
                    force[at + 1] = plus(force[at + 1], pull, -1.0);
                }
                if row + 1 < SIDE {
                    let below = at + SIDE;
                    let [x, y, z] = difference(self.offset[below], here);
                    let stretched = (y - WAVE * z) * down;
                    let pull = [
                        TENSION * x,
                        stretched + TENSION * y,
                        TENSION * z - WAVE * stretched,
                    ];
                    pulled = plus(pulled, pull, 1.0);
                    force[below] = plus(force[below], pull, -1.0);
                    if col + 1 < SIDE {
                        let [x, y, _] = self.offset[below + 1];
                        let askew = ((x - here[0]) * dx + (y - here[1]) * dy) * shear;
                        pulled[0] += askew * dx;
                        pulled[1] += askew * dy;
                        force[below + 1][0] -= askew * dx;
                        force[below + 1][1] -= askew * dy;
                    }
                    if col > 0 {
                        let [x, y, _] = self.offset[below - 1];
                        let askew = ((y - here[1]) * dy - (x - here[0]) * dx) * shear;
                        pulled[0] -= askew * dx;
                        pulled[1] += askew * dy;
                        force[below - 1][0] += askew * dx;
                        force[below - 1][1] -= askew * dy;
                    }
                }
                force[at] = pulled;
            }
        }
    }

    /// Three masses in a row push back into one line.
    fn fold(&self, stiffness: f32, force: &mut Grid) {
        if stiffness == 0.0 {
            return;
        }
        for line in 0..SIDE {
            for place in 1..SIDE - 1 {
                for (at, stride) in [(line * SIDE + place, 1), (place * SIDE + line, SIDE)] {
                    let (before, after) = (at - stride, at + stride);
                    let ends = plus(self.offset[before], self.offset[after], 1.0);
                    let bent = plus(ends, self.offset[at], -2.0);
                    force[before] = plus(force[before], bent, -stiffness);
                    force[at] = plus(force[at], bent, 2.0 * stiffness);
                    force[after] = plus(force[after], bent, -stiffness);
                }
            }
        }
    }

    /// Whether it is all but at rest: then it is laid exactly flat, and the
    /// world may rest too.
    pub fn settle(&mut self) -> bool {
        let below =
            |grid: &Grid, most: f32| grid.as_flattened().iter().all(|along| along.abs() < most);
        let settled = below(&self.offset, 0.16) && below(&self.velocity, 3.0);
        if settled {
            self.offset = REST;
            self.velocity = REST;
            self.owed_ms = 0.0;
        }
        settled
    }

    /// How the cloth lies now, never folded over itself. Draw it in straight
    /// pieces ([`set_smooth(false)`](seeddesk_theme_sdk::LatticeWriter::set_smooth)):
    /// its places are its own, and a curve between them would swing past.
    #[inline]
    pub fn warp(&self, weave: Weave) -> impl Fn(f32, f32) -> Bend + '_ {
        let calmer = self.calmer();
        let shade = weave.held().shade;
        let at_point = move |col: usize, row: usize| self.lies(col, row, calmer, shade);
        move |u, v| {
            const CELLS: f32 = (SIDE - 1) as f32;
            let (x, y) = (clamp01(u) * CELLS, clamp01(v) * CELLS);
            let (col, row) = ((x as usize).min(SIDE - 2), (y as usize).min(SIDE - 2));
            let (across, down) = (x - col as f32, y - row as f32);
            // The host's own grid falls on the masses.
            let line = |row: usize| match across {
                0.0 => at_point(col, row),
                1.0 => at_point(col + 1, row),
                _ => mixed(at_point(col, row), at_point(col + 1, row), across),
            };
            match down {
                0.0 => line(row),
                1.0 => line(row + 1),
                _ => mixed(line(row), line(row + 1), down),
            }
        }
    }

    /// How much smaller to draw every offset, so that no two neighbours come
    /// so close that the cloth passes through itself.
    fn calmer(&self) -> f32 {
        const STEEPEST: f32 = 0.56;
        let mut steepest = 0.0_f32;
        for (at, point) in self.offset.iter().enumerate() {
            let (col, row) = (at % SIDE, at / SIDE);
            for (inside, other, cell) in [
                (col + 1 < SIDE, at + 1, self.cell[0]),
                (row + 1 < SIDE, at + SIDE, self.cell[1]),
            ] {
                if inside {
                    let [x, y, _] = difference(self.offset[other], *point);
                    steepest = steepest.max((x * x + y * y) / (cell * cell));
                }
            }
        }
        STEEPEST / sqrt(steepest).max(STEEPEST)
    }

    fn lies(&self, col: usize, row: usize, calmer: f32, shade: f32) -> Bend {
        let at = row * SIDE + col;
        // Between both neighbours, or to the only one at a hem.
        let slope = |place: usize, stride: usize, cell: f32| -> Vector {
            let before = if place == 0 { at } else { at - stride };
            let after = if place == SIDE - 1 { at } else { at + stride };
            let cells = if place == 0 || place == SIDE - 1 {
                1.0
            } else {
                2.0
            };
            difference(self.offset[after], self.offset[before])
                .map(|along| along * calmer / (cells * cell))
        };
        let across = slope(col, 1, self.cell[0]);
        let down = slope(row, SIDE, self.cell[1]);
        // A low light from the upper left picks out the folds; cloth drawn
        // together or askew is denser, and darker.
        let grazing = 14.0 * across[2] + 10.0 * down[2];
        let stretched = across[0] + down[1];
        let askew = (across[1] + down[0]).abs();
        let shadow = clamp(grazing - 2.5 * stretched + 1.6 * askew, -0.55, 1.0);
        let [x, y, _] = self.offset[at];
        Bend {
            offset: [x * calmer, y * calmer],
            shade: shade * shadow,
        }
    }
}

fn mixed(one: Bend, other: Bend, share: f32) -> Bend {
    Bend {
        offset: [0, 1].map(|axis| lerp(one.offset[axis], other.offset[axis], share)),
        shade: lerp(one.shade, other.shade, share),
    }
}

/// `one` and `share` of `other`.
#[inline(always)]
fn plus(one: Vector, other: Vector, share: f32) -> Vector {
    [
        one[0] + other[0] * share,
        one[1] + other[1] * share,
        one[2] + other[2] * share,
    ]
}

#[inline(always)]
fn difference(one: Vector, other: Vector) -> Vector {
    [one[0] - other[0], one[1] - other[1], one[2] - other[2]]
}

#[inline(always)]
fn dot(one: Vector, other: Vector) -> f32 {
    one[0] * other[0] + one[1] * other[1] + one[2] * other[2]
}

/// Holds `point` within `reach` of its place, and says whether it was farther.
fn hold_within(point: &mut Vector, reach: f32) -> bool {
    let squared = dot(*point, *point);
    if squared <= reach * reach {
        return false;
    }
    let shorter = reach / sqrt(squared);
    *point = point.map(|along| finite(along * shorter));
    true
}
