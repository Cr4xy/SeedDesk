//! Centripetal Catmull-Rom spline (sqrt span parameterization avoids cusps/loops on uneven pointer
//! bursts while interpolating every slow point). Each step permanently settles prior spans and
//! draws the last span from a provisional guess until the next point arrives.

use std::ops::Range;

/// Flattened segment length in picture pixels (PIECE) and per-span segment cap (MOST_PIECES); the
/// cap only binds on large pointer jumps where exact curvature is imperceptible.
const PIECE: f64 = 1.0;
const MOST_PIECES: u32 = 64;

/// How far, in picture pixels, the edge of a wide stroke laid in straight pieces may stand from
/// where the curve itself would put it: too little to see.
const BEND: f64 = 0.25;

/// Space knots by half the max recent step so pixel-rounded bursts don't kink jumps, while 1px slow
/// strokes keep every point.
const KNOT_SHARE: f64 = 0.5;

/// How many of the pointer's latest steps say how fast it is going. Enough to
/// span a burst and the jump after it.
const RECENT_STEPS: usize = 6;

/// How sharply the pointer has to turn, and how far it has to go each way, for the turn to be one
/// the person drew — the point of a "V" — rather than the rounding of a pixel or two.
const SHARP_TURN: f64 = std::f64::consts::FRAC_PI_3;
const TURN_LEG: f64 = 3.0;

/// A position with the pressure it was drawn at.
pub type Pressed = ((f64, f64), f64);

#[derive(Clone, Debug)]
pub struct Path {
    knots: Vec<Pressed>,
    /// Where the pointer is now, which may not be a knot yet.
    pointer: Pressed,
    /// Where it has been since the last knot without leaving one: only ever the few positions of
    /// one burst.
    passed: Vec<Pressed>,
    /// How far the pointer has travelled since the last knot, along the way
    /// it actually went rather than straight across.
    travelled: f64,
    recent: [f64; RECENT_STEPS],
    settled: usize,
    /// How far the disc laid along the path reaches from its middle.
    reach: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Step<P = (f64, f64)> {
    pub settled: Vec<P>,
    /// Provisional polyline for the unsettled tail (last span or two) up to the pointer; redrawn on
    /// the next step.
    pub tip: Vec<P>,
}

fn positions(chain: Vec<Pressed>) -> Vec<(f64, f64)> {
    chain.into_iter().map(|(at, _)| at).collect()
}

impl Path {
    pub fn new(start: (f64, f64)) -> Self {
        Self::pressed(start, 1.0)
    }

    /// A path whose pressure runs evenly from one knot to the next.
    pub fn pressed(start: (f64, f64), pressure: f64) -> Self {
        Self {
            knots: vec![(start, pressure)],
            pointer: (start, pressure),
            passed: Vec::new(),
            travelled: 0.0,
            recent: [0.0; RECENT_STEPS],
            settled: 0,
            reach: 0.0,
        }
    }

    /// The path, laid by a disc of `radius`: the wider that is, the longer the straight pieces it
    /// may be laid in before one of them shows.
    #[must_use]
    pub const fn drawn_at(mut self, radius: f64) -> Self {
        self.reach = radius;
        self
    }

    /// Where the pointer is now.
    pub const fn reached(&self) -> (f64, f64) {
        self.pointer.0
    }

    /// Advances the stroke; returns None when quantized input stays on the same picture pixel.
    pub fn extend(&mut self, point: (f64, f64)) -> Option<Step> {
        self.extend_pressed(point, 1.0).map(|step| Step {
            settled: positions(step.settled),
            tip: positions(step.tip),
        })
    }

    /// [`Path::extend`] with the pressure at `point`. A pen that only presses harder where it
    /// stands keeps the most it pressed there, and takes no step.
    pub fn extend_pressed(&mut self, point: (f64, f64), pressure: f64) -> Option<Step<Pressed>> {
        if point == self.pointer.0 {
            self.pointer.1 = self.pointer.1.max(pressure);
            if let Some(knot) = self.knots.last_mut().filter(|knot| knot.0 == point) {
                knot.1 = knot.1.max(pressure);
            }
            return None;
        }
        let step = distance(self.pointer.0, point);
        self.recent.rotate_left(1);
        self.recent[RECENT_STEPS - 1] = step;
        self.travelled += step;
        if self.knots.last() != Some(&self.pointer) {
            self.passed.push(self.pointer);
        }
        self.pointer = (point, pressure);
        self.keep_corner();
        if self.travelled >= self.knot_gap() {
            self.knots.push(self.pointer);
            self.passed.clear();
            self.travelled = 0.0;
        }
        let spans = self.knots.len() - 1;
        let mut step = Step::default();
        // A span's shape depends on the knot after it, so the last one is
        // still a guess and everything before it is settled.
        if spans >= 2 && self.settled < spans - 1 {
            step.settled = trace(&self.knots, self.settled..spans - 1, self.reach);
            self.settled = spans - 1;
        }
        step.tip = self.tip();
        Some(step)
    }

