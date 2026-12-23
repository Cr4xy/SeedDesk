//! Smooth noise. The same seed and place always give the same value, from -1
//! to 1.
//!
//! Value noise is cheaper and rounder; gradient noise is finer and 0 at every
//! whole place.

use crate::math::{clamp, finite, floor, smoother};
use crate::rand::hash_cell;

/// The whole cell a coordinate lies in, and how far into it, from 0 to 1.
fn cell(place: f32) -> (i32, f32) {
    let place = finite(place);
    let whole = floor(place);
    (whole as i32, place - whole)
}

/// Blends `corner(offset)` over the corners of a `D`-dimensional cell.
fn blend<const D: usize>(into: [f32; D], corner: impl Fn([i32; D]) -> f32) -> f32 {
    let mut sum = 0.0;
    for bits in 0..1usize << D {
        let mut offset = [0; D];
        let mut weight = 1.0;
        for axis in 0..D {
            let far = bits >> axis & 1;
            offset[axis] = far as i32;
            let share = smoother(into[axis]);
            weight *= if far == 1 { share } else { 1.0 - share };
        }
        sum += weight * corner(offset);
    }
    sum
}

fn value_noise<const D: usize>(seed: u32, place: [f32; D]) -> f32 {
    let cells = place.map(cell);
    let noise = blend(cells.map(|(_, into)| into), |offset| {
        let mut at = [0; D];
        for axis in 0..D {
            at[axis] = cells[axis].0.wrapping_add(offset[axis]);
        }
        hash_cell(seed, at) as f32 / u32::MAX as f32 * 2.0 - 1.0
    });
    clamp(noise, -1.0, 1.0)
}

fn gradient_noise<const D: usize>(
    seed: u32,
    place: [f32; D],
    scale: f32,
    slope: impl Fn(u32, [f32; D]) -> f32,
) -> f32 {
    let cells = place.map(cell);
    let into = cells.map(|(_, into)| into);
    let noise = blend(into, |offset| {
        let mut at = [0; D];
        let mut from_corner = into;
        for axis in 0..D {
            at[axis] = cells[axis].0.wrapping_add(offset[axis]);
            from_corner[axis] -= offset[axis] as f32;
        }
        slope(hash_cell(seed, at), from_corner)
    });
    clamp(noise * scale, -1.0, 1.0)
}

/// Value noise along a line.
#[must_use]
pub fn value_noise_1d(seed: u32, x: f32) -> f32 {
    value_noise(seed, [x])
}

/// Value noise on a plane.
#[must_use]
pub fn value_noise_2d(seed: u32, place: [f32; 2]) -> f32 {
    value_noise(seed, place)
}

/// Value noise in space, or on a plane that changes with time.
#[must_use]
pub fn value_noise_3d(seed: u32, place: [f32; 3]) -> f32 {
    value_noise(seed, place)
}

/// Gradient noise along a line.
#[must_use]
pub fn gradient_noise_1d(seed: u32, x: f32) -> f32 {
    gradient_noise(seed, [x], 2.0, |hash, [x]| {
        // Slopes from -1 to 1.
        (hash as f32 / u32::MAX as f32 * 2.0 - 1.0) * x
    })
}

/// Gradient noise on a plane.
#[must_use]
pub fn gradient_noise_2d(seed: u32, place: [f32; 2]) -> f32 {
    gradient_noise(seed, place, core::f32::consts::SQRT_2, |hash, [x, y]| {
        const HALF: f32 = core::f32::consts::FRAC_1_SQRT_2;
        // Eight directions of length 1.
        match hash >> 29 {
            0 => x,
            1 => -x,
            2 => y,
            3 => -y,
            4 => (x + y) * HALF,
            5 => (x - y) * HALF,
            6 => (y - x) * HALF,
            _ => (-x - y) * HALF,
        }
    })
}

/// Gradient noise in space, or on a plane that changes with time.
#[must_use]
pub fn gradient_noise_3d(seed: u32, place: [f32; 3]) -> f32 {
    gradient_noise(seed, place, 1.0, |hash, [x, y, z]| {
        // The twelve directions to the edges of a cube, four of them twice.
        let edge = hash >> 28;
        let first = if edge < 8 { x } else { y };
        let second = match edge {
            0..=3 => y,
            12 | 14 => x,
            _ => z,
        };
        let sign = |bit: u32, along: f32| if edge >> bit & 1 == 0 { along } else { -along };
        sign(0, first) + sign(1, second)
    })
}

/// Layers of ever finer and fainter noise.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fbm {
    /// At most 8 are used.
    pub octaves: u32,
    /// How much finer each layer is than the one before.
    pub lacunarity: f32,
    /// How much fainter.
    pub gain: f32,
}

impl Default for Fbm {
    fn default() -> Self {
        Self {
            octaves: 4,
            lacunarity: 2.0,
            gain: 0.5,
        }
    }
}

impl Fbm {
    /// Sums `noise`, called with a seed of its own and a scaled place for each
    /// layer, back into -1 to 1.
    ///
    /// ```
    /// use seeddesk_theme_kit::noise::{gradient_noise_2d, Fbm};
    ///
    /// let height = Fbm::default().sum(7, [0.3, 1.8], gradient_noise_2d);
    /// assert!(height.abs() <= 1.0);
    /// ```
    #[must_use]
    pub fn sum<const D: usize>(
        &self,
        seed: u32,
        place: [f32; D],
        noise: impl Fn(u32, [f32; D]) -> f32,
    ) -> f32 {
        let (mut sum, mut total) = (0.0, 0.0);
        let (mut scale, mut strength) = (1.0f32, 1.0f32);
        for octave in 0..self.octaves.clamp(1, 8) {
            let layer = noise(
                seed.wrapping_add(octave),
                place.map(|at| finite(at * scale)),
            );
            sum += finite(layer) * strength;
            total += strength;
            scale = finite(scale * self.lacunarity);
            strength *= clamp(self.gain, 0.0, 1.0);
        }
        clamp(sum / total, -1.0, 1.0)
    }
}
