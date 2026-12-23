//! Outlines, written into the SDK's [`VectorPathBuilder`].
//!
//! Every shape is added whole or not at all: one that does not fit into what
//! is left of the path answers [`HostError::BudgetExceeded`], and one that
//! cannot be drawn [`HostError::InvalidInput`], with the path as it was.
//! Closed shapes run clockwise on screen, where y points down, so a shape
//! within another is a hole only under [`PathStyle::even_odd`].
//!
//! [`PathStyle::even_odd`]: seeddesk_theme_sdk::PathStyle::even_odd

use seeddesk_theme_sdk::{HostError, PathCommand, VectorPathBuilder};

use crate::math::{lerp, lerp2, sin_cos, PI, TAU};

type Point = [f32; 2];
type Drawn = Result<(), HostError>;

/// Farther out than this nothing is ever visible, and sums of coordinates
/// would lose the pixels.
const MAX_COORDINATE: f32 = 1.0e6;

/// Checks a shape's numbers and that `commands` more fit.
fn admit<const N: usize>(
    path: &VectorPathBuilder<N>,
    commands: usize,
    numbers: &[f32],
    drawable: bool,
) -> Drawn {
    // Not a number is within no range.
    let bounded = numbers.iter().all(|number| number.abs() <= MAX_COORDINATE);
    if !bounded || !drawable {
        Err(HostError::InvalidInput)
    } else if commands > path.remaining() {
        Err(HostError::BudgetExceeded)
    } else {
        Ok(())
    }
}

fn on_circle(center: Point, radius: f32, angle: f32) -> Point {
    let (sin, cos) = sin_cos(angle);
    [center[0] + radius * cos, center[1] + radius * sin]
}

/// Adds a closed outline through `count` points.
fn outline<const N: usize>(
    path: &mut VectorPathBuilder<N>,
    count: u32,
    point: impl Fn(u32) -> Point,
) -> Drawn {
    path.move_to(point(0));
    for index in 1..count {
        path.line_to(point(index));
    }
    path.close().check()
}

/// A regular polygon. `rotation`, in radians, turns its first corner from the
/// right.
pub fn polygon<const N: usize>(
    path: &mut VectorPathBuilder<N>,
    center: Point,
    radius: f32,
    sides: u32,
    rotation: f32,
) -> Drawn {
    let [x, y] = center;
    let drawable = sides >= 3 && radius > 0.0;
    let commands = (sides as usize).saturating_add(1);
    admit(path, commands, &[x, y, radius, rotation], drawable)?;
    outline(path, sides, |index| {
        on_circle(center, radius, rotation + TAU * index as f32 / sides as f32)
    })
}

/// A star whose `points` tips reach `radii[0]` and whose notches `radii[1]`.
pub fn star<const N: usize>(
    path: &mut VectorPathBuilder<N>,
    center: Point,
    radii: [f32; 2],
    points: u32,
    rotation: f32,
) -> Drawn {
    let [x, y] = center;
    let drawable = points >= 2 && radii[0] > 0.0 && radii[1] > 0.0;
    let commands = (points as usize).saturating_mul(2).saturating_add(1);
    admit(
        path,
        commands,
        &[x, y, radii[0], radii[1], rotation],
        drawable,
    )?;
    outline(path, points * 2, |index| {
        let radius = radii[index as usize % 2];
        on_circle(center, radius, rotation + PI * index as f32 / points as f32)
    })
}

/// A regular polygon with every corner cut off: `cut` is the share of each
/// side taken away at either end, from 0 to one half.
pub fn faceted_polygon<const N: usize>(
    path: &mut VectorPathBuilder<N>,
    center: Point,
    radius: f32,
    sides: u32,
    cut: f32,
    rotation: f32,
) -> Drawn {
    let [x, y] = center;
    let drawable = sides >= 3 && radius > 0.0 && (0.0..=0.5).contains(&cut);
    let commands = (sides as usize).saturating_mul(2).saturating_add(1);
    admit(path, commands, &[x, y, radius, rotation], drawable)?;
    let corner = |index: u32| {
        on_circle(
            center,
            radius,
            rotation + TAU * (index % sides) as f32 / sides as f32,
        )
    };
    outline(path, sides * 2, |index| {
        let side = index / 2;
        let along = if index % 2 == 0 { cut } else { 1.0 - cut };
        lerp2(corner(side), corner(side + 1), along)
    })
}

/// How far a cubic curve's control points lie along the tangents to follow a
/// circle of radius 1 for `angle` radians, at most a quarter turn.
fn arc_handle(angle: f32) -> f32 {
    let (sin, cos) = sin_cos(angle * 0.25);
    4.0 / 3.0 * sin / cos
}