    pub fn finish(&mut self) -> Vec<(f64, f64)> {
        positions(self.finish_pressed())
    }

    pub fn finish_pressed(&mut self) -> Vec<Pressed> {
        if self.knots.last() != Some(&self.pointer) {
            self.knots.push(self.pointer);
        }
        let spans = self.knots.len() - 1;
        let rest = trace(&self.knots, self.settled..spans, self.reach);
        self.settled = spans;
        rest
    }

    /// A fast stroke that doubles back may have left the point it turned at between two knots,
    /// and a curve through those alone cuts the corner off. The passed position farthest from the
    /// way straight across becomes a knot when the pointer turned sharply there.
    fn keep_corner(&mut self) {
        let from = self.knots[self.knots.len() - 1].0;
        let to = self.pointer.0;
        let corner = self
            .passed
            .iter()
            .enumerate()
            .filter(|(_, (at, _))| turns_sharply(from, *at, to))
            .map(|(index, (at, _))| (index, distance(from, *at) + distance(*at, to)))
            .max_by(|one, other| one.1.total_cmp(&other.1));
        let Some((index, _)) = corner else {
            return;
        };
        self.knots.push(self.passed[index]);
        self.passed.drain(..=index);
        let mut last = self.knots[self.knots.len() - 1].0;
        self.travelled = 0.0;
        for (at, _) in self.passed.iter().chain([&self.pointer]) {
            self.travelled += distance(last, *at);
            last = *at;
        }
    }

    /// Distance threshold to place a new knot: KNOT_SHARE of the max recent step, because uneven
    /// event reporting makes the peak recent step the true speed signal.
    fn knot_gap(&self) -> f64 {
        KNOT_SHARE * self.recent.iter().copied().fold(0.0, f64::max)
    }

