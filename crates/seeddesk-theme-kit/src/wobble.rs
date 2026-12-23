//! A window that trails behind the hand that drags it and swings until it
//! rests.
//!
//! Five by five springs hold the window in shape. The place it is held at
//! follows at once, and the farther a spring is from it, the more it lags.
//! Keep one [`Wobble`] for each window that is dragged, under the window's name:
//!
//! 1. When a drag begins, make it with [`Wobble::held_at`].
//! 2. In `world_step`, [`pull`](Wobble::pull) it by every move of the window
//!    and [`step`](Wobble::step) it by the time passed. Ask to be woken while
//!    [`settle`](Wobble::settle) answers `false`.
//! 3. In `eval_window_lattice`, bend the window by [`warp`](Wobble::warp).
//!
//! The host goes on asking about a window that was let go of while the world
//! keeps waking, so the last swings are seen.

use seeddesk_theme_sdk::MAX_WINDOW_LATTICE_EXTENT;

use crate::lattice_curves::Bend;
use crate::math::{clamp, clamp01, finite, lerp, sqrt};
use crate::motion::{Spring2D, SpringTuning};

const SIDE: usize = 5;

/// The farthest a wobble may lag, in pixels.
pub const MAX_WOBBLE_REACH: f32 = 1024.0;

/// How a window swings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WobbleTuning {
    /// The spring of the parts nearest to the hand. The farthest swing a
    /// little slower, as jelly does.
    pub spring: SpringTuning,
    /// The farthest any part lags along either axis, in pixels: up to
    /// [`MAX_WOBBLE_REACH`].
    pub reach: f32,
}

impl Default for WobbleTuning {
    fn default() -> Self {
        Self {
            spring: SpringTuning {
                frequency_hz: 2.8,
                damping_ratio: 0.3,
            },
            reach: 48.0,
        }
    }
}

/// How far each part of a window lags behind it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wobble {
    springs: [[Spring2D; SIDE]; SIDE],
    /// How much each part lags, from 0 where it is held to 1 farthest away.
    weights: [[f32; SIDE]; SIDE],
}

impl Default for Wobble {
    fn default() -> Self {
        Self::held_at([1.0, 1.0], [0.5, 0.5])
    }
}

impl Wobble {
    /// At rest, a window of `size` pixels held at `grip`, a place on it from 0
    /// to 1 each way.
    #[must_use]
    pub fn held_at(size: [f32; 2], grip: [f32; 2]) -> Self {
        let size = size.map(|side| clamp(side, 1.0, MAX_WINDOW_LATTICE_EXTENT));
        let grip = grip.map(clamp01);
        let share = |index: usize| index as f32 / (SIDE - 1) as f32;
        let mut weights = [[0.0; SIDE]; SIDE];
        let mut farthest = 1.0_f32;
        for (row, weights) in weights.iter_mut().enumerate() {
            for (col, weight) in weights.iter_mut().enumerate() {
                let x = (share(col) - grip[0]) * size[0];
                let y = (share(row) - grip[1]) * size[1];
                *weight = sqrt(x * x + y * y);
                farthest = farthest.max(*weight);
            }
        }
        for weight in weights.as_flattened_mut() {
            *weight /= farthest;
        }
        Self {
            springs: [[Spring2D::default(); SIDE]; SIDE],
            weights,
        }
    }

    /// The window moved by `delta` pixels under the hand.
    pub fn pull(&mut self, delta: [f32; 2], tuning: WobbleTuning) {
        let reach = clamp(tuning.reach, 0.0, MAX_WOBBLE_REACH);
        let delta = delta.map(finite);
        for (spring, weight) in self.parts() {
            spring.x.value = clamp(spring.x.value - delta[0] * weight, -reach, reach);
            spring.y.value = clamp(spring.y.value - delta[1] * weight, -reach, reach);
        }
    }

    /// Swings on for `dt_ms`, however long that is.
    pub fn step(&mut self, tuning: WobbleTuning, dt_ms: f32) {
        for (spring, weight) in self.parts() {
            // The stiffness falls by up to three tenths, the frequency as its
            // root.
            let slower = SpringTuning {
                frequency_hz: tuning.spring.frequency_hz * sqrt(1.0 - 0.3 * weight),
                ..tuning.spring
            };
            spring.step(slower, dt_ms);
        }
    }

    /// Whether every part is within `distance` pixels of its place and barely
    /// moves. The window then stands exactly flat, and the world may rest.
    pub fn settle(&mut self, distance: f32) -> bool {
        let settled = self.springs.as_flattened().iter().all(|spring| {
            let mut spring = *spring;
            // A swing that small and slow is not seen.
            spring.x.velocity *= 0.06;
            spring.y.velocity *= 0.06;
            spring.settle(distance)
        });
        if settled {
            self.springs = [[Spring2D::default(); SIDE]; SIDE];
        }
        settled
    }

    /// How the window hangs now.
    #[inline]
    pub fn warp(&self) -> impl Fn(f32, f32) -> Bend + Copy + '_ {
        const CELLS: f32 = (SIDE - 1) as f32;
        let springs = &self.springs;
        move |u, v| {
            let (x, y) = (clamp01(u) * CELLS, clamp01(v) * CELLS);
            let (col, row) = ((x as usize).min(SIDE - 2), (y as usize).min(SIDE - 2));
            let (across, down) = (x - col as f32, y - row as f32);
            let along = |of: fn(&Spring2D) -> f32| {
                let line =
                    |row: usize| lerp(of(&springs[row][col]), of(&springs[row][col + 1]), across);
                lerp(line(row), line(row + 1), down)
            };
            Bend::shifted([
                along(|spring| spring.x.value),
                along(|spring| spring.y.value),
            ])
        }
    }

    fn parts(&mut self) -> impl Iterator<Item = (&mut Spring2D, f32)> {
        let weights = self.weights.as_flattened().iter().copied();
        self.springs.as_flattened_mut().iter_mut().zip(weights)
    }
}
