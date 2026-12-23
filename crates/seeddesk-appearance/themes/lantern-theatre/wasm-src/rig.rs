//! Articulated two-link planar kinematics for Lantern Theatre's paper-cut heron.
//!
//! Feet move in stage coordinates (`origin` at the centre of the waterline).
//! A stride commits both landings, so a reversal turns the gaze and neck
//! immediately without sliding the planted support foot or changing the swing
//! foot's landing.

use core::ops::{Add, Mul, Sub};

use seeddesk_theme_kit::math::{atan2, clamp, exp, floor, length2, sin_cos, sqrt, PI};

/// 2D point or displacement in stage units (1280x720 design coordinates).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct V(pub f32, pub f32);

impl Add for V {
    type Output = Self;

    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self(self.0 + rhs.0, self.1 + rhs.1)
    }
}

impl Sub for V {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self(self.0 - rhs.0, self.1 - rhs.1)
    }
}

impl Mul<f32> for V {
    type Output = Self;

    #[inline]
    fn mul(self, k: f32) -> Self {
        Self(self.0 * k, self.1 * k)
    }
}

impl V {
    #[inline]
    pub fn length(self) -> f32 {
        length2([self.0, self.1])
    }

    #[inline]
    pub const fn normal(self) -> Self {
        Self(-self.1, self.0)
    }

    #[inline]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        Self(
            self.0 + (other.0 - self.0) * t,
            self.1 + (other.1 - self.1) * t,
        )
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.0.is_finite() && self.1.is_finite()
    }
}

/// Which side of the root-to-tip chord a two-link chain bends toward in screen space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bend {
    Left,
    Right,
}

/// Two-link planar chain specification.
#[derive(Clone, Copy, Debug)]
pub struct Chain {
    pub links: [f32; 2],
    /// Minimum (straightest) and maximum (most folded) joint flexion in degrees.
    pub flexion_deg: [f32; 2],
    pub bend: Bend,
}

/// Solved two-link limb in stage coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Limb {
    pub root: V,
    pub joint: V,
    pub tip: V,
}

/// Lantern Theatre heron kinematic proportions (matching the theme's original stage).
pub const REACH_CHAIN: Chain = Chain {
    links: [79.0, 93.0],
    flexion_deg: [10.0, 142.0],
    bend: Bend::Left,
};

pub const LEG_CHAIN: Chain = Chain {
    links: [69.0, 82.0],
    flexion_deg: [8.0, 141.0],
    bend: Bend::Right,
};

pub const STRIDE: f32 = 72.0;
pub const LIFT: f32 = 24.0;
pub const STEP_MS: f32 = 490.0;
pub const RESPONSE_MS: f32 = 145.0;

/// Serene resting gaze target across the sunset lake when no pointer is active or withheld.
pub const NEUTRAL_TARGET: V = V(66.0, -275.0);

/// Upper bound for any single integration step so extreme jumps never overflow.
const MAX_STEP_MS: f32 = 60_000.0;

#[inline]
fn chain_radius(spec: Chain, degrees: f32) -> f32 {
    let [a, b] = spec.links;
    let (_, cos_deg) = sin_cos(degrees * (PI / 180.0));
    sqrt((a * a + b * b + 2.0 * a * b * cos_deg).max(0.0))
}

/// Solves a two-link planar chain by projecting `target` onto the chain's allowed annulus.
/// Never produces a folded singularity, pole flip, or NaN even when `target == root`.
pub fn solve(spec: Chain, root: V, target: V) -> Limb {
    let delta = target - root;
    let distance = delta.length();
    let direction = if distance > 1.0e-5 {
        delta * (1.0 / distance)
    } else {
        V(0.0, -1.0)
    };
    let [near, far] = spec.flexion_deg;
    let min_r = chain_radius(spec, far);
    let max_r = chain_radius(spec, near);
    let d = clamp(distance, min_r, max_r);
    let [a, b] = spec.links;
    let along = (d * d + a * a - b * b) / (2.0 * d).max(1.0e-5);
    let offset = sqrt((a * a - along * along).max(0.0));
    let side = match spec.bend {
        Bend::Left => -1.0,
        Bend::Right => 1.0,
    };
    Limb {
        root,
        joint: root + direction * along + direction.normal() * (side * offset),
        tip: if (distance - d).abs() <= 1.0e-5 {
            target
        } else {
            root + direction * d
        },
    }
}

/// Complete articulated pose of the heron for one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pose {
    pub hip: V,
    pub legs: [Limb; 2],
    pub toes: [f32; 2],
    pub arm: Limb,
    pub facing: f32,
    pub pitch: f32,
    pub tilt: f32,
}

#[derive(Clone, Copy, Debug)]
struct Stride {
    elapsed_ms: f32,
    travel: f32,
    first: usize,
}

/// Stateful kinematic rig for one display's paper stage.
#[derive(Clone, Copy, Debug)]
pub struct Rig {
    centre: f32,
    stance: f32,
    stride: Option<Stride>,
    moving: bool,
    facing: f32,
    extension: V,
    pitch: f32,
    tilt: f32,
    pose: Pose,
}