    fn tip(&self) -> Vec<Pressed> {
        // One knot before the first unsettled span is what gives that span its
        // direction, so it comes along; nothing earlier is needed.
        let from = self.settled.saturating_sub(1);
        let mut ahead = self.knots[from..].to_vec();
        if self.knots.last() != Some(&self.pointer) {
            ahead.push(self.pointer);
        }
        trace(&ahead, self.settled - from..ahead.len() - 1, self.reach)
    }
}

fn turns_sharply(from: (f64, f64), at: (f64, f64), to: (f64, f64)) -> bool {
    let (first, then) = ((at.0 - from.0, at.1 - from.1), (to.0 - at.0, to.1 - at.1));
    let long = first.0.hypot(first.1) >= TURN_LEG && then.0.hypot(then.1) >= TURN_LEG;
    let turn = first
        .0
        .mul_add(then.1, -(first.1 * then.0))
        .atan2(first.0.mul_add(then.0, first.1 * then.1));
    long && turn.abs() > SHARP_TURN
}

/// How long one piece of a curve through clicked points is at most — shorter on a short span,
/// which turns faster — and how many pieces one of its spans is ever cut into: enough for a side
/// several times as long as a screen to stay round.
pub const CURVE_PIECE_LENGTH: f64 = 3.0;
const CURVE_MOST_PIECES: usize = 2_048;

/// How finely a span is first walked to learn how long it really is.
const CURVE_SAMPLES: u32 = 48;

/// Flattens an open Catmull-Rom curve through every clicked point (no knot filtering), entering and
/// leaving along the end chords.
pub fn through(points: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let count = points.len();
    if count < 2 {
        return points.to_vec();
    }
    let mut curve = Vec::new();
    for span in 0..count - 1 {
        let (from, to) = (points[span], points[span + 1]);
        let before = span
            .checked_sub(1)
            .map_or_else(|| mirror(from, to), |index| points[index]);
        let after = points
            .get(span + 2)
            .copied()
            .unwrap_or_else(|| mirror(to, from));
        curved([before, from, to, after], &mut curve);
    }
    curve.push(points[count - 1]);
    curve
}

/// The same curve come round to where it began: through every point, with the first point only at
/// its start. Fewer than three points enclose nothing and come back as they are.
pub fn closed(points: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let count = points.len();
    if count < 3 {
        return points.to_vec();
    }
    let mut curve = Vec::new();
    for index in 0..count {
        let around = |ahead: usize| points[(index + ahead) % count];
        curved(
            [around(count - 1), around(0), around(1), around(2)],
            &mut curve,
        );
    }
    curve
}

/// Adds one span of a clicked curve, from its second point up to but not including its third, in
/// as many pieces as it is long.
fn curved([before, from, to, after]: [(f64, f64); 4], into: &mut Vec<(f64, f64)>) {
    let mut length = 0.0;
    let mut last = from;
    for step in 1..=CURVE_SAMPLES {
        let next = at(
            before,
            from,
            to,
            after,
            f64::from(step) / f64::from(CURVE_SAMPLES),
        );
        length += distance(last, next);
        last = next;
    }
    let fine = (length / PIECE).min(f64::from(MOST_PIECES));
    let pieces = (length / CURVE_PIECE_LENGTH).max(fine).ceil() as usize;
    let pieces = pieces.clamp(1, CURVE_MOST_PIECES);
    into.push(from);
    for piece in 1..pieces {
        into.push(at(before, from, to, after, piece as f64 / pieces as f64));
    }
}

fn trace(points: &[Pressed], spans: Range<usize>, radius: f64) -> Vec<Pressed> {
    if spans.is_empty() {
        return Vec::new();
    }
    let mut chain = vec![points[spans.start]];
    for span in spans {
        piece(points, span, radius, &mut chain);
    }
    chain
}

/// One span of the curve through `points`, added to a chain that already ends
/// at the point it starts from. Pressure runs straight from one end to the other, which never
/// swells past either.
fn piece(points: &[Pressed], span: usize, radius: f64, into: &mut Vec<Pressed>) {
    let last = points.len() - 1;
    let (p1, from) = points[span];
    let (p2, to) = points[span + 1];
    // At each end of the path there is no further point to take the curve's
    // direction from, so one is mirrored back through the end: the curve
    // leaves and arrives along its own chord there.
    let p0 = if span == 0 {
        mirror(p1, p2)
    } else {
        points[span - 1].0
    };
    let p3 = if span + 2 <= last {
        points[span + 2].0
    } else {
        mirror(p2, p1)
    };
    let pieces = pieces_across([p0, p1, p2, p3], radius);
    for piece in 1..=pieces {
        let along = f64::from(piece) / f64::from(pieces);
        // Like the position, the pressure at the far end is the one reported there, exactly.
        let pressure = if piece == pieces {
            to
        } else {
            (to - from).mul_add(along, from)
        };
        into.push((at(p0, p1, p2, p3, along), pressure));
    }
}

fn distance(from: (f64, f64), to: (f64, f64)) -> f64 {
    (to.0 - from.0).hypot(to.1 - from.1)
}

fn mirror(end: (f64, f64), inward: (f64, f64)) -> (f64, f64) {
    (end.0.mul_add(2.0, -inward.0), end.1.mul_add(2.0, -inward.1))
}

/// How many straight pieces the span from the second to the third of `points` is laid in by a disc
/// of `radius`. A thin line takes one for every [`PIECE`]. A wide one takes as many as keep its
/// edge within [`BEND`] of the curve's: no chord may cut deeper than that into the disc's own
/// outline, and a span that bends gets more, by how far it strays from its chord and by how far
/// the disc's edge swings round the turn it makes.
fn pieces_across(points: [(f64, f64); 4], radius: f64) -> u32 {
    let [before, from, to, after] = points;
    let chord = distance(from, to);
    let finest = (chord / PIECE).ceil();
    if !finest.is_finite() || finest < 1.0 {
        return 1;
    }
    let longest = (8.0 * BEND * radius).sqrt();
    if longest <= PIECE {
        return (finest as u32).min(MOST_PIECES);
    }
    let (along, down) = ((to.0 - from.0) / chord, (to.1 - from.1) / chord);
    let strays = [0.25, 0.5, 0.75]
        .map(|share| {
            let on = at(before, from, to, after, share);
            (along * (on.1 - from.1) - down * (on.0 - from.0)).abs()
        })
        .into_iter()
        .fold(0.0, f64::max);
    // A span bending evenly turns by this much from one end to the other.
    let turn = 8.0 * strays / chord;
    // It may all be done in a part of the span, which is allowed for twice over.
    let bent = 2.0 * (strays + radius * turn * turn / 8.0);
    let wanted = (chord / longest).max((bent / BEND).sqrt()).ceil();
    (wanted.clamp(1.0, finest) as u32).min(MOST_PIECES)
}

fn at(p0: (f64, f64), p1: (f64, f64), p2: (f64, f64), p3: (f64, f64), along: f64) -> (f64, f64) {
    // The far end is the position itself, exactly, so that one span of the
    // curve ends where the next begins however the arithmetic rounds.
    if along >= 1.0 {
        return p2;
    }
    let t0 = 0.0;
    let t1 = t0 + knot(p0, p1);
    let t2 = t1 + knot(p1, p2);
    let t3 = t2 + knot(p2, p3);
    if t1 - t0 <= f64::EPSILON || t2 - t1 <= f64::EPSILON || t3 - t2 <= f64::EPSILON {
        // Two of the four positions stand on the same point, so there is no
        // curve through them to speak of and the chord is the whole answer.
        return (
            (p2.0 - p1.0).mul_add(along, p1.0),
            (p2.1 - p1.1).mul_add(along, p1.1),
        );
    }
    let t = (t2 - t1).mul_add(along, t1);
    let a1 = between(p0, p1, t0, t1, t);
    let a2 = between(p1, p2, t1, t2, t);
    let a3 = between(p2, p3, t2, t3, t);
    let b1 = between(a1, a2, t0, t2, t);
    let b2 = between(a2, a3, t1, t3, t);
    between(b1, b2, t1, t2, t)
}

fn knot(from: (f64, f64), to: (f64, f64)) -> f64 {
    (to.0 - from.0).hypot(to.1 - from.1).sqrt()
}

fn between(first: (f64, f64), second: (f64, f64), from: f64, to: f64, t: f64) -> (f64, f64) {
    let span = to - from;
    if span <= f64::EPSILON {
        return first;
    }
    let share = (t - from) / span;
    (
        (second.0 - first.0).mul_add(share, first.0),
        (second.1 - first.1).mul_add(share, first.1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sharpest_turn(chain: &[(f64, f64)]) -> f64 {
        let mut most: f64 = 0.0;
        for window in chain.windows(3) {
            let first = (window[1].0 - window[0].0, window[1].1 - window[0].1);
            let then = (window[2].0 - window[1].0, window[2].1 - window[1].1);
            let turn = first
                .0
                .mul_add(then.1, -(first.1 * then.0))
                .atan2(first.0.mul_add(then.0, first.1 * then.1));
            most = most.max(turn.abs().to_degrees());
        }
        most
    }

    fn off_the_line(point: (f64, f64), from: (f64, f64), to: (f64, f64)) -> f64 {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let length = dx.hypot(dy);
        if length <= f64::EPSILON {
            return (point.0 - from.0).hypot(point.1 - from.1);
        }
        ((point.0 - from.0) * dy - (point.1 - from.1) * dx).abs() / length
    }

    fn whole(points: &[(f64, f64)]) -> Vec<(f64, f64)> {
        let mut path = Path::new(points[0]);
        let mut chain = vec![points[0]];
        for point in &points[1..] {
            if let Some(step) = path.extend(*point) {
                chain.extend(step.settled.iter().skip(1).copied());
            }
        }
        chain.extend(path.finish().iter().skip(1).copied());
        chain
    }

    /// Generates pixel-rounded samples along an r=260 arc around (400, 300) at speed px/ms and ms
    /// intervals gaps, matching Paint's quantized pointer input.
    fn reported(speed: f64, gaps: &[f64]) -> Vec<(f64, f64)> {
        let radius = 260.0;
        let around = 2.0 * std::f64::consts::PI * radius * 0.85;
        let mut positions = Vec::new();
        let mut time = 0.0;
        for gap in gaps.iter().cycle() {
            if time * speed >= around {
                break;
            }
            let angle = time * speed / radius;
            let point = (
                radius.mul_add(angle.cos(), 400.0).floor() + 0.5,
                radius.mul_add(angle.sin(), 300.0).floor() + 0.5,
            );
            if positions.last() != Some(&point) {
                positions.push(point);
            }
            time += gap;
        }
        positions
    }

    /// Max turn in degrees over any 8 px window, excluding the first and last 40 px where stroke
    /// start/stop turns naturally occur.
    fn knees(chain: &[(f64, f64)]) -> f64 {
        let mut along = vec![0.0];
        for pair in chain.windows(2) {
            along.push(along[along.len() - 1] + distance(pair[0], pair[1]));
        }
        let length = along[along.len() - 1];
        let heading: Vec<f64> = chain
            .windows(2)
            .map(|pair| (pair[1].1 - pair[0].1).atan2(pair[1].0 - pair[0].0))
            .collect();
        let mut most: f64 = 0.0;
        let mut ahead = 0;
        for start in 0..heading.len() {
            while ahead < heading.len() && along[ahead] - along[start] < 8.0 {
                ahead += 1;
            }
            if ahead >= heading.len() || along[start] < 40.0 || along[ahead] > length - 40.0 {
                continue;
            }
            let mut turn = (heading[ahead] - heading[start]).abs();
            if turn > std::f64::consts::PI {
                turn = 2.0f64.mul_add(std::f64::consts::PI, -turn);
            }
            most = most.max(turn.to_degrees());
        }
        most
    }

    fn laid_at(radius: f64, points: &[(f64, f64)]) -> Vec<(f64, f64)> {
        let mut path = Path::new(points[0]).drawn_at(radius);
        let mut chain = vec![points[0]];
        for point in &points[1..] {
            if let Some(step) = path.extend(*point) {
                chain.extend(step.settled.iter().skip(1).copied());
            }
        }
        chain.extend(path.finish().iter().skip(1).copied());
        chain
    }

    #[test]
    fn a_wide_stroke_is_laid_in_far_fewer_pieces_and_its_edge_stays_where_it_was() {
        let turns = |step: f64, sharp: f64| -> Vec<(f64, f64)> {
            (0..40)
                .map(|index| {
                    let along = f64::from(index) * step;
                    (along, 60.0 * (along * sharp).sin())
                })
                .collect()
        };
        for points in [
            turns(24.0, 0.0),
            turns(24.0, 0.01),
            turns(18.0, 0.04),
            turns(9.0, 0.1),
        ] {
            let finest = laid_at(0.5, &points);
            assert_eq!(
                finest,
                whole(&points),
                "a thin line is laid as it always was"
            );
            for radius in [16.0, 64.0] {
                let wide = laid_at(radius, &points);
                assert!(wide.len() * 2 < finest.len(), "{} pieces", wide.len());
                // What lies on the edge of the one stroke lies on the edge of the other: the
                // same distance from its middle line, to less than shows.
                for pair in finest.windows(2) {
                    let length = distance(pair[0], pair[1]);
                    let across = (
                        -(pair[1].1 - pair[0].1) / length * radius,
                        (pair[1].0 - pair[0].0) / length * radius,
                    );
                    for side in [-1.0, 1.0] {
                        let edge = (
                            across.0.mul_add(side, pair[0].0),
                            across.1.mul_add(side, pair[0].1),
                        );
                        let strays = nearest(&wide, edge) - nearest(&finest, edge);
                        assert!(strays.abs() < 0.5, "{strays} at a radius of {radius}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_fast_stroke_reported_in_bursts_bends_evenly_instead_of_in_knees() {
        // Reproduces SeedDesk busy-pointer event bursts (1ms, 1ms, 20ms gaps) on a circle that
        // turns under 2 degrees over 8 px.
        let positions = reported(5.0, &[1.0, 1.0, 20.0]);
        // Laid through every one of those positions, the long spans come out
        // straight and meet in knees: this is what drew the corners.
        let pressed: Vec<Pressed> = positions.iter().map(|at| (*at, 1.0)).collect();
        let through_every_position = super::positions(trace(&pressed, 0..pressed.len() - 1, 0.0));
        assert!(
            knees(&through_every_position) > 15.0,
            "the stroke this guards against no longer has its corners"
        );
        let knee = knees(&whole(&positions));
        assert!(
            knee < 6.0,
            "the stroke still turns {knee:.1} degrees at once"
        );
        for point in whole(&positions) {
            let off = (distance(point, (400.0, 300.0)) - 260.0).abs();
            assert!(
                off < 5.0,
                "the stroke left the circle by {off:.1} at {point:?}"
            );
        }
    }

    fn knots_of(positions: &[(f64, f64)]) -> Vec<(f64, f64)> {
        let mut path = Path::new(positions[0]);
        for position in &positions[1..] {
            path.extend(*position);
        }
        path.finish();
        super::positions(path.knots)
    }

    #[test]
    fn drawing_slowly_keeps_every_position_as_a_point_of_the_curve() {
        let positions = reported(0.25, &[4.0]);
        assert!(
            positions.len() > 1_000,
            "the slow stroke is too short to say anything"
        );
        assert_eq!(knots_of(&positions), positions);
    }

    #[test]
    fn slowing_down_after_a_fast_sweep_gets_every_position_back_within_a_few_steps() {
        let mut positions = vec![(0.5, 0.5), (80.5, 0.5), (160.5, 0.5), (240.5, 0.5)];
        positions.extend((1..40).map(|step| (240.5 + f64::from(step), 0.5)));
        let knots = knots_of(&positions);
        let is_a_knot = |x: f64| knots.contains(&(x, 0.5));
        assert!(!is_a_knot(241.5), "a burst beside a jump was laid through");
        for step in RECENT_STEPS..40 {
            let x = 240.5 + step as f64;
            assert!(is_a_knot(x), "the creep at {x} was passed over");
        }
    }

    #[test]
    fn the_curve_ends_where_the_pointer_was_let_go_even_between_its_points() {
        let mut path = Path::new((0.5, 0.5));
        let mut drawn = Vec::new();
        for position in [(100.5, 0.5), (200.5, 0.5), (202.5, 0.5)] {
            let step = path.extend(position).expect("the pointer moved");
            assert_eq!(step.tip.last().copied(), Some(position));
            drawn.extend(step.settled);
        }
        let rest = path.finish();
        assert_eq!(rest.last().copied(), Some((202.5, 0.5)));
        drawn.extend(rest);
        assert!(drawn.contains(&(202.5, 0.5)));
    }

    #[test]
    fn the_curve_passes_through_every_position_the_pointer_was_at() {
        let points = [
            (10.5, 10.5),
            (40.5, 30.5),
            (70.5, 10.5),
            (100.5, 60.5),
            (60.5, 90.5),
        ];
        let chain = whole(&points);
        for point in points {
            let nearest = chain
                .iter()
                .map(|drawn| (drawn.0 - point.0).hypot(drawn.1 - point.1))
                .fold(f64::MAX, f64::min);
            assert!(nearest < 1.0e-6, "{point:?} is not on the curve: {nearest}");
        }
        let mut previous = 0;
        for point in points {
            let index = chain
                .iter()
                .position(|drawn| {
                    (drawn.0 - point.0).abs() < 1.0e-6 && (drawn.1 - point.1).abs() < 1.0e-6
                })
                .expect("the position is on the curve");
            assert!(index >= previous, "{point:?} came out of order");
            previous = index;
        }
    }

    #[test]
    fn a_turn_is_rounded_rather_than_cornered() {
        let points = [(10.0, 10.0), (60.0, 10.0), (60.0, 60.0)];
        assert!(
            sharpest_turn(&points) > 89.0,
            "the positions themselves do not turn"
        );
        let chain = whole(&points);
        let turn = sharpest_turn(&chain);
        assert!(turn < 10.0, "the curve still turns {turn} degrees at once");
        for point in &chain {
            assert!(
                point.0 >= 5.0 && point.0 <= 65.0 && point.1 >= 5.0 && point.1 <= 65.0,
                "the curve left the turn at {point:?}"
            );
        }
    }

    #[test]
    fn a_curve_through_clicked_points_runs_from_the_first_to_the_last_without_corners() {
        let points = [
            (10.0, 10.0),
            (30.0, 40.0),
            (10.0, 70.0),
            (30.0, 100.0),
            (10.0, 130.0),
        ];
        let chain = through(&points);
        assert_eq!(chain.first().copied(), Some(points[0]));
        assert_eq!(chain.last().copied(), Some(points[4]), "it is left open");
        for point in points {
            assert!(chain.contains(&point), "it misses {point:?}");
        }
        let turn = sharpest_turn(&chain);
        assert!(turn < 15.0, "the curve still turns {turn} degrees at once");
        assert_eq!(through(&points[..1]), vec![points[0]]);
        assert!(through(&[]).is_empty());
    }

    #[test]
    fn a_fast_stroke_follows_the_arc_it_was_drawn_along_more_closely_than_chords_do() {
        let centre = (50.0, 50.0);
        let radius = 40.0;
        let points: Vec<(f64, f64)> = (0..5)
            .map(|step| {
                let angle = f64::from(step) * std::f64::consts::FRAC_PI_8;
                (
                    centre.0 + radius * angle.cos(),
                    centre.1 + radius * angle.sin(),
                )
            })
            .collect();
        let off_the_arc = |chain: &[(f64, f64)]| {
            chain
                .iter()
                .map(|point| ((point.0 - centre.0).hypot(point.1 - centre.1) - radius).abs())
                .fold(0.0, f64::max)
        };
        let mut chords = Vec::new();
        for pair in points.windows(2) {
            for step in 0..=20 {
                let along = f64::from(step) / 20.0;
                chords.push((
                    (pair[1].0 - pair[0].0).mul_add(along, pair[0].0),
                    (pair[1].1 - pair[0].1).mul_add(along, pair[0].1),
                ));
            }
        }
        let curve = off_the_arc(&whole(&points));
        let straight = off_the_arc(&chords);
        assert!(
            curve < straight / 1.5,
            "the curve is {curve} off the arc against the chords' {straight}"
        );
        assert!(sharpest_turn(&whole(&points)) < sharpest_turn(&points) / 4.0);
    }

    #[test]
    fn a_slow_stroke_comes_out_where_it_always_did() {
        let points: Vec<(f64, f64)> = (0..40)
            .map(|step| {
                let along = f64::from(step);
                (10.5 + along, 10.5 + along * along / 200.0)
            })
            .collect();
        let chain = whole(&points);
        for point in &chain {
            let nearest = points
                .windows(2)
                .map(|pair| off_the_line(*point, pair[0], pair[1]))
                .fold(f64::MAX, f64::min);
            assert!(nearest < 0.25, "the slow stroke moved by {nearest}");
        }
    }

    #[test]
    fn an_uneven_run_of_positions_never_loops_back_on_itself() {
        // Short steps followed by a long jump trigger overshoot loops in uniform splines; monotonic
        // x proves centripetal spacing avoids looping.
        let points = [
            (10.0, 50.0),
            (12.0, 50.0),
            (14.0, 50.0),
            (120.0, 52.0),
            (124.0, 52.0),
            (240.0, 40.0),
        ];
        let chain = whole(&points);
        for pair in chain.windows(2) {
            assert!(
                pair[1].0 >= pair[0].0 - 1.0e-9,
                "the curve turned back at {pair:?}"
            );
        }
    }

    fn nearest(chain: &[(f64, f64)], point: (f64, f64)) -> f64 {
        chain
            .windows(2)
            .map(|pair| crate::geom::distance_to_segment(point, pair[0], pair[1]))
            .fold(f64::MAX, f64::min)
    }

    #[test]
    fn a_fast_stroke_that_doubles_back_keeps_the_point_it_turned_at() {
        // The pointer is reported once just at the point, between two long jumps, as a "V" or a
        // "Z" written quickly is.
        for (before, corner, after) in [
            ((100.0, 92.0), (102.0, 100.0), (104.0, 92.0)),
            ((92.0, 100.0), (100.0, 100.0), (93.0, 106.0)),
        ] {
            let way = |from: (f64, f64), to: (f64, f64), by: f64| {
                let long = distance(from, to);
                (
                    from.0 + (from.0 - to.0) / long * by,
                    from.1 + (from.1 - to.1) / long * by,
                )
            };
            let points = [
                way(before, corner, 80.0),
                way(before, corner, 40.0),
                before,
                corner,
                after,
                way(after, corner, 40.0),
                way(after, corner, 80.0),
            ];
            let off = nearest(&whole(&points), corner);
            assert!(off < 0.5, "the corner was cut off by {off}");
        }
    }

    #[test]
    fn a_jitter_of_a_pixel_or_two_is_no_corner() {
        let mut positions = vec![(0.5, 0.5), (60.5, 0.5), (120.5, 0.5), (180.5, 0.5)];
        positions.extend([(181.5, 1.5), (182.5, 0.5), (242.5, 0.5), (302.5, 0.5)]);
        let knots = knots_of(&positions);
        assert!(!knots.contains(&(181.5, 1.5)), "{knots:?}");
    }

    #[test]
    fn pressure_runs_evenly_between_the_positions_it_was_reported_at() {
        let mut path = Path::pressed((0.0, 0.0), 0.2);
        let mut chain = Vec::new();
        for (x, pressure) in [(20.0, 0.6), (40.0, 1.0), (60.0, 0.1)] {
            let step = path.extend_pressed((x, 0.0), pressure).expect("it moved");
            assert_eq!(step.tip.last(), Some(&((x, 0.0), pressure)));
            chain.extend(step.settled);
        }
        assert!(path.extend_pressed((60.0, 0.0), 0.3).is_none());
        chain.extend(path.finish_pressed());
        assert_eq!(chain.last(), Some(&((60.0, 0.0), 0.3)), "the most it was");
        for pair in chain.windows(2) {
            assert!((pair[1].1 - pair[0].1).abs() < 0.05, "{pair:?}");
        }
        assert!(chain
            .iter()
            .all(|(_, pressure)| (0.2..=1.0).contains(pressure)));
    }

    #[test]
    fn a_closed_curve_neither_loops_nor_strays_between_points_unevenly_far_apart() {
        // Two points close together with long sides at either end, where an evenly paced spline
        // overshoots the short side and folds back over itself.
        let points = [
            (100.0, 100.0),
            (106.0, 100.0),
            (400.0, 120.0),
            (90.0, 400.0),
        ];
        let curve = closed(&points);
        let first = curve.iter().position(|at| *at == points[0]).unwrap();
        let second = curve.iter().position(|at| *at == points[1]).unwrap();
        for at in &curve[first..second] {
            let off = crate::geom::distance_to_segment(*at, points[0], points[1]);
            assert!(off < 3.0, "it strays {off} from a side 6 long");
        }
        let crossing = |a: (f64, f64), b: (f64, f64), c: (f64, f64), d: (f64, f64)| {
            let side = |p: (f64, f64), q: (f64, f64), r: (f64, f64)| {
                (q.0 - p.0) * (r.1 - p.1) - (q.1 - p.1) * (r.0 - p.0)
            };
            side(a, b, c) * side(a, b, d) < 0.0 && side(c, d, a) * side(c, d, b) < 0.0
        };
        let sides: Vec<_> = (0..curve.len())
            .map(|index| (curve[index], curve[(index + 1) % curve.len()]))
            .collect();
        for (index, one) in sides.iter().enumerate() {
            for other in &sides[index + 1..] {
                assert!(
                    !crossing(one.0, one.1, other.0, other.1),
                    "it crosses itself at {one:?}"
                );
            }
        }
    }

    #[test]
    fn closing_a_curve_changes_only_the_sides_next_to_where_it_closes() {
        let points = [
            (10.0, 10.0),
            (200.0, 30.0),
            (240.0, 200.0),
            (120.0, 260.0),
            (20.0, 180.0),
        ];
        let (open, shut) = (through(&points), closed(&points));
        let between = |chain: &[(f64, f64)], from: usize, to: usize| {
            let at = |point| chain.iter().position(|at| *at == points[point]).unwrap();
            chain[at(from)..at(to)].to_vec()
        };
        assert_eq!(between(&open, 1, 3), between(&shut, 1, 3));
    }

    #[test]
    fn a_huge_side_is_cut_as_finely_as_a_small_one() {
        let far = [
            (0.0, 0.0),
            (3_000.0, 200.0),
            (2_800.0, 2_500.0),
            (100.0, 2_400.0),
        ];
        for curve in [closed(&far), through(&far)] {
            for pair in curve.windows(2) {
                let long = distance(pair[0], pair[1]);
                assert!(long <= CURVE_PIECE_LENGTH * 1.5, "a piece {long} long");
            }
        }
        let edge = [(0.0, 0.0), (1.0e9, 0.0), (1.0e9, 1.0e9)];
        assert!(closed(&edge).len() <= 3 * CURVE_MOST_PIECES, "and no finer");
    }

    #[test]
    fn every_step_reaches_the_pointer_and_settles_what_it_can() {
        let mut path = Path::new((10.0, 10.0));
        assert_eq!(path.finish(), Vec::new(), "a press alone has no curve");

        let mut path = Path::new((10.0, 10.0));
        let first = path.extend((20.0, 10.0)).expect("the pointer moved");
        assert!(first.settled.is_empty(), "one span is still a guess");
        assert_eq!(
            first.tip.last().copied(),
            Some((20.0, 10.0)),
            "the stroke has to reach the pointer"
        );
        let second = path.extend((30.0, 20.0)).expect("and moved again");
        assert_eq!(
            second.settled.first().copied(),
            Some((10.0, 10.0)),
            "the settled part carries on from the press"
        );
        assert_eq!(second.settled.last().copied(), Some((20.0, 10.0)));
        assert_eq!(second.tip.last().copied(), Some((30.0, 20.0)));
        assert!(path.extend((30.0, 20.0)).is_none());
        let rest = path.finish();
        assert_eq!(rest.first().copied(), Some((20.0, 10.0)));
        assert_eq!(rest.last().copied(), Some((30.0, 20.0)));
        assert!(path.finish().is_empty(), "and nothing is settled twice");
    }

    #[test]
    fn a_pointer_that_jumped_is_still_drawn_as_a_bounded_run_of_pieces() {
        let mut path = Path::new((0.0, 0.0));
        let step = path.extend((4_000.0, 4_000.0)).expect("a long jump");
        assert!(
            step.tip.len() <= MOST_PIECES as usize + 1,
            "{} pieces for one jump",
            step.tip.len()
        );
        assert_eq!(step.tip.last().copied(), Some((4_000.0, 4_000.0)));
        let mut path = Path::new((0.0, 0.0));
        let step = path.extend((0.25, 0.0)).expect("a very small move");
        assert_eq!(step.tip, vec![(0.0, 0.0), (0.25, 0.0)]);
    }
}
