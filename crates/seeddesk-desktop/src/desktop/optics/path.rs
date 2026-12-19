//! Prism geometry in local logical coordinates for the static optical bench
//! plate. Dynamic ray tracing and beam rendering live in `seeddesk-render`'s
//! `optics` module.

use super::Optics;
use std::ops::{Add, Mul, Sub};

pub(super) const LIMIT: usize = seeddesk_scene::MAX_OPTICS_WALLS;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct V(pub f64, pub f64);

impl Add for V {
    type Output = Self;
    fn add(self, v: Self) -> Self {
        Self(self.0 + v.0, self.1 + v.1)
    }
}
impl Sub for V {
    type Output = Self;
    fn sub(self, v: Self) -> Self {
        Self(self.0 - v.0, self.1 - v.1)
    }
}
impl Mul<f64> for V {
    type Output = Self;
    fn mul(self, s: f64) -> Self {
        Self(self.0 * s, self.1 * s)
    }
}
impl V {
    pub(super) fn dot(self, v: Self) -> f64 {
        self.0 * v.0 + self.1 * v.1
    }
    pub(super) fn length(self) -> f64 {
        self.dot(self).sqrt()
    }
}

pub(super) struct Bench {
    pub size: V,
    pub prism: [V; 3],
    pub spec: Optics,
}

impl Bench {
    pub(super) fn new(size: V, spec: Optics) -> Self {
        let [x, y] = spec.centre;
        let centre = V(size.0 * f64::from(x), size.1 * f64::from(y)) * 0.001;
        let h = size.0.min(size.1) * f64::from(spec.height) * 0.001;
        let w = h * (0.5 * f64::from(spec.apex).to_radians()).tan();
        let prism = [
            centre + V(-w, h * 0.5),
            centre - V(0., h * 0.5),
            centre + V(w, h * 0.5),
        ];
        Self { size, prism, spec }
    }
}