#[inline]
fn ease(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn sign_dir(value: f32) -> f32 {
    if value < 0.0 {
        -1.0
    } else {
        1.0
    }
}

/// Exponentially eases `value` toward `goal`, snapping within `tolerance` so an idle pose
/// reaches exact rest and burns zero wakeups. When `dt <= 0.0`, leaves `value` unchanged
/// while still reporting whether it remains unsettled.
fn follow(value: &mut f32, goal: f32, dt: f32, tolerance: f32) -> bool {
    if dt > 0.0 {
        *value += (goal - *value) * (1.0 - exp(-dt));
    }
    if (*value - goal).abs() <= tolerance {
        *value = goal;
        false
    } else {
        true
    }
}

impl Rig {
    pub const fn empty() -> Self {
        Self {
            centre: -88.0,
            stance: 1.0,
            stride: None,
            moving: false,
            facing: 1.0,
            extension: V(49.0, -103.0),
            pitch: 0.0,
            tilt: 0.0,
            pose: Pose {
                hip: V(0.0, 0.0),
                legs: [
                    Limb {
                        root: V(0.0, 0.0),
                        joint: V(0.0, 0.0),
                        tip: V(0.0, 0.0),
                    },
                    Limb {
                        root: V(0.0, 0.0),
                        joint: V(0.0, 0.0),
                        tip: V(0.0, 0.0),
                    },
                ],
                toes: [1.0, 1.0],
                arm: Limb {
                    root: V(0.0, 0.0),
                    joint: V(0.0, 0.0),
                    tip: V(0.0, 0.0),
                },
                facing: 1.0,
                pitch: 0.0,
                tilt: 0.0,
            },
        }
    }

    /// Initializes the heron already settled at its serene neutral resting pose for `limit`.
    pub fn settled_neutral(limit: f32) -> Self {
        let limit = sanitize_limit(limit);
        let mut rig = Self::empty();
        rig.centre = clamp(-88.0, -limit, limit);
        rig.moving = true;
        let _ = rig.advance(MAX_STEP_MS, NEUTRAL_TARGET, NEUTRAL_TARGET.0, limit);
        rig.moving = false;
        rig
    }

    #[inline]
    pub const fn active(&self) -> bool {
        self.moving
    }

    #[inline]
    pub const fn pose(&self) -> Pose {
        self.pose
    }

    /// Clamps the standing position when an output resizes so the heron stays on stage.
    pub fn clamp_to_limit(&mut self, limit: f32) {
        let limit = sanitize_limit(limit);
        self.centre = clamp(self.centre, -limit, limit);
        if let Some(mut step) = self.stride {
            let landed = clamp(self.centre + step.travel, -limit, limit);
            step.travel = landed - self.centre;
            if step.travel.abs() < 1.0e-3 {
                self.stride = None;
            } else {
                self.stride = Some(step);
            }
        }
        let _ = self.evaluate_pose(0.0, NEUTRAL_TARGET, NEUTRAL_TARGET.0, limit, false);
    }

    /// Finishes elapsed strides analytically, independent of refresh rate, recomputing the
    /// standoff goal from the updated `centre` after every landed stride so an in-flight
    /// step whose target moves inside standoff never oscillates back to its old position.
    fn feet(
        &mut self,
        dt_ms: f32,
        stride_target_x: f32,
        stand_off: f32,
        limit: f32,
    ) -> ([V; 2], [f32; 2], f32) {
        let goal_for = |centre: f32| -> f32 {
            let stay = clamp(stride_target_x - centre, -stand_off, stand_off);
            clamp(stride_target_x - stay, -limit, limit)
        };
        let period = STEP_MS * 2.0;
        let mut rem_ms = dt_ms;

        if let Some(mut step) = self.stride {
            let total = step.elapsed_ms + rem_ms;
            if total >= period {
                self.centre += step.travel;
                self.stance = sign_dir(step.travel);
                self.stride = None;
                rem_ms = total - period;

                let goal = goal_for(self.centre);
                let delta = goal - self.centre;
                let whole = floor(delta.abs() / STRIDE);
                let fit = floor(rem_ms / period);
                let count = whole.min(fit);
                let dir = sign_dir(delta);
                if count > 0.0 {
                    self.centre += dir * STRIDE * count;
                    self.stance = dir;
                    rem_ms -= count * period;
                }
                let rem_goal = goal_for(self.centre);
                let rem_delta = rem_goal - self.centre;
                if rem_delta.abs() > 8.0 && rem_ms >= period {
                    self.centre = rem_goal;
                    self.stance = sign_dir(rem_delta);
                    rem_ms = 0.0;
                }
            } else {
                step.elapsed_ms = total;
                self.stride = Some(step);
                rem_ms = 0.0;
            }
        }

        let goal = goal_for(self.centre);
        let delta = goal - self.centre;
        if self.stride.is_none() && delta.abs() > 8.0 {
            self.stride = Some(Stride {
                elapsed_ms: rem_ms.min(period),
                travel: clamp(delta, -STRIDE, STRIDE),
                first: usize::from(delta > 0.0),
            });
        }

        let mut feet = [V(self.centre - 14.0, 0.0), V(self.centre + 14.0, 0.0)];
        let mut toes = [self.stance; 2];
        let Some(step) = self.stride else {
            return (feet, toes, 0.0);
        };

        let phase = clamp(2.0 * (step.elapsed_ms / period), 0.0, 2.0);
        let travel_dir = sign_dir(step.travel);
        let (foot, t) = if phase < 1.0 {
            (step.first, phase)
        } else {
            feet[step.first].0 += step.travel;
            toes[step.first] = travel_dir;
            (1 - step.first, (phase - 1.0).min(1.0))
        };
        let lift = 16.0 * t * t * (1.0 - t) * (1.0 - t);
        feet[foot].0 += step.travel * ease(t);
        feet[foot].1 = -LIFT * lift;
        // Only a lifted toe turns; the planted support foot keeps its full print.
        toes[foot] += (travel_dir - self.stance) * ease(t);
        (feet, toes, lift)
    }

    /// Advances the rig by `dt_ms` aiming continuously at `aim_target` while committing
    /// refresh-rate-invariant footsteps toward `stride_target_x` within `[-limit, limit]`.
    pub fn advance(&mut self, dt_ms: f32, aim_target: V, stride_target_x: f32, limit: f32) -> Pose {
        let aim_target = if aim_target.is_finite() {
            aim_target
        } else {
            NEUTRAL_TARGET
        };
        let stride_target_x = if stride_target_x.is_finite() {
            stride_target_x
        } else {
            NEUTRAL_TARGET.0
        };
        let limit = sanitize_limit(limit);
        let safe_dt = if dt_ms.is_finite() && dt_ms > 0.0 {
            dt_ms.min(MAX_STEP_MS)
        } else {
            0.0
        };
        // Waking after an idle rest begins a fresh approach at this instant without jumping.
        let effective_dt_ms = if self.moving { safe_dt } else { 0.0 };
        self.evaluate_pose(effective_dt_ms, aim_target, stride_target_x, limit, true)
    }

    fn evaluate_pose(
        &mut self,
        effective_dt_ms: f32,
        target: V,
        stride_target_x: f32,
        limit: f32,
        update_motion: bool,
    ) -> Pose {
        let dt = effective_dt_ms / RESPONSE_MS;
        let reach = chain_radius(REACH_CHAIN, REACH_CHAIN.flexion_deg[0]);
        let stand_off = 94.0 + reach * 0.74;

        let (feet, toes, lift) = if update_motion {
            self.feet(effective_dt_ms, stride_target_x, stand_off, limit)
        } else {
            (
                [V(self.centre - 14.0, 0.0), V(self.centre + 14.0, 0.0)],
                [self.stance; 2],
                0.0,
            )
        };

        let middle = (feet[0].0 + feet[1].0) * 0.5;
        let span = chain_radius(LEG_CHAIN, LEG_CHAIN.flexion_deg[0]);
        let dx = target.0 - middle;
        let mut moving = self.stride.is_some();

        if update_motion {
            moving |= follow(
                &mut self.tilt,
                clamp(dx / stand_off, -1.0, 1.0) * 0.055,
                dt * 0.67,
                0.0004,
            );
        }

        let hip = V(middle + self.tilt * 68.0, -span * 0.84 + 5.0 * lift);
        let legs = [
            solve(LEG_CHAIN, hip, feet[0]),
            solve(LEG_CHAIN, hip, feet[1]),
        ];

        let side = if dx.abs() < 30.0 {
            sign_dir(self.facing)
        } else {
            sign_dir(dx)
        };
        if update_motion {
            moving |= follow(&mut self.facing, side, dt * 1.65, 0.0005);
        }

        let root = hip + V(43.0 * self.facing, -32.0);
        let intended = target - root;
        let offset = clamp(intended.0 - 67.0 * self.facing, -reach, reach);
        let rise = clamp(intended.1, -reach, -reach * 0.31);
        if update_motion {
            moving |= follow(&mut self.extension.0, offset, dt, 0.045);
            moving |= follow(&mut self.extension.1, rise, dt, 0.045);
        }

        let arm = solve(REACH_CHAIN, root, root + self.extension);
        let aim = target - arm.tip;
        let pitch_goal = clamp(atan2(aim.1, aim.0.abs().max(24.0)), -0.72, 0.98);
        if update_motion {
            moving |= follow(&mut self.pitch, pitch_goal, dt * 2.0, 0.0005);
            self.moving = moving;
        }

        let pose = Pose {
            hip,
            legs,
            toes,
            arm,
            facing: self.facing,
            pitch: self.pitch,
            tilt: self.tilt,
        };
        self.pose = pose;
        pose
    }
}

#[inline]
fn sanitize_limit(limit: f32) -> f32 {
    if limit.is_finite() && limit > 0.0 {
        limit
    } else {
        0.0
    }
}
