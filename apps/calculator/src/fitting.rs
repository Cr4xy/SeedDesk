//! Pure fitting samples, computed by the window's mathematical executor.
use crate::analysis::{Analysis, Drawing, EquationSide};
use crate::camera::Shown;
use crate::eval::Point;
use crate::expr::Var;
/// How wide the plot is, in units of the plane, when a drawing first appears.
const FIRST_WIDTH: f64 = 12.0;
/// How wide the plot is, in units of the plane, when a complex drawing first
/// appears.
const DOMAIN_WIDTH: f64 = 4.0;
/// How far along the axis a curve is looked at when it is first fitted.
const FIRST_REACH: f64 = 10.0;

pub fn fitted(analysis: &Analysis) -> Option<Shown> {
    Fitter { analysis }.fitted()
}

/// Linear interpolation avoiding overflow on opposite-sign extremes while preserving single-FMA
/// rounding on same-sign ends.
pub(crate) fn part_way(from: f64, to: f64, fraction: f64) -> f64 {
    if fraction <= 0.0 {
        return from;
    }
    if fraction >= 1.0 {
        return to;
    }
    let along = if (from < 0.0) == (to < 0.0) {
        (to - from).mul_add(fraction, from)
    } else {
        from.mul_add(1.0 - fraction, to * fraction)
    };
    along.clamp(from.min(to), from.max(to))
}
struct Fitter<'a> {
    analysis: &'a Analysis,
}
impl Fitter<'_> {
    /// Fits a view to the drawing: trims the top/bottom 1/20th of curve values so poles do not
    /// squash the plot, and forces square framing for two-variable equations so circles stay round.
    fn fitted(&self) -> Option<Shown> {
        let drawing = self.analysis.drawing()?;
        let var = match drawing {
            Drawing::Curve(var) | Drawing::Equation(var) | Drawing::Family(var) => var,
            Drawing::Field | Drawing::Contour => return Some(Shown::square(FIRST_WIDTH)),
            Drawing::Path => return self.fitted_to_path(),
            Drawing::Vectors => return Some(Shown::square(FIRST_WIDTH)),
            // The plane near nought, where the roots of unity and the poles
            // of most things typed in `z` are.
            Drawing::Domain => return Some(Shown::square(DOMAIN_WIDTH)),
            Drawing::Escape => return self.fitted_to_escape(),
            Drawing::Orbit(var) => return self.fitted_to_orbit(var),
            Drawing::Cloud => return self.fitted_to_attractor(),
            // Its two names are mostly angles, so a whole turn each way.
            Drawing::Phase => return Some(Shown::square(std::f64::consts::TAU)),
            // A curve through space is looked at by its own camera.
            Drawing::Space | Drawing::Solid => return Some(Shown::square(FIRST_WIDTH)),
        };
        let mut values = Vec::with_capacity(if matches!(drawing, Drawing::Equation(_)) {
            482
        } else {
            241
        });
        for step in 0..=240 {
            crate::work::checkpoint();
            let along = FIRST_REACH * (f64::from(step) / 120.0 - 1.0);
            let at = Point::of(var, along);
            match drawing {
                Drawing::Curve(_) => {
                    let value = self.analysis.sample(at);
                    if value.is_finite() {
                        values.push(value);
                    }
                }
                Drawing::Family(_) => {
                    for index in 0..self.analysis.members.len() {
                        crate::work::checkpoint();
                        let value = self.analysis.member(index, at);
                        if value.is_finite() {
                            values.push(value);
                        }
                    }
                }
                Drawing::Equation(_) => {
                    for side in [EquationSide::Left, EquationSide::Right] {
                        crate::work::checkpoint();
                        let value = self.analysis.side(side, at);
                        if value.is_finite() {
                            values.push(value);
                        }
                    }
                }
                Drawing::Field
                | Drawing::Contour
                | Drawing::Path
                | Drawing::Domain
                | Drawing::Vectors
                | Drawing::Escape
                | Drawing::Orbit(_)
                | Drawing::Cloud
                | Drawing::Phase
                | Drawing::Space
                | Drawing::Solid => unreachable!(),
            }
        }
        if values.is_empty() {
            return Some(Shown::square(FIRST_REACH * 2.0));
        }
        values.sort_by(|left, right| left.partial_cmp(right).expect("finite values"));
        // Diverging families (e.g. Taylor polynomials) blow up in different places, so trimming 1/4
        // from each end (vs 1/20th) with 0.5 margin frames where they agree.
        let (trimmed, margin) = if matches!(drawing, Drawing::Family(_)) {
            (values.len() / 4, 0.5)
        } else {
            (values.len() / 20, 0.08)
        };
        let low = values[trimmed];
        let high = values[values.len() - 1 - trimmed];
        let (low, high) = if high - low < 1e-9 {
            let middle = (low + high) / 2.0;
            (middle - 1.0, middle + 1.0)
        } else {
            let room = (high - low) * margin;
            (low - room, high + room)
        };
        let along = (-FIRST_REACH, FIRST_REACH);
        match var {
            Var::X => Some(Shown::spanning(along, (low, high))),
            Var::Y => Some(Shown::spanning((low, high), along)),
        }
    }

    /// Frames an orbit plot around the parameter span where iterates settle without escaping,
    /// trimming the top and bottom 1/20th of settled values.
    fn fitted_to_orbit(&self, var: Var) -> Option<Shown> {
        let mut reach: Option<(f64, f64)> = None;
        let mut values = Vec::new();
        for step in 0..=240 {
            crate::work::checkpoint();
            let along = FIRST_REACH * (f64::from(step) / 120.0 - 1.0);
            let settled = self.analysis.orbit(along);
            if settled.is_empty() {
                continue;
            }
            reach = Some(reach.map_or((along, along), |(first, last)| {
                (first.min(along), last.max(along))
            }));
            // A few of each, which is plenty to see where they lie.
            values.extend(settled.into_iter().step_by(8));
        }
        let Some((first, last)) = reach else {
            return Some(Shown::square(FIRST_REACH * 2.0));
        };
        values.sort_by(f64::total_cmp);
        let trimmed = values.len() / 20;
        let (low, high) = (values[trimmed], values[values.len() - 1 - trimmed]);
        let (low, high) = if high - low < 1e-9 {
            (low - 1.0, high + 1.0)
        } else {
            let room = (high - low) * 0.08;
            (low - room, high + room)
        };
        let room = ((last - first) * 0.05).max(0.5);
        let along = (first - room, last + room);
        match var {
            Var::X => Some(Shown::spanning(along, (low, high))),
            Var::Y => Some(Shown::spanning((low, high), along)),
        }
    }

    /// A square view of the points an orbit in the plane settles onto, with
    /// the two hundredth furthest out each way left out, so that the steps it
    /// took before it settled do not stretch the view.
    fn fitted_to_attractor(&self) -> Option<Shown> {
        let points = self.analysis.points();
        if points.is_empty() {
            return Some(Shown::square(FIRST_REACH * 2.0));
        }
        let span = |mut parts: Vec<f64>| {
            parts.sort_by(f64::total_cmp);
            let trimmed = parts.len() / 200;
            let (low, high) = (parts[trimmed], parts[parts.len() - 1 - trimmed]);
            if high - low < 1e-9 {
                (low - 1.0, high + 1.0)
            } else {
                let room = (high - low) * 0.08;
                (low - room, high + room)
            }
        };
        Some(Shown::square_around(
            span(points.iter().map(|point| point.re).collect()),
            span(points.iter().map(|point| point.im).collect()),
        ))
    }

    /// A square view of the points that never run away — a Mandelbrot or a
    /// filled Julia set — with a margin of the bands around them. Where every
    /// point runs away, the slowest quarter stands in for them.
    fn fitted_to_escape(&self) -> Option<Shown> {
        const ACROSS: i32 = 41;
        const REACH: f64 = 3.0;
        let mut slowest = Vec::new();
        let mut staying = Vec::new();
        for row in 0..ACROSS {
            crate::work::checkpoint();
            for column in 0..ACROSS {
                crate::work::checkpoint();
                let x = REACH * (2.0 * f64::from(column) / f64::from(ACROSS - 1) - 1.0);
                let y = REACH * (2.0 * f64::from(row) / f64::from(ACROSS - 1) - 1.0);
                let steps = self.analysis.sample(Point::at(x, y));
                if steps.is_nan() {
                    staying.push((x, y));
                } else {
                    slowest.push((steps, x, y));
                }
            }
        }
        if staying.is_empty() {
            slowest.sort_by(|left, right| right.0.total_cmp(&left.0));
            slowest.truncate(slowest.len() / 4);
            staying = slowest.iter().map(|(_, x, y)| (*x, *y)).collect();
        }
        let Some(&(first_x, first_y)) = staying.first() else {
            return Some(Shown::square(2.0 * REACH));
        };
        let (mut left, mut right, mut bottom, mut top) = (first_x, first_x, first_y, first_y);
        for (x, y) in staying {
            crate::work::checkpoint();
            left = left.min(x);
            right = right.max(x);
            bottom = bottom.min(y);
            top = top.max(y);
        }
        let cell = 2.0 * REACH / f64::from(ACROSS - 1);
        let room = cell + 0.1 * (right - left).max(top - bottom);
        Some(Shown::square_around(
            (left - room, right + room),
            (bottom - room, top + room),
        ))
    }

    /// A square view with the whole track of a path in it — less the
    /// furthest fiftieth each way, so that a path that runs off to infinity
    /// now and then does not shrink the rest of it to a dot.
    fn fitted_to_path(&self) -> Option<Shown> {
        const STEPS: u32 = 600;
        let (from, to) = self.analysis.path_range()?;
        let mut across = Vec::with_capacity(STEPS as usize + 1);
        let mut up = Vec::with_capacity(STEPS as usize + 1);
        for step in 0..=STEPS {
            crate::work::checkpoint();
            let t = part_way(from, to, f64::from(step) / f64::from(STEPS));
            let (x, y) = self.analysis.trace(t);
            if x.is_finite() && y.is_finite() {
                across.push(x);
                up.push(y);
            }
        }
        if across.is_empty() {
            return Some(Shown::square(FIRST_WIDTH));
        }
        let range = |values: &mut Vec<f64>| {
            values.sort_by(|left, right| left.partial_cmp(right).expect("finite values"));
            let low = values[values.len() / 50];
            let high = values[values.len() - 1 - values.len() / 50];
            let room = ((high - low) * 0.08).max(0.5);
            (low - room, high + room)
        };
        Some(Shown::square_around(range(&mut across), range(&mut up)))
    }
}

