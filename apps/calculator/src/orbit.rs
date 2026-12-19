//! Turntable camera stored as yaw/pitch angles (never a matrix) so dragging cannot roll the
//! horizon.
//! Zoom, orbit, and pan pivot on the 3D point under the pointer.

use crate::geom::Rect;

/// How wide a view the camera takes in, top to bottom: narrow enough that
/// what stands near the edges does not lean outwards.
pub const FIELD_OF_VIEW: f64 = std::f64::consts::FRAC_PI_4;

/// How far the view turns for one logical pixel of dragging.
const TURNING: f64 = 0.008;

const STEEPEST: f64 = 1.5;

const NOTCH: f64 = 0.9;

/// The direction a fitted camera looks from: a little round from the `x`
/// axis and a little above, the way a drawing of a solid is usually made.
const FIRST_YAW: f64 = -0.95;
const FIRST_PITCH: f64 = 0.42;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hold {
    /// The first button: turning about the point it was pressed over.
    Turn { last: (f64, f64), pivot: [f64; 3] },
    /// The second or middle button: carrying what it was pressed over along
    /// under the pointer, at that point's depth.
    Move { last: (f64, f64), depth: f64 },
}

/// How much of the view, out from its middle to its nearer edges, a fitted
/// camera's box fills.
const FILLED: f64 = 0.88;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Orbit {
    pub target: [f64; 3],
    /// How far round the upright axis the camera stands, and how far above
    /// the level of the point looked at.
    pub yaw: f64,
    pub pitch: f64,
    pub distance: f64,
    pub held: Option<Hold>,
}