/// A rectangle with corners of `radius`, at most half its shorter side.
pub fn rounded_rect<const N: usize>(
    path: &mut VectorPathBuilder<N>,
    [x, y]: Point,
    [width, height]: [f32; 2],
    radius: f32,
) -> Drawn {
    let drawable = width > 0.0 && height > 0.0 && radius >= 0.0;
    admit(path, 10, &[x, y, width, height, radius], drawable)?;
    let radius = radius.min(width * 0.5).min(height * 0.5);
    let (right, bottom) = (x + width, y + height);
    let start = [x + radius, y];
    let corners = [
        ([right - radius, y], [right, y], [right, y + radius]),
        (
            [right, bottom - radius],
            [right, bottom],
            [right - radius, bottom],
        ),
        ([x + radius, bottom], [x, bottom], [x, bottom - radius]),
        ([x, y + radius], [x, y], start),
    ];
    // The control points lie on the sides, this share of the way back from
    // the corner to where the curve meets the side.
    let back = 1.0 - arc_handle(PI * 0.5);
    path.move_to(start);
    for (from, corner, to) in corners {
        path.line_to(from);
        path.cubic_to(lerp2(corner, from, back), lerp2(corner, to, back), to);
    }
    path.close().check()
}

/// Part of an ellipse from the angle `start` on, `sweep` radians clockwise or,
/// below 0, back; at most one whole turn. `join` goes on from the path's last
/// point with a straight line instead of starting a new outline.
pub fn arc<const N: usize>(
    path: &mut VectorPathBuilder<N>,
    center: Point,
    radii: [f32; 2],
    start: f32,
    sweep: f32,
    join: bool,
) -> Drawn {
    let [x, y] = center;
    let numbers = [x, y, radii[0], radii[1], start, sweep];
    let drawable = radii[0] > 0.0 && radii[1] > 0.0 && sweep != 0.0 && !(join && path.is_empty());
    let sweep = sweep.clamp(-TAU, TAU);
    // A quarter turn is the most one curve follows closely.
    let pieces = quarters(sweep);
    admit(path, pieces as usize + 1, &numbers, drawable)?;
    let step = sweep / pieces as f32;
    let handle = arc_handle(step);
    let place = |angle: f32, along: f32| {
        // A point on the ellipse, moved `along` its tangent there.
        let (sin, cos) = sin_cos(angle);
        [
            x + radii[0] * (cos - sin * along),
            y + radii[1] * (sin + cos * along),
        ]
    };
    let from = place(start, 0.0);
    if join {
        path.line_to(from);
    } else {
        path.move_to(from);
    }
    for piece in 0..pieces {
        let angle = start + step * piece as f32;
        let next = start + step * (piece + 1) as f32;
        path.cubic_to(place(angle, handle), place(next, -handle), place(next, 0.0));
    }
    path.check()
}

fn quarters(sweep: f32) -> u32 {
    let turns = sweep.abs() / (PI * 0.5);
    // Rounding must not turn a whole turn into five pieces.
    (1..4)
        .find(|pieces| turns <= *pieces as f32 + 1.0e-4)
        .unwrap_or(4)
}

/// A whole ellipse.
pub fn ellipse<const N: usize>(
    path: &mut VectorPathBuilder<N>,
    center: Point,
    radii: [f32; 2],
) -> Drawn {
    let numbers = [center[0], center[1], radii[0], radii[1]];
    admit(path, 6, &numbers, radii[0] > 0.0 && radii[1] > 0.0)?;
    arc(path, center, radii, 0.0, TAU, false)?;
    path.close().check()
}

/// A sine wave along a straight line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wave {
    pub from: Point,
    pub to: Point,
    /// How far it swings to either side.
    pub amplitude: f32,
    /// Whole swings between the ends.
    pub cycles: f32,
    /// Where in a swing it starts, in radians; growing it moves the wave.
    pub phase: f32,
}

impl Wave {
    /// The point at `t` from 0 to 1, `aside` pixels off the line, and the
    /// direction it goes there per unit of `t`.
    fn at(&self, t: f32, aside: f32) -> (Point, Point) {
        let along = [self.to[0] - self.from[0], self.to[1] - self.from[1]];
        let length = crate::math::length2(along);
        let normal = [-along[1] / length, along[0] / length];
        let turn = TAU * self.cycles;
        let (sin, cos) = sin_cos(self.phase + turn * t);
        let (swing, speed) = (self.amplitude * sin + aside, self.amplitude * turn * cos);
        let on_line = lerp2(self.from, self.to, t);
        (
            [
                on_line[0] + normal[0] * swing,
                on_line[1] + normal[1] * swing,
            ],
            [along[0] + normal[0] * speed, along[1] + normal[1] * speed],
        )
    }

    fn numbers(&self) -> [f32; 7] {
        let Self { from, to, .. } = *self;
        let shape = [self.amplitude, self.cycles, self.phase];
        [from[0], from[1], to[0], to[1], shape[0], shape[1], shape[2]]
    }

    fn drawable(&self, pieces: u32) -> bool {
        // Two ends that all but touch give no direction to swing across.
        let along = [self.to[0] - self.from[0], self.to[1] - self.from[1]];
        pieces > 0 && crate::math::length2(along) > 1.0e-3
    }

