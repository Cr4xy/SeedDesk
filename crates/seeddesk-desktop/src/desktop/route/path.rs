//! Measure arc distances along chords of the rounded path, never the control polygon.

use super::{Rect, Route};
use std::ops::{Add, Mul, Sub};

pub(super) const LIMIT: usize = 24;
const KNOTS: usize = 512;
const CLEARANCE: f32 = 34.;
const MARGIN: f32 = 56.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct V(pub f32, pub f32);

impl Add for V {
    type Output = Self;
    fn add(self, b: Self) -> Self {
        Self(self.0 + b.0, self.1 + b.1)
    }
}

impl Sub for V {
    type Output = Self;
    fn sub(self, b: Self) -> Self {
        Self(self.0 - b.0, self.1 - b.1)
    }
}

impl Mul<f32> for V {
    type Output = Self;
    fn mul(self, k: f32) -> Self {
        Self(self.0 * k, self.1 * k)
    }
}

impl V {
    pub(super) fn length(self) -> f32 {
        self.dot(self).sqrt()
    }

    pub(super) fn dot(self, v: Self) -> f32 {
        self.0 * v.0 + self.1 * v.1
    }

    pub(super) fn normal(self) -> Self {
        Self(-self.1, self.0)
    }

    pub(super) fn unit(self) -> Self {
        self * self.length().max(0.001).recip()
    }

    fn toward(self, b: Self, t: f32) -> Self {
        self + (b - self) * t
    }
}

/// First intersection with the closed rectangle inflated on every side.
/// The inflation covers the body at *any* angle and the short coupling.
fn hit(a: V, b: V, r: Rect, pad: f32) -> Option<f32> {
    let mut start = 0_f32;
    let mut end = 1_f32;
    for (p, q, low, high) in [(a.0, b.0, r.x, r.right()), (a.1, b.1, r.y, r.bottom())] {
        let lo = low as f32 - pad;
        let hi = high as f32 + pad;
        if p.max(q) < lo || p.min(q) > hi {
            return None;
        }
        if p != q {
            let x = (lo - p) / (q - p);
            let y = (hi - p) / (q - p);
            start = start.max(x.min(y));
            end = end.min(x.max(y));
        }
    }
    (start <= end).then_some(start)
}

