//! What one display shows: the theme's `marquetry-cabinet` material, drawn
//! once over the whole display on `DecorationLayer::Background`.
//!
//! The material shades every device pixel itself: the recess and its
//! brass-strung apron, each veneer's growth rings, fibres, mitre, bevelled
//! brass edge, compass and rivets, each stud's bezel and nacre, the veneer in
//! flight turned about its pin, and the threads of the rest of the repair.
//! This module only says where everything lies, one row of the data texture
//! per display, so a whole board costs one pass and no vector paths.

use seeddesk_theme_kit::math::clamp01;
use seeddesk_theme_sdk::{emit_material_pass, material_id, DecorationLayer, Rect};

use crate::fit::{Board, Cell, Exchange, Grid, LIMIT};

/// One texel per grid cell, then the grid and the veneer in flight.
pub const ROW_TEXELS: usize = LIMIT + 2;

const BARE: f32 = 0.0;
const STUD: f32 = 1.0;
/// One end of a veneer whose other end lies in direction `code`
/// ([`direction_code`]).
const VENEER: f32 = 2.0;

const GOLD_THREAD: u32 = 1;
const PEARL_THREAD: u32 = 2;

const SLIDE: u32 = 1;
const PIVOT: u32 = 2;
const DROP: u32 = 3;

/// How wide a veneer may be across its grain, so a long cut on a coarse grid
/// stays slim and shows the recess around it.
const MOST_VENEER_SIDE: f32 = 140.0;
const VENEER_AREA: f32 = 48_000.0;

/// `0` right, `1` left, `2` down, `3` up, from cell `from` to its neighbour
/// `to`: a neighbour one further is to the right, one before to the left, and
/// any other one row further down or up.
fn direction_code(from: usize, to: usize) -> u32 {
    if to == from + 1 {
        0
    } else if to + 1 == from {
        1
    } else if to > from {
        2
    } else {
        3
    }
}

/// Selects one of the three veneer woods (`0` walnut, `1` cherry, `2` maple)
/// for the veneer anchored at `pin`, lighter where the daylight falls across
/// the desk.
fn tone(grid: Grid, pin: usize) -> u32 {
    let x = pin % grid.cols;
    let y = pin / grid.cols;
    let daylight = 1.0
        - (1.7 * x as f32 / grid.cols.max(1) as f32 + 0.9 * y as f32 / grid.rows.max(1) as f32
            - 0.89)
            .abs();
    let hue = fleck(x, y) + 0.64 * daylight;
    u32::from(hue > 0.52) + u32::from(hue > 1.05)
}

/// Deterministic hash of one grid cell.
fn fleck(x: usize, y: usize) -> f32 {
    let n = (x as u32).wrapping_add((y as u32).wrapping_mul(719));
    let n = (n ^ (n >> 9)).wrapping_mul(0x9e37_79b9);
    ((n ^ (n >> 11)) & 255) as f32 / 255.0
}

/// The side of a veneer across its grain: a whole cell, but never wider than
/// [`MOST_VENEER_SIDE`], and narrower still on the coarsest grids.
fn veneer_side(pitch: f32) -> f32 {
    pitch.min(MOST_VENEER_SIDE).min(VENEER_AREA / pitch)
}

fn seat_veneer(row: &mut [[f32; 4]; ROW_TEXELS], a: usize, b: usize, wood: u32) {
    row[a] = [VENEER + direction_code(a, b) as f32, wood as f32, 0.0, 0.0];
    row[b] = [VENEER + direction_code(b, a) as f32, wood as f32, 0.0, 0.0];
}

fn thread(threads: &mut [u32; LIMIT], a: usize, b: usize, kind: u32) {
    threads[a] |= kind << (2 * direction_code(a, b));
    threads[b] |= kind << (2 * direction_code(b, a));
}

/// Writes `board` as the material reads it into `row`. `in_flight` is the
/// exchange to show moving, none for a still picture.
pub fn encode(board: &Board, in_flight: Option<Exchange>, row: &mut [[f32; 4]; ROW_TEXELS]) {
    row.fill([0.0; 4]);
    let g = board.grid;
    let count = g.count();
    if count == 0 {
        return;
    }
    for i in 0..count {
        match board.cells[i] {
            Cell::Joint(j) if !g.even(i) => {
                if in_flight.is_some_and(|step| step.pin as usize == i) {
                    // The veneer leaving cell `j` uncovers its stud there.
                    row[i] = [BARE; 4];
                    row[j as usize] = [STUD, 0.0, 0.0, 0.0];
                } else {
                    seat_veneer(row, i, j as usize, tone(g, i));
                }
            }
            Cell::Stud => row[i] = [STUD, 0.0, 0.0, 0.0],
            Cell::Joint(_) | Cell::Hole => {}
        }
    }

    let mut flight = 0.0;
    let mut pin = 0.0;
    if let Some(change) = in_flight {
        // A pale thread crosses each new seam, a gold one follows the joint
        // it frees, as far as the next stud.
        let mut threads = [0u32; LIMIT];
        for step in &board.path[board.index..board.path_len] {
            thread(
                &mut threads,
                step.gap as usize,
                step.pin as usize,
                PEARL_THREAD,
            );
            let Cell::Joint(freed) = board.cells[step.pin as usize] else {
                break;
            };
            thread(&mut threads, step.pin as usize, freed as usize, GOLD_THREAD);
        }
        for (texel, bits) in row.iter_mut().zip(threads).take(count) {
            texel[2] = bits as f32;
        }

        let p = change.pin as usize;
        let to_gap = direction_code(p, change.gap as usize);
        let (mode, to_freed) = match board.cells[p] {
            Cell::Joint(freed) => {
                let to_freed = direction_code(p, freed as usize);
                // In line when the freed end lies opposite the gap.
                let mode = if to_freed ^ to_gap == 1 { SLIDE } else { PIVOT };
                (mode, to_freed)
            }
            _ => (DROP, 0),
        };
        flight = (mode + 4 * tone(g, p) + 16 * to_gap + 64 * to_freed) as f32;
        pin = p as f32;
    }

    let pitch = g.pitch as f32;
    row[LIMIT] = [g.left, g.top, pitch, g.cols as f32];
    row[LIMIT + 1] = [g.rows as f32, veneer_side(pitch), flight, pin];
}

/// The eased progress of the exchange in flight.
pub fn eased(fraction: f32) -> f32 {
    let f = clamp01(fraction);
    f * f * (3.0 - 2.0 * f)
}

/// Draws the cabinet of the display whose board is row `row` of the data
/// texture over the whole display.
pub fn draw(row: usize, flight: f32, size: [f32; 2]) {
    let Some(shader) = material_id(0) else {
        return;
    };
    let [width, height] = size;
    let _ = emit_material_pass(
        DecorationLayer::Background,
        shader,
        Rect::new(0.0, 0.0, width, height),
        [(row + 1) as f32, flight, width, height],
        None,
    );
}
