//! Draws the flock: dark birds, and one larger red one among them.
//!
//! Birds near each other share a path, so that a picture stays well within
//! the paths it may have, while no path grows larger than a corner of the
//! sky. All outlines run the same way round, so where two birds overlap the
//! path stays filled.

use seeddesk_theme_kit::math::clamp;
use seeddesk_theme_sdk::{
    rgba_u32, scale_factor, DecorationLayer, LineCap, LineJoin, PathStyle, Stroke,
    VectorPathBuilder,
};

use crate::flight::Bird;
use crate::layout::{Point, BIRDS};

const FEATHERS: u32 = rgba_u32(0x13, 0x0e, 0x29, 0xff);
const RED: u32 = rgba_u32(0xb1, 0x28, 0x27, 0xff);
const TIPS: u32 = rgba_u32(0xff, 0xf2, 0xbe, 0xff);

/// The fewest and most parts of the sky, across and down, whose birds share
/// paths.
const PATCHES: [usize; 2] = [12, 8];
const MOST_PATCHES: [usize; 2] = [40, 24];
/// The largest a path may be, in device pixels: below the host's 2048.
const PIECE: f32 = 1_900.0;
/// The commands of one bird's outline.
const OUTLINE: usize = 7;
/// Sixteen birds to a path.
type Path = VectorPathBuilder<112>;

/// From wingtip to wingtip, in logical pixels, on a display this wide.
pub fn span(width: f32) -> f32 {
    clamp(width * 0.024, 16.0, 54.0)
}

/// The larger bird's.
fn wide_span(width: f32) -> f32 {
    (span(width) * 4.0 / 3.0).min(68.0)
}

/// How much room a bird takes around its middle.
pub fn room(width: f32) -> f32 {
    wide_span(width) * 0.5 + 4.0
}

/// How far the line along a wing lies below the body at the tip, the wrist
/// and the shoulder, in halves of the span; wings beat most at the tip.
fn wing(beat: f32) -> [f32; 3] {
    [
        0.128 - 0.57 * beat,
        -0.2 - 0.17 * beat,
        -0.17 - 0.036 * beat,
    ]
}

/// Adds the outline of a bird, clockwise from its left wingtip.
fn outline(path: &mut Path, [x, y]: Point, half: f32, beat: f32) {
    let at = |dx: f32, dy: f32| [x + dx * half, y + dy * half];
    let [tip, wrist, shoulder] = wing(beat);
    path.move_to(at(-1.0, tip))
        .quad_to(at(-0.62, wrist - 0.17), at(-0.25, shoulder - 0.15))
        .line_to(at(0.0, -0.22))
        .line_to(at(0.25, shoulder - 0.15))
        .quad_to(at(0.62, wrist - 0.17), at(1.0, tip))
        .quad_to(at(0.3, wrist + 0.2), at(0.0, 0.3))
        .quad_to(at(-0.3, wrist + 0.2), at(-1.0, tip));
}

/// Draws `birds` on a display of `size` whose corner lies at `origin`.
pub fn draw(birds: &[Bird; BIRDS], origin: Point, size: Point) {
    let span = span(size[0]);
    let place = |bird: &Bird, half: f32| {
        [0, 1].map(|axis| clamp(bird.place[axis] - origin[axis], half, size[axis] - half))
    };
    const NOBODY: u8 = u8::MAX;
    // A path reaches half a bird past its patch on either side.
    let device = clamp(scale_factor(), 0.1, 16.0);
    let reach = (PIECE / device - span).max(1.0);
    let patches = [0, 1]
        .map(|axis| ((size[axis] / reach) as usize + 1).clamp(PATCHES[axis], MOST_PATCHES[axis]));
    let mut newest = [NOBODY; MOST_PATCHES[0] * MOST_PATCHES[1]];
    let mut older = [NOBODY; BIRDS];
    // The first bird is the red one.
    for (index, bird) in birds.iter().enumerate().skip(1) {
        let [x, y] = place(bird, span * 0.5);
        let at = |place: f32, axis: usize| {
            ((place * patches[axis] as f32 / size[axis]) as usize).min(patches[axis] - 1)
        };
        let patch = &mut newest[at(y, 1) * patches[0] + at(x, 0)];
        older[index] = *patch;
        *patch = index as u8;
    }
    let mut path = Path::new();
    let style = PathStyle::filled(FEATHERS);
    let draw = |path: &mut Path, style: &PathStyle| {
        if !path.is_empty() {
            // One the host refuses is only missing from the picture.
            let _ = path.emit(DecorationLayer::Background, style);
            path.clear();
        }
    };
    for &first in &newest[..patches[0] * patches[1]] {
        let mut next = first;
        while next != NOBODY {
            let index = usize::from(next);
            if path.remaining() < OUTLINE {
                draw(&mut path, &style);
            }
            let bird = &birds[index];
            outline(&mut path, place(bird, span * 0.5), span * 0.5, bird.beat);
            next = older[index];
        }
        draw(&mut path, &style);
    }

    let half = wide_span(size[0]) * 0.5;
    let [red, ..] = birds;
    let [x, y] = place(red, half);
    outline(&mut path, [x, y], half, red.beat);
    draw(&mut path, &PathStyle::filled(RED));
    // Its pale leading edge shows it even high up in the dark sky.
    let at = |dx: f32, dy: f32| [x + dx * half, y + dy * half];
    let [tip, wrist, shoulder] = wing(red.beat);
    path.move_to(at(-1.0, tip))
        .quad_to(at(-0.62, wrist - 0.15), at(-0.25, shoulder - 0.13))
        .move_to(at(0.25, shoulder - 0.13))
        .quad_to(at(0.62, wrist - 0.15), at(1.0, tip));
    let edge = Stroke {
        cap: LineCap::Round,
        join: LineJoin::Bevel,
        ..Stroke::new(TIPS, half * 0.09)
    };
    draw(&mut path, &PathStyle::stroked(edge));
}