impl Default for Orbit {
    fn default() -> Self {
        Self::fitted([-1.0; 3], [1.0; 3])
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seen {
    pub x: f64,
    pub y: f64,
    pub depth: f64,
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0].mul_add(b[0], a[1].mul_add(b[1], a[2] * b[2]))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Projector {
    right: [f64; 3],
    up: [f64; 3],
    forward: [f64; 3],
    eye: [f64; 3],
    nearest: f64,
    focal: f64,
    middle: (f64, f64),
}

impl Projector {
    /// Where one point of space lands, in logical pixels, or nothing when it
    /// is behind the camera.
    pub fn project(&self, point: [f64; 3]) -> Option<Seen> {
        let offset = [0, 1, 2].map(|axis| point[axis] - self.eye[axis]);
        let dot = |a: [f64; 3]| a[0] * offset[0] + a[1] * offset[1] + a[2] * offset[2];
        let depth = dot(self.forward);
        if depth.is_nan() || depth <= self.nearest {
            return None;
        }
        let focal = self.focal / depth;
        let x = self.middle.0 + dot(self.right) * focal;
        let y = self.middle.1 - dot(self.up) * focal;
        (x.is_finite() && y.is_finite()).then_some(Seen { x, y, depth })
    }
}

impl Orbit {
    pub fn fitted(low: [f64; 3], high: [f64; 3]) -> Self {
        let mut target = [0.0; 3];
        let mut reach: f64 = 0.0;
        for axis in 0..3 {
            let (low, high) = if low[axis].is_finite() && high[axis].is_finite() {
                (low[axis], high[axis])
            } else {
                (-1.0, 1.0)
            };
            target[axis] = (low + high) / 2.0;
            reach = reach.hypot((high - low) / 2.0);
        }
        if !(reach.is_finite() && reach > 0.0) {
            reach = 1.0;
        }
        Self {
            target,
            yaw: FIRST_YAW,
            pitch: FIRST_PITCH,
            distance: reach / (FIELD_OF_VIEW / 2.0).sin() * 1.05,
            held: None,
        }
    }

    /// The camera's own three directions: to its right, up, and the way it
    /// looks.
    pub fn basis(&self) -> ([f64; 3], [f64; 3], [f64; 3]) {
        let (sin_yaw, cos_yaw) = self.yaw.sin_cos();
        let (sin_pitch, cos_pitch) = self.pitch.sin_cos();
        let forward = [-cos_pitch * cos_yaw, -cos_pitch * sin_yaw, -sin_pitch];
        let right = [-sin_yaw, cos_yaw, 0.0];
        let up = [-sin_pitch * cos_yaw, -sin_pitch * sin_yaw, cos_pitch];
        (right, up, forward)
    }

    pub fn eye(&self) -> [f64; 3] {
        let (_, _, forward) = self.basis();
        [0, 1, 2].map(|axis| self.target[axis] - forward[axis] * self.distance)
    }

    fn focal(area: Rect) -> f64 {
        f64::from(area.height.max(1)) / 2.0 / (FIELD_OF_VIEW / 2.0).tan()
    }

    pub fn project(&self, area: Rect, point: [f64; 3]) -> Option<Seen> {
        self.projector(area).project(point)
    }

    /// The camera's view of `area`, worked out once for all the points a
    /// frame projects: its directions take sines and cosines, and a curve
    /// has tens of thousands of points.
    pub fn projector(&self, area: Rect) -> Projector {
        let (right, up, forward) = self.basis();
        Projector {
            right,
            up,
            forward,
            eye: self.eye(),
            nearest: self.distance * 1e-3,
            focal: Self::focal(area),
            middle: (
                f64::from(area.x) + f64::from(area.width) / 2.0,
                f64::from(area.y) + f64::from(area.height) / 2.0,
            ),
        }
    }

    /// Turn the camera by a drag of `(across, down)` logical pixels: a drag
    /// to the right brings the right of what is looked at round to the
    /// front, and a drag down brings its top towards the camera.
    pub fn turn(&mut self, (across, down): (f64, f64)) {
        self.yaw -= across * TURNING;
        self.yaw = self.yaw.rem_euclid(std::f64::consts::TAU);
        self.pitch = (self.pitch + down * TURNING).clamp(-STEEPEST, STEEPEST);
    }

    /// Turn the camera as [`Orbit::turn`] does, about `pivot` rather than
    /// the point looked at: the camera swings round it, so it stays where it
    /// was on the screen.
    pub fn turn_about(&mut self, pivot: [f64; 3], moved: (f64, f64)) {
        let (right, up, forward) = self.basis();
        let offset = sub(self.eye(), pivot);
        let seen = [dot(offset, right), dot(offset, up), dot(offset, forward)];
        self.turn(moved);
        let (right, up, forward) = self.basis();
        let eye: [f64; 3] = std::array::from_fn(|axis| {
            pivot[axis] + seen[0] * right[axis] + seen[1] * up[axis] + seen[2] * forward[axis]
        });
        self.target = std::array::from_fn(|axis| eye[axis] + forward[axis] * self.distance);
    }

    /// Move the camera across the view so that a point `depth` in front of
    /// it follows a drag of `(across, down)` logical pixels in a window
    /// `area` tall.
    pub fn shift(&mut self, area: Rect, (across, down): (f64, f64), depth: f64) {
        let (right, up, _) = self.basis();
        let per_pixel = depth / Self::focal(area);
        for axis in 0..3 {
            self.target[axis] -= (right[axis] * across - up[axis] * down) * per_pixel;
        }
    }

    pub fn zoom(&mut self, notches: f64) {
        let target = self.target;
        self.zoom_about(target, notches);
    }

    /// Zoom toward `pivot` (positive `notches` = closer) by moving along the line to `pivot` so
    /// `pivot` stays fixed on screen.
    pub fn zoom_about(&mut self, pivot: [f64; 3], notches: f64) {
        let factor = NOTCH.powf(notches);
        let distance = self.distance * factor;
        if !(distance.is_finite() && distance > 0.0) {
            return;
        }
        let (_, _, forward) = self.basis();
        let eye = self.eye();
        let eye: [f64; 3] =
            std::array::from_fn(|axis| (eye[axis] - pivot[axis]).mul_add(factor, pivot[axis]));
        self.distance = distance;
        self.target = std::array::from_fn(|axis| eye[axis] + forward[axis] * distance);
    }

    pub fn depth_of(&self, point: [f64; 3]) -> f64 {
        let (_, _, forward) = self.basis();
        dot(sub(point, self.eye()), forward)
    }

    pub fn under(&self, area: Rect, at: (f64, f64), depth: f64) -> [f64; 3] {
        let (right, up, forward) = self.basis();
        let eye = self.eye();
        let per_pixel = depth / Self::focal(area);
        let across = (at.0 - f64::from(area.x) - f64::from(area.width) / 2.0) * per_pixel;
        let down = (at.1 - f64::from(area.y) - f64::from(area.height) / 2.0) * per_pixel;
        std::array::from_fn(|axis| {
            eye[axis] + forward[axis] * depth + right[axis] * across - up[axis] * down
        })
    }

    /// The same camera brought as close to the box from `low` to `high` as
    /// it may come with every corner still inside `area`, looking at its
    /// middle from where it looks.
    #[must_use]
    pub fn filling(mut self, (low, high): ([f64; 3], [f64; 3]), area: Rect) -> Self {
        if !low.iter().chain(&high).all(|value| value.is_finite()) || area.is_empty() {
            return self;
        }
        let half = (f64::from(area.width) / 2.0, f64::from(area.height) / 2.0);
        let middle = (f64::from(area.x) + half.0, f64::from(area.y) + half.1);
        // The corners' spread grows as the camera comes closer, so a few
        // rounds of moving to where they would just fill the view settle it.
        for _ in 0..8 {
            let projector = self.projector(area);
            let mut spread: f64 = 0.0;
            for corner in 0..8_usize {
                let point: [f64; 3] = std::array::from_fn(|axis| {
                    if corner & (1 << axis) == 0 {
                        low[axis]
                    } else {
                        high[axis]
                    }
                });
                spread = match projector.project(point) {
                    Some(seen) => spread
                        .max((seen.x - middle.0).abs() / half.0)
                        .max((seen.y - middle.1).abs() / half.1),
                    None => f64::INFINITY,
                };
            }
            let factor = (spread / FILLED).clamp(0.5, 2.0);
            if !factor.is_finite() || (factor - 1.0).abs() < 1e-3 {
                break;
            }
            self.distance *= factor;
        }
        self
    }

    pub fn take(&mut self, at: (f64, f64), turning: bool, pivot: [f64; 3]) {
        self.held = Some(if turning {
            Hold::Turn { last: at, pivot }
        } else {
            Hold::Move {
                last: at,
                depth: self.depth_of(pivot).max(self.distance * 1e-3),
            }
        });
    }

    pub fn drag(&mut self, area: Rect, at: (f64, f64)) -> bool {
        let Some(hold) = self.held else {
            return false;
        };
        let (Hold::Turn { last, .. } | Hold::Move { last, .. }) = hold;
        let moved = (at.0 - last.0, at.1 - last.1);
        if moved == (0.0, 0.0) {
            return false;
        }
        match hold {
            Hold::Turn { pivot, .. } => {
                self.turn_about(pivot, moved);
                self.held = Some(Hold::Turn { last: at, pivot });
            }
            Hold::Move { depth, .. } => {
                self.shift(area, moved, depth);
                self.held = Some(Hold::Move { last: at, depth });
            }
        }
        true
    }

    pub fn release(&mut self) -> bool {
        self.held.take().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> Rect {
        Rect::new(0, 0, 400, 300)
    }

    fn box_corners(low: [f64; 3], high: [f64; 3]) -> impl Iterator<Item = [f64; 3]> {
        (0..8_usize).map(move |corner| {
            std::array::from_fn(|axis| {
                if corner & (1 << axis) == 0 {
                    low[axis]
                } else {
                    high[axis]
                }
            })
        })
    }

    #[track_caller]
    fn assert_near_2d(got: (f64, f64), expected: (f64, f64), tol: f64) {
        assert!(
            (got.0 - expected.0).abs() < tol && (got.1 - expected.1).abs() < tol,
            "got {got:?}, expected {expected:?} (tol {tol})"
        );
    }

    #[test]
    fn the_point_looked_at_is_in_the_middle_of_the_view() {
        let orbit = Orbit::fitted([0.0, 0.0, 0.0], [2.0, 4.0, 6.0]);
        let seen = orbit.project(area(), [1.0, 2.0, 3.0]).unwrap();
        assert_near_2d((seen.x, seen.y), (200.0, 150.0), 1e-9);
    }

    #[test]
    fn a_fitted_camera_takes_in_every_corner_of_the_box() {
        let (low, high) = ([-20.0, -25.0, 0.0], [20.0, 25.0, 50.0]);
        let orbit = Orbit::fitted(low, high);
        for point in box_corners(low, high) {
            let seen = orbit.project(area(), point).unwrap();
            assert!(
                (0.0..=400.0).contains(&seen.x) && (0.0..=300.0).contains(&seen.y),
                "{point:?} {seen:?}"
            );
        }
    }

    #[test]
    fn up_in_space_is_up_on_the_screen_from_every_side() {
        let mut orbit = Orbit::fitted([-1.0; 3], [1.0; 3]);
        for _ in 0..12 {
            orbit.turn((60.0, 0.0));
            let low = orbit.project(area(), [0.0, 0.0, -1.0]).unwrap();
            let high = orbit.project(area(), [0.0, 0.0, 1.0]).unwrap();
            assert!(high.y < low.y, "{low:?} {high:?}");
        }
    }

    #[test]
    fn turning_stops_short_of_straight_above() {
        let mut orbit = Orbit::default();
        orbit.turn((0.0, 10_000.0));
        assert!((orbit.pitch - STEEPEST).abs() < 1e-12);
        orbit.turn((0.0, -100_000.0));
        assert!((orbit.pitch + STEEPEST).abs() < 1e-12);
    }

    #[test]
    fn a_dragged_view_carries_the_point_under_the_pointer_with_it() {
        let mut orbit = Orbit::fitted([-1.0; 3], [1.0; 3]);
        let before = orbit.project(area(), orbit.target).unwrap();
        let target = orbit.target;
        orbit.take((100.0, 100.0), false, target);
        assert!(orbit.drag(area(), (130.0, 90.0)));
        let after = orbit.project(area(), [0.0; 3]).unwrap();
        assert_near_2d((after.x, after.y), (before.x + 30.0, before.y - 10.0), 1e-6);
        assert!(orbit.release());
        assert!(!orbit.release());
    }

    #[test]
    fn the_wheel_brings_the_camera_closer() {
        let mut orbit = Orbit::default();
        let far = orbit.distance;
        orbit.zoom(3.0);
        assert!(orbit.distance < far);
        orbit.zoom(-3.0);
        assert!((orbit.distance - far).abs() < 1e-9);
        assert!(
            orbit.project(area(), orbit.eye()).is_none(),
            "the camera does not see itself"
        );
    }

    #[test]
    fn what_the_pointer_was_over_stays_under_it_while_turning_and_zooming() {
        let mut orbit = Orbit::fitted([-1.0; 3], [1.0; 3]);
        let pivot = [0.8, -0.6, 0.4];
        let place = |orbit: &Orbit| {
            let seen = orbit.project(area(), pivot).unwrap();
            (seen.x, seen.y)
        };
        let before = place(&orbit);
        let far = orbit.depth_of(pivot);
        for _ in 0..12 {
            orbit.zoom_about(pivot, 2.0);
            assert_near_2d(place(&orbit), before, 1e-6);
        }
        let near = orbit.depth_of(pivot);
        assert!(
            (near / far - NOTCH.powi(24)).abs() < 1e-9,
            "{near} of {far}"
        );
        orbit.take(before, true, pivot);
        orbit.drag(area(), (before.0 + 80.0, before.1 + 30.0));
        let turned = place(&orbit);
        assert_near_2d(turned, before, 1e-6);
        orbit.release();
        orbit.take(turned, false, pivot);
        orbit.drag(area(), (turned.0 + 25.0, turned.1 - 10.0));
        let moved = place(&orbit);
        assert_near_2d(moved, (turned.0 + 25.0, turned.1 - 10.0), 1e-6);
        let under = orbit.under(area(), moved, orbit.depth_of(pivot));
        for axis in 0..3 {
            assert!((under[axis] - pivot[axis]).abs() < 1e-9, "{under:?}");
        }
    }

    #[test]
    fn a_fitted_camera_fills_the_view_with_the_box() {
        let (low, high) = ([-4.0; 3], [4.0; 3]);
        let orbit = Orbit::fitted(low, high).filling((low, high), area());
        let projector = orbit.projector(area());
        let mut spread: f64 = 0.0;
        for point in box_corners(low, high) {
            let seen = projector.project(point).unwrap();
            spread = spread
                .max((seen.x - 200.0).abs() / 200.0)
                .max((seen.y - 150.0).abs() / 150.0);
        }
        assert!((0.85..=0.9).contains(&spread), "{spread}");
    }
}
