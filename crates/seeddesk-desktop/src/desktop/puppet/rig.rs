//! Three planar chains. Feet move in stage coordinates. A stride commits
//! both landings, so a reversal can turn the gaze immediately without
//! pulling the supporting foot or changing a swing's destination.

use super::{Bend, Chain, Puppet};
use std::ops::{Add, Mul, Sub};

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
        self.0.hypot(self.1)
    }

    pub(super) fn normal(self) -> Self {
        Self(-self.1, self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Limb {
    pub root: V,
    pub joint: V,
    pub tip: V,
}

fn radius(spec: Chain, degrees: u8) -> f32 {
    let [a, b] = spec.links.map(f32::from);
    (a * a + b * b + 2. * a * b * f32::from(degrees).to_radians().cos()).sqrt()
}

pub(super) fn solve(spec: Chain, root: V, target: V) -> Limb {
    let delta = target - root;
    let distance = delta.length();
    let direction = if distance > 0. {
        delta * distance.recip()
    } else {
        V(0., -1.)
    };
    let [near, far] = spec.flexion;
    // Intersect the two link circles only after projecting onto the
    // allowed annulus. Neither a folded singularity nor a pole flip is
    // possible, even at the root or at full extension.
    let d = distance.clamp(radius(spec, far), radius(spec, near));
    let [a, b] = spec.links.map(f32::from);
    let along = (d * d + a * a - b * b) / (2. * d);
    let offset = (a * a - along * along).max(0.).sqrt();
    let side = match spec.bend {
        Bend::Left => -1.,
        Bend::Right => 1.,
    };
    Limb {
        root,
        joint: root + direction * along + direction.normal() * (side * offset),
        tip: if distance == d {
            target
        } else {
            root + direction * d
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pose {
    pub hip: V,
    pub legs: [Limb; 2],
    pub toes: [f32; 2],
    pub arm: Limb,
    pub facing: f32,
    pub pitch: f32,
    pub tilt: f32,
}

#[derive(Clone, Copy)]
struct Stride {
    start: u64,
    travel: f32,
    first: usize,
}

pub(super) struct Rig {
    centre: f32,
    stance: f32,
    stride: Option<Stride>,
    last: u64,
    moving: bool,
    facing: f32,
    extension: V,
    pitch: f32,
    tilt: f32,
}

fn ease(t: f32) -> f32 {
    t * t * (3. - 2. * t)
}

// Snap the tail at a subpixel tolerance. An idle pose has no time input.
fn follow(value: &mut f32, goal: f32, dt: f32, tolerance: f32) -> bool {
    *value += (goal - *value) * (1. - (-dt).exp());
    if (*value - goal).abs() <= tolerance {
        *value = goal;
        false
    } else {
        true
    }
}

impl Rig {
    pub(super) fn new() -> Self {
        Self {
            centre: -88.,
            stance: 1.,
            stride: None,
            last: 0,
            moving: false,
            facing: 1.,
            extension: V(49., -103.),
            pitch: 0.,
            tilt: 0.,
        }
    }

    pub(super) fn active(&self) -> bool {
        self.moving
    }

    /// Coordinates are relative to the middle of the ground line.
    /// Finish elapsed strides analytically, independent of frame count.
    fn feet(&mut self, now: u64, spec: &Puppet, goal: f32) -> ([V; 2], [f32; 2], f32) {
        let period = u64::from(spec.step_ms) * 2000;
        let distance = f32::from(spec.stride);
        let mut start = now;
        if let Some(step) = self.stride {
            if now.saturating_sub(step.start) >= period {
                self.centre += step.travel;
                self.stance = step.travel.signum();
                self.stride = None;
                start = step.start + period;
                let delta = goal - self.centre;
                let whole = (delta.abs() / distance).floor() as u64;
                let count = whole.min((now - start) / period);
                self.centre += delta.signum() * distance * count as f32;
                if count > 0 || (delta.abs() > 8. && now - start >= period) {
                    self.stance = delta.signum();
                }
                start += count * period;
                if now - start >= period {
                    self.centre = goal;
                }
            }
        }
        let delta = goal - self.centre;
        if self.stride.is_none() && delta.abs() > 8. {
            self.stride = Some(Stride {
                start,
                travel: delta.clamp(-distance, distance),
                first: usize::from(delta > 0.),
            });
        }
        let mut feet = [V(self.centre - 14., 0.), V(self.centre + 14., 0.)];
        let mut toes = [self.stance; 2];
        let Some(step) = self.stride else {
            return (feet, toes, 0.);
        };
        let phase = 2. * (now.saturating_sub(step.start) as f32 / period as f32).min(1.);
        let foot = if phase < 1. {
            step.first
        } else {
            feet[step.first].0 += step.travel;
            toes[step.first] = step.travel.signum();
            1 - step.first
        };
        let t = phase.fract();
        let lift = 16. * t * t * (1. - t) * (1. - t);
        feet[foot].0 += step.travel * ease(t);
        feet[foot].1 = -f32::from(spec.lift) * lift;
        // Only a lifted toe can turn. The support foot keeps its full print.
        toes[foot] += (step.travel.signum() - self.stance) * ease(t);
        (feet, toes, lift)
    }

    pub(super) fn advance(&mut self, now: u64, spec: &Puppet, target: V, limit: f32) -> Pose {
        // A wake after a long idle starts a new approach at this instant.
        let dt = if self.moving {
            now.saturating_sub(self.last) as f32 / (1000. * f32::from(spec.response_ms))
        } else {
            0.
        };
        self.last = now;
        let reach = radius(spec.reach, spec.reach.flexion[0]);
        let stand_off = 94. + reach * 0.74;
        let stay = (target.0 - self.centre).clamp(-stand_off, stand_off);
        let goal = (target.0 - stay).clamp(-limit, limit);
        let (feet, toes, lift) = self.feet(now, spec, goal);
        let middle = (feet[0].0 + feet[1].0) * 0.5;
        // Stay close to the support side in flight. The worst span is
        // 14 + 76/2 + 4 horizontally at 0.84 of the leg radius vertically.
        let span = radius(spec.leg, spec.leg.flexion[0]);
        let dx = target.0 - middle;
        let mut moving = self.stride.is_some();
        moving |= follow(
            &mut self.tilt,
            (dx / stand_off).clamp(-1., 1.) * 0.055,
            dt * 0.67,
            0.0004,
        );
        let hip = V(middle + self.tilt * 68., -span * 0.84 + 5. * lift);
        let legs = feet.map(|tip| solve(spec.leg, hip, tip));
        let side = if dx.abs() < 30. {
            self.facing.signum()
        } else {
            dx.signum()
        };
        moving |= follow(&mut self.facing, side, dt * 1.65, 0.0005);
        let root = hip + V(43. * self.facing, -32.);
        let intended = target - root;
        let offset = (intended.0 - 67. * self.facing).clamp(-reach, reach);
        let rise = intended.1.clamp(-reach, -reach * 0.31);
        moving |= follow(&mut self.extension.0, offset, dt, 0.045);
        moving |= follow(&mut self.extension.1, rise, dt, 0.045);
        let arm = solve(spec.reach, root, root + self.extension);
        let aim = target - arm.tip;
        let pitch = aim.1.atan2(aim.0.abs().max(24.)).clamp(-0.72, 0.98);
        moving |= follow(&mut self.pitch, pitch, dt * 2., 0.0005);
        self.moving = moving;
        Pose {
            hip,
            legs,
            toes,
            arm,
            facing: self.facing,
            pitch: self.pitch,
            tilt: self.tilt,
        }
    }
}