    /// Adds curves from `t[0]` to `t[1]` through points on the wave.
    fn follow<const N: usize>(
        &self,
        path: &mut VectorPathBuilder<N>,
        pieces: u32,
        t: [f32; 2],
        aside: f32,
    ) {
        // The curve with a given direction at both ends has its control
        // points a third of the way along them.
        let third = (t[1] - t[0]) / pieces as f32 / 3.0;
        let (mut from, mut going) = self.at(t[0], aside);
        for piece in 1..=pieces {
            let here = lerp(t[0], t[1], piece as f32 / pieces as f32);
            let (to, arriving) = self.at(here, aside);
            path.cubic_to(
                [from[0] + going[0] * third, from[1] + going[1] * third],
                [to[0] - arriving[0] * third, to[1] - arriving[1] * third],
                to,
            );
            (from, going) = (to, arriving);
        }
    }
}

/// An open wave of `pieces` curves; four a cycle look smooth.
pub fn wave_line<const N: usize>(
    path: &mut VectorPathBuilder<N>,
    wave: &Wave,
    pieces: u32,
) -> Drawn {
    let commands = (pieces as usize).saturating_add(1);
    admit(path, commands, &wave.numbers(), wave.drawable(pieces))?;
    path.move_to(wave.at(0.0, 0.0).0);
    wave.follow(path, pieces, [0.0, 1.0], 0.0);
    path.check()
}

/// A closed band `thickness` wide along a wave.
pub fn ribbon<const N: usize>(
    path: &mut VectorPathBuilder<N>,
    wave: &Wave,
    thickness: f32,
    pieces: u32,
) -> Drawn {
    let drawable = wave.drawable(pieces) && thickness > 0.0 && thickness <= MAX_COORDINATE;
    let commands = (pieces as usize).saturating_mul(2).saturating_add(3);
    admit(path, commands, &wave.numbers(), drawable)?;
    let half = thickness * 0.5;
    path.move_to(wave.at(0.0, -half).0);
    wave.follow(path, pieces, [0.0, 1.0], -half);
    path.line_to(wave.at(1.0, half).0);
    wave.follow(path, pieces, [1.0, 0.0], half);
    path.close().check()
}

/// The points around piece `index` of a curve through `points`: the ones it
/// goes from and to, and their neighbours. An open curve repeats its ends.
fn neighbours(points: &[Point], index: usize, closed: bool) -> [Point; 4] {
    let last = points.len() - 1;
    let at = |step: usize| {
        // `step` counts from the point before the piece.
        let place = index + step;
        if closed {
            points[(place + last) % points.len()]
        } else {
            points[place.saturating_sub(1).min(last)]
        }
    };
    [at(0), at(1), at(2), at(3)]
}

/// The place at `t` from 0 to 1 on the Catmull-Rom curve through `points`, or
/// none without points. Every piece between two points takes an equal share.
#[must_use]
pub fn catmull_rom(points: &[Point], closed: bool, t: f32) -> Option<Point> {
    let first = *points.first()?;
    let pieces = if closed {
        points.len()
    } else {
        points.len() - 1
    };
    if pieces == 0 {
        return Some(first.map(crate::math::finite));
    }
    let along = crate::math::clamp01(t) * pieces as f32;
    let piece = (along as usize).min(pieces - 1);
    let t = along - piece as f32;
    let [p0, p1, p2, p3] = neighbours(points, piece, closed);
    let blend = |axis: usize| {
        let [a, b, c, d] = [p0, p1, p2, p3]
            .map(|point| crate::math::clamp(point[axis], -MAX_COORDINATE, MAX_COORDINATE));
        let cubic = 3.0 * (b - c) + d - a;
        let square = 2.0 * a - 5.0 * b + 4.0 * c - d;
        b + 0.5 * t * (c - a + t * (square + t * cubic))
    };
    Some([blend(0), blend(1)])
}

/// The Catmull-Rom curve through `points`, drawn exactly.
pub fn spline<const N: usize>(
    path: &mut VectorPathBuilder<N>,
    points: &[Point],
    closed: bool,
) -> Drawn {
    let drawable = points.len() >= if closed { 3 } else { 2 };
    let pieces = if closed {
        points.len()
    } else {
        points.len().saturating_sub(1)
    };
    let commands = pieces + 1 + usize::from(closed);
    admit(path, commands, points.as_flattened(), drawable)?;
    path.move_to(points[0]);
    for piece in 0..pieces {
        let [before, from, to, after] = neighbours(points, piece, closed);
        let sixth = |axis: usize, start: Point, end: Point| (end[axis] - start[axis]) / 6.0;
        path.push(PathCommand::CubicTo(
            [0, 1].map(|axis| from[axis] + sixth(axis, before, to)),
            [0, 1].map(|axis| to[axis] - sixth(axis, from, after)),
            to,
        ));
    }
    if closed {
        path.close();
    }
    path.check()
}
