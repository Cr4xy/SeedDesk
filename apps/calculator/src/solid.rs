//! CPU single-ray march under the pointer for camera pivot/zoom, matching solid.wgsl's box, 192
//! equal steps, and 10 halvings via Analysis::shape_at.
//! Unlike GPU distance-estimated escapes that resolve thin features, uniform stepping matches
//! non-DE surfaces and may step past thin escape parts.

use crate::analysis::Analysis;
use crate::geom::Rect;
use crate::orbit::Orbit;

/// How many equal steps one ray through the box is sampled in, and how many
/// halvings find where it goes inside, as `solid.wgsl` takes them where it
/// steps evenly.
const STEPS: u32 = 192;
const HALVINGS: u32 = 10;

pub fn hit(analysis: &Analysis, orbit: &Orbit, plot: Rect, at: (f64, f64)) -> Option<[f64; 3]> {
    let (low, high) = analysis.space_box()?;
    let eye = orbit.eye();
    let ahead = orbit.under(plot, at, orbit.distance);
    let mut direction: [f64; 3] = std::array::from_fn(|axis| ahead[axis] - eye[axis]);
    let size = direction.iter().map(|part| part * part).sum::<f64>().sqrt();
    if !(size.is_finite() && size > 0.0) {
        return None;
    }
    for part in &mut direction {
        *part /= size;
    }
    let mut near: f64 = 0.0;
    let mut far = f64::INFINITY;
    for ((along, from), (lowest, highest)) in direction.iter().zip(&eye).zip(low.iter().zip(&high))
    {
        if along.abs() < 1e-20 {
            if from < lowest || from > highest {
                return None;
            }
            continue;
        }
        let a = (lowest - from) / along;
        let b = (highest - from) / along;
        near = near.max(a.min(b));
        far = far.min(a.max(b));
    }
    if far.is_nan() || far <= near {
        return None;
    }
    let point = |distance: f64| -> [f64; 3] {
        std::array::from_fn(|axis| direction[axis].mul_add(distance, eye[axis]))
    };
    let inside = |distance: f64| analysis.shape_at(point(distance)) < 0.0;
    if inside(near) {
        return Some(point(near));
    }
    let step = (far - near) / f64::from(STEPS);
    let mut before = near;
    for sample in 1..=STEPS {
        crate::work::checkpoint();
        let after = step.mul_add(f64::from(sample), near);
        if inside(after) {
            let mut after = after;
            for _ in 0..HALVINGS {
                let middle = (before + after) / 2.0;
                if inside(middle) {
                    after = middle;
                } else {
                    before = middle;
                }
            }
            return Some(point(after));
        }
        before = after;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::Angle;

    #[test]
    fn the_ray_under_the_pointer_meets_the_shape_where_it_stands() {
        let ball = Analysis::of("3d: x^2 + y^2 + z^2 = 1", Angle::Radians);
        let plot = Rect::new(0, 0, 400, 300);
        let (low, high) = ball.space_box().unwrap();
        let orbit = Orbit::fitted(low, high).filling((low, high), plot);
        let met = hit(&ball, &orbit, plot, (200.0, 150.0)).expect("the middle meets the ball");
        let length = met.iter().map(|part| part * part).sum::<f64>().sqrt();
        assert!((length - 1.0).abs() < 1e-3, "{met:?}");
        // The nearer side of the ball, towards the camera.
        let eye = orbit.eye();
        let from_eye = |point: [f64; 3]| {
            (0..3)
                .map(|axis| (point[axis] - eye[axis]).powi(2))
                .sum::<f64>()
                .sqrt()
        };
        assert!(from_eye(met) < from_eye([0.0; 3]));
        assert!(
            hit(&ball, &orbit, plot, (2.0, 2.0)).is_none(),
            "a corner misses it"
        );
    }
}