#[cfg(test)]
mod tests {
    use super::{fitted, part_way, FIRST_WIDTH};
    use crate::test_support::{analyse, assert_rel_lt};

    const ENDS: [(f64, f64); 12] = [
        (0.0, 0.0),
        (3.0, 3.0),
        (1.0, 2.0),
        (-7.5, -0.25),
        (0.0, f64::MAX),
        (-f64::MAX, 0.0),
        (-1e308, 1e308),
        (-f64::MAX, f64::MAX),
        (-1.0, f64::MAX),
        (-f64::MAX, 1e-300),
        (-5e-324, 5e-324),
        (f64::MIN_POSITIVE / 4.0, f64::MIN_POSITIVE),
    ];

    #[test]
    fn a_point_part_way_between_two_ends_is_a_number_between_them() {
        // The grids the fit and the drawing step `t` along, and a fixed
        // spread of fractions besides.
        let grids = [2, 600, 1_500];
        let mut fractions: Vec<f64> = (0u32..=1_000)
            .map(|bits| f64::from(bits.wrapping_mul(2_654_435_761) % 1_000_000) / 1e6)
            .collect();
        fractions.extend([0.5, f64::EPSILON, 1.0 - f64::EPSILON, 1.0]);
        for (from, to) in ENDS {
            assert_eq!(part_way(from, to, 0.0).to_bits(), from.to_bits());
            assert_eq!(part_way(from, to, 1.0).to_bits(), to.to_bits());
            for &fraction in &fractions {
                let at = part_way(from, to, fraction);
                assert!(
                    at.is_finite() && from <= at && at <= to,
                    "{fraction} of the way from {from} to {to} is {at}"
                );
            }
            for steps in grids {
                let mut last = from;
                for step in 0..=steps {
                    let at = part_way(from, to, f64::from(step) / f64::from(steps));
                    assert!(
                        at.is_finite() && last <= at && at <= to,
                        "step {step} of {steps} from {from} to {to} is {at}, after {last}"
                    );
                    last = at;
                }
                assert_eq!(last.to_bits(), to.to_bits());
            }
        }
        assert_eq!(part_way(-f64::MAX, f64::MAX, 0.5), 0.0);
        assert_rel_lt(part_way(-1e308, 1e308, 0.75), 5e307, 1e-15);
        // Ends on one side keep the fused step they always took.
        assert_eq!(part_way(1.0, 2.0, 0.3), 1.0_f64.mul_add(0.3, 1.0));
    }