/// A forward journey. Treat windows as expanded boxes, connect mutually
/// visible corners and take the shortest chain to the approach. Bound the
/// graph at 98 vertices. There is no search on stationary geometry.
fn visible_path(a: V, b: V, height: f32, walls: &[Rect]) -> Option<Vec<V>> {
    let mut nodes = vec![a, b];
    for r in walls {
        for x in [r.x as f32 - MARGIN, r.right() as f32 + MARGIN] {
            for y in [r.y as f32 - MARGIN, r.bottom() as f32 + MARGIN] {
                if x >= a.0 && x <= b.0 && y >= 48. && y <= height - 76. {
                    nodes.push(V(x, y));
                }
            }
        }
    }
    let mut previous = vec![0; nodes.len()];
    let mut cost = vec![f32::INFINITY; nodes.len()];
    let mut seen = vec![false; nodes.len()];
    cost[0] = 0.;
    loop {
        let i = (0..nodes.len())
            .filter(|&i| !seen[i] && cost[i].is_finite())
            .min_by(|&i, &j| cost[i].total_cmp(&cost[j]))?;
        if i == 1 {
            let mut path = vec![b];
            let mut at = i;
            while at != 0 {
                at = previous[at];
                path.push(nodes[at]);
            }
            path.reverse();
            return Some(path);
        }
        seen[i] = true;
        let p = nodes[i];
        for (j, &q) in nodes.iter().enumerate() {
            if seen[j] || q.0 < p.0 {
                continue;
            }
            let next = cost[i] + (q - p).length();
            if next < cost[j] && !walls.iter().any(|&r| hit(p, q, r, MARGIN - 0.5).is_some()) {
                cost[j] = next;
                previous[j] = i;
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Track(Vec<(f32, V)>);

impl Track {
    fn push(&mut self, point: V) {
        let (s, at) = *self.0.last().unwrap();
        let length = (point - at).length();
        if length > 0.001 {
            self.0.push((s + length, point));
        }
    }

    pub(super) fn length(&self) -> f32 {
        self.0.last().unwrap().0
    }

    pub(super) fn at(&self, s: f32) -> V {
        let i = self
            .0
            .partition_point(|&(d, _)| d < s)
            .clamp(1, self.0.len() - 1);
        let (d, a) = self.0[i - 1];
        let (e, b) = self.0[i];
        a.toward(b, ((s - d) / (e - d)).clamp(0., 1.))
    }

    pub(super) fn tangent(&self, s: f32) -> V {
        (self.at(s + 8.) - self.at(s - 8.)).unit()
    }

    pub(super) fn obstruction(&self, tail: f32, walls: &[Rect]) -> Option<f32> {
        for pair in self.0.windows(2) {
            let [(lo, a), (hi, b)] = [pair[0], pair[1]];
            if hi < tail {
                continue;
            }
            let start = tail.max(lo);
            let from = a.toward(b, (start - lo) / (hi - lo));
            if let Some(t) = walls
                .iter()
                .filter_map(|&r| hit(from, b, r, CLEARANCE))
                .min_by(f32::total_cmp)
            {
                return Some(start + (hi - start) * t);
            }
        }
        None
    }

    fn branch(&self, s: f32, height: f32, walls: &[Rect]) -> Option<Self> {
        let here = self.at(s);
        let end = self.at(self.length());
        // A fixed lead before the first curve keeps the nose on its
        // tangent. The station has its own straight approach.
        let lead = here + self.tangent(s) * 68.;
        let approach = end - V(76., 0.);
        let path = visible_path(lead, approach, height, walls)?;
        let mut way = vec![here];
        way.extend(path);
        way.push(end);
        let cut = self.0.partition_point(|&(d, _)| d < s);
        let mut next = Self(self.0[..cut].to_vec());
        next.push(here);
        for p in way.windows(3) {
            let (a, b, c) = (p[0], p[1], p[2]);
            let enter = (a - b).unit();
            let exit = (c - b).unit();
            let trim = 76_f32.min(0.47 * (a - b).length().min((b - c).length()));
            // Reject hairpins and corners too tight for a rigid body.
            if enter.dot(exit) > 0.01 || trim < 18. && enter.dot(exit) > -0.75 {
                return None;
            }
            if enter.dot(exit) < -0.9999 {
                continue;
            }
            let from = b + enter * trim;
            let to = b + exit * trim;
            next.push(from);
            for j in 1..=16 {
                let t = j as f32 / 16.;
                next.push(from.toward(b, t).toward(b.toward(to, t), t));
            }
            if next.0.len() >= KNOTS {
                return None;
            }
        }
        next.push(end);
        // Smoothing may have cut across the inside of a window corner.
        // Test every swept segment, including the joins, before switching.
        (next.length() <= 8192.
            && next
                .0
                .iter()
                .all(|&(_, p)| p.1 >= 40. && p.1 <= height - 64.)
            && next.obstruction(s, walls).is_none())
        .then_some(next)
    }
}

pub(super) struct Trip {
    pub track: Track,
    pub head: f32,
    pub speed: f32,
    pub stop: Option<f32>,
    height: f32,
    sample: u64,
    walls: Vec<Rect>,
    replan: Option<u64>,
}

impl Trip {
    pub fn new(width: f32, height: f32, now: u64, spec: &Route) -> Self {
        let y = (height * f32::from(spec.level) / 100.).min(height - 84.);
        let track = Track(vec![(0., V(0., y)), (width - 114., V(width - 114., y))]);
        Self {
            track,
            head: 56. + spec.cars.len() as f32 * f32::from(spec.spacing),
            speed: spec.speed.into(),
            stop: None,
            height,
            sample: now,
            walls: Vec::new(),
            replan: None,
        }
    }

    /// Returns whether the cached track drawing must be renewed.
    pub fn advance(&mut self, walls: Vec<Rect>, now: u64, spec: &Route) -> bool {
        // A release after a long hold cannot spend time accumulated
        // behind the obstruction on the now-clear path.
        let mut start = if self.active() { self.sample } else { now };
        self.sample = now;
        let cruise = f32::from(spec.speed);
        let tail = self.head - spec.cars.len() as f32 * f32::from(spec.spacing);
        if walls != self.walls {
            self.walls = walls;
            self.stop = self
                .track
                .obstruction(tail, &self.walls)
                .map(|s| (s - 3.).max(self.head));
            // Only schedule replan if obstruction leaves >40px ahead; otherwise hold in place until
            // uncovered.
            self.replan = self
                .stop
                .filter(|&s| s > self.head + 40.)
                .map(|_| now.saturating_add(470_000));
        }
        let mut switched = false;
        if let Some(at) = self.replan.filter(|&at| now >= at) {
            // The switch may fall between frames. Brake as far as the
            // deadline on the old line, then branch from that position.
            self.integrate(at.saturating_sub(start), cruise);
            start = at;
            self.replan = None;
            if let Some(next) = self.track.branch(self.head, self.height, &self.walls) {
                self.track = next;
                self.stop = None;
                switched = true;
            }
        }
        self.integrate(now.saturating_sub(start), cruise);
        switched
    }

    fn integrate(&mut self, micros: u64, cruise: f32) {
        let dt = micros as f32 * 1e-6;
        let end = self.stop.unwrap_or(self.track.length());
        let left = end - self.head;
        let acceleration = cruise / 1.15;
        let braking = cruise / 1.1;
        let target = if self.stop.is_some() {
            0.
        } else {
            cruise.min((2. * braking * left).sqrt())
        };
        let rate = if target < self.speed {
            braking
        } else {
            acceleration
        };
        let ramp = ((target - self.speed).abs() / rate).min(dt);
        let next = self.speed + (target - self.speed).clamp(-rate * dt, rate * dt);
        // A long frame may include cruising or waiting after the ramp.
        let travel = (self.speed + next) * 0.5 * ramp + next * (dt - ramp);
        self.head = (self.head + travel).min(end);
        self.speed = if self.head >= end { 0. } else { next };
    }

    pub fn active(&self) -> bool {
        self.replan.is_some()
            || self.speed > 0.
            || self.stop.is_none() && self.head < self.track.length()
    }
}
