//! Easing curves and springs.

use crate::math::{clamp, clamp01, exp, finite, powf, sin_cos, sqrt, PI, TAU};

/// Every curve goes from 0 at 0 to 1 at 1 and holds those beyond.
macro_rules! easings {
    ($($(#[$doc:meta])* $name:ident($t:ident) $body:expr;)*) => {
        $(
            $(#[$doc])*
            #[must_use]
            pub fn $name(t: f32) -> f32 {
                let $t = clamp01(t);
                if $t == 0.0 || $t == 1.0 {
                    return $t;
                }
                $body
            }
        )*
    };
}

const BACK: f32 = 1.701_58;

easings! {
    ease_in_quad(t) t * t;
    ease_out_quad(t) t * (2.0 - t);
    ease_in_out_quad(t) in_out(t, ease_in_quad);
    ease_in_cubic(t) t * t * t;
    ease_out_cubic(t) 1.0 - ease_in_cubic(1.0 - t);
    ease_in_out_cubic(t) in_out(t, ease_in_cubic);
    ease_in_sine(t) 1.0 - sin_cos(t * PI * 0.5).1;
    ease_out_sine(t) sin_cos(t * PI * 0.5).0;
    ease_in_out_sine(t) 0.5 - sin_cos(t * PI).1 * 0.5;
    ease_in_expo(t) powf(2.0, 10.0 * t - 10.0);
    ease_out_expo(t) 1.0 - powf(2.0, -10.0 * t);
    ease_in_out_expo(t) in_out(t, ease_in_expo);
    /// Draws back below 0 before it sets off.
    ease_in_back(t) t * t * ((BACK + 1.0) * t - BACK);
    /// Shoots past 1 and settles.
    ease_out_back(t) 1.0 - ease_in_back(1.0 - t);
    /// Both.
    ease_in_out_back(t) in_out(t, ease_in_back);
    /// Rings around 1 before it settles.
    ease_out_elastic(t) powf(2.0, -10.0 * t) * sin_cos((t * 10.0 - 0.75) * TAU / 3.0).0 + 1.0;
    /// Drops onto 1 and bounces.
    ease_out_bounce(t) {
        const N: f32 = 7.5625;
        const D: f32 = 2.75;
        let hop = |middle: f32, height: f32| {
            let from_middle = t - middle / D;
            N * from_middle * from_middle + height
        };
        if t < 1.0 / D {
            hop(0.0, 0.0)
        } else if t < 2.0 / D {
            hop(1.5, 0.75)
        } else if t < 2.5 / D {
            hop(2.25, 0.9375)
        } else {
            hop(2.625, 0.984_375)
        }
    };
}

/// `ease_in` for the first half and its mirror image for the second.
fn in_out(t: f32, ease_in: fn(f32) -> f32) -> f32 {
    if t < 0.5 {
        ease_in(t * 2.0) * 0.5
    } else {
        1.0 - ease_in(2.0 - t * 2.0) * 0.5
    }
}

/// How a spring pulls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringTuning {
    /// Swings per second it would make undamped; held between 0.01 and 60.
    pub frequency_hz: f32,
    /// 1 comes to rest as fast as it can without swinging past, less swings;
    /// held between 0.01 and 1.
    pub damping_ratio: f32,
}

impl SpringTuning {
    /// Comes to rest without swinging past.
    #[must_use]
    pub const fn critical(frequency_hz: f32) -> Self {
        Self {
            frequency_hz,
            damping_ratio: 1.0,
        }
    }
}

/// Springs stay within this distance of 0, in whatever they measure.
pub const MAX_SPRING_VALUE: f32 = 1.0e6;
/// And below this speed, per second.
const MAX_SPRING_SPEED: f32 = 1.0e9;
/// A step longer than this has come to rest anyway, or is a mistake.
const MAX_STEP_SECONDS: f32 = 10.0;

/// A value pulled to its target.
///
/// A step follows the spring's exact motion rather than an approximation of
/// it, so it is stable however long it is, and two short steps end where one
/// long one does: motion looks the same at every refresh rate.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spring1D {
    pub value: f32,
    /// Per second.
    pub velocity: f32,
    pub target: f32,
}

impl Spring1D {
    /// At rest at `value`.
    #[must_use]
    pub const fn at(value: f32) -> Self {
        Self {
            value,
            velocity: 0.0,
            target: value,
        }
    }

    /// Moves on by `dt_ms` and answers the new value.
    pub fn step(&mut self, tuning: SpringTuning, dt_ms: f32) -> f32 {
        let seconds = clamp(dt_ms * 0.001, 0.0, MAX_STEP_SECONDS);
        let speed = clamp(tuning.frequency_hz, 0.01, 60.0) * TAU;
        let damping = clamp(tuning.damping_ratio, 0.01, 1.0);
        self.target = clamp(self.target, -MAX_SPRING_VALUE, MAX_SPRING_VALUE);
        let away = clamp(self.value, -MAX_SPRING_VALUE, MAX_SPRING_VALUE) - self.target;
        let velocity = clamp(self.velocity, -MAX_SPRING_SPEED, MAX_SPRING_SPEED);

        let fading = exp(-damping * speed * seconds);
        let (away, velocity) = if damping > 0.999 {
            // The limit in which the spring only just does not swing.
            let push = velocity + speed * away;
            (
                fading * (away + push * seconds),
                fading * (velocity - push * speed * seconds),
            )
        } else {
            let swing = speed * sqrt(1.0 - damping * damping);
            let (sin, cos) = sin_cos(swing * seconds);
            let push = velocity + damping * speed * away;
            let pull = damping * speed * velocity + speed * speed * away;
            (
                fading * (away * cos + push / swing * sin),
                fading * (velocity * cos - pull / swing * sin),
            )
        };
        let value = self.target + finite(away);
        self.value = clamp(value, -MAX_SPRING_VALUE, MAX_SPRING_VALUE);
        self.velocity = clamp(velocity, -MAX_SPRING_SPEED, MAX_SPRING_SPEED);
        self.value
    }

    /// Whether the spring is within `distance` of its target and no longer
    /// moves by more than that in a second. If so it is put exactly there, so
    /// a world can fall asleep.
    pub fn settle(&mut self, distance: f32) -> bool {
        let near = (self.value - self.target).abs() <= distance;
        let settled = near && self.velocity.abs() <= distance;
        if settled {
            *self = Self::at(self.target);
        }
        settled
    }
}

/// A point pulled to its target; see [`Spring1D`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spring2D {
    pub x: Spring1D,
    pub y: Spring1D,
}

impl Spring2D {
    #[must_use]
    pub const fn at([x, y]: [f32; 2]) -> Self {
        Self {
            x: Spring1D::at(x),
            y: Spring1D::at(y),
        }
    }

    pub const fn set_target(&mut self, [x, y]: [f32; 2]) {
        self.x.target = x;
        self.y.target = y;
    }

    #[must_use]
    pub const fn value(&self) -> [f32; 2] {
        [self.x.value, self.y.value]
    }

    #[must_use]
    pub const fn velocity(&self) -> [f32; 2] {
        [self.x.velocity, self.y.velocity]
    }

    pub fn step(&mut self, tuning: SpringTuning, dt_ms: f32) -> [f32; 2] {
        [self.x.step(tuning, dt_ms), self.y.step(tuning, dt_ms)]
    }

    /// Settles both axes together; see [`Spring1D::settle`].
    pub fn settle(&mut self, distance: f32) -> bool {
        let (mut x, mut y) = (self.x, self.y);
        let settled = x.settle(distance) && y.settle(distance);
        if settled {
            (self.x, self.y) = (x, y);
        }
        settled
    }
}