    #[test]
    fn a_path_with_far_ends_on_either_side_of_nought_is_fitted_to_its_track() {
        // `t` from -1e308 to 1e308 is too far across to subtract, but the
        // track it scales down to runs from -1 to 1 like an ordinary one.
        let far = fitted(&analyse("(t/1e308, 0), -1e308 <= t <= 1e308"))
            .expect("a path has a view")
            .whole;
        let near = fitted(&analyse("(t, 0), -1 <= t <= 1"))
            .expect("a path has a view")
            .whole;
        assert!(
            (far.x - near.x).abs() < 1e-9
                && (far.y - near.y).abs() < 1e-9
                && (far.width - near.width).abs() < 1e-9
                && (far.height - near.height).abs() < 1e-9,
            "{far:?} frames the track as {near:?} does"
        );
        assert!(
            far.width < FIRST_WIDTH / 2.0,
            "{far:?} is not the first view"
        );
    }

    #[test]
    fn a_path_that_is_nowhere_is_still_given_the_first_view() {
        let shown = fitted(&analyse("(sqrt(t), 0), -2 <= t <= -1")).expect("a path has a view");
        assert!(
            (shown.whole.width - FIRST_WIDTH).abs() < 1e-9
                && (shown.whole.height - FIRST_WIDTH).abs() < 1e-9,
            "{:?}",
            shown.whole
        );
    }
}
