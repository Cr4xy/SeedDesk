//! Qualified numerical root discovery and candidate refinement.

use super::{nearest, settle, Solution, MOST_SHOWN};

type Sample = (f64, f64);

const NEAR: f64 = 100.0;
const NEAR_STEPS: usize = 20_000;
const FAR: f64 = 100_000.0;
const FAR_STEPS: usize = 8_000;
/// The outward walk in decades keeps the existing sampling resolutions.
const DECADES: i32 = 12;
const PER_DECADE: usize = 16;

/// Refinement is successful only at an evaluated zero or a floating-point cell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum BracketResult {
    ExactZero(f64),
    Adjacent { low: f64, high: f64 },
    Exhausted,
    Invalid,
}

struct Refined {
    result: BracketResult,
    samples: [Sample; 2],
}

/// Halving may traverse the whole normal exponent extent, the subnormal
/// extent, and then a significand. The extra two steps cover the initial
/// interval spanning both signs and final adjacency observation.
const BISECTION_LIMIT: usize = f64::MAX_EXP as usize
    + (f64::MANTISSA_DIGITS as i32 - f64::MIN_EXP) as usize
    + f64::MANTISSA_DIGITS as usize
    + 2;

fn opposite_signs(left: f64, right: f64) -> bool {
    left.is_finite()
        && right.is_finite()
        && left != 0.0
        && right != 0.0
        && left.is_sign_negative() != right.is_sign_negative()
}

/// An arithmetic midpoint without overflowing either a sum or a difference.
fn midpoint(low: f64, high: f64) -> f64 {
    if low.is_sign_negative() != high.is_sign_negative() {
        low * 0.5 + high * 0.5
    } else {
        (high - low).mul_add(0.5, low)
    }
}

fn sample_at(f: impl Fn(f64) -> f64, at: f64, cached: &[Sample]) -> f64 {
    if let Some(sample) = cached
        .iter()
        .find(|sample| sample.0.to_bits() == at.to_bits())
    {
        return sample.1;
    }
    crate::work::checkpoint();
    f(at)
}

#[cfg(test)]
pub(super) fn bisect(f: impl Fn(f64) -> f64, low: f64, high: f64) -> BracketResult {
    if !(low.is_finite() && high.is_finite() && low < high) {
        return BracketResult::Invalid;
    }
    let at_low = sample_at(&f, low, &[]);
    let at_high = sample_at(&f, high, &[]);
    refine(&f, (low, at_low), (high, at_high), BISECTION_LIMIT).result
}

/// Keep endpoint evaluations with the result so neither candidate selection
/// nor acceptance has to evaluate a retained coordinate again.
fn refine(f: impl Fn(f64) -> f64, mut low: Sample, mut high: Sample, limit: usize) -> Refined {
    let finish = |result, low, high| Refined {
        result,
        samples: [low, high],
    };
    if !(low.0.is_finite()
        && high.0.is_finite()
        && low.0 < high.0
        && low.1.is_finite()
        && high.1.is_finite())
    {
        return finish(BracketResult::Invalid, low, high);
    }
    if low.1 == 0.0 {
        return finish(BracketResult::ExactZero(low.0), low, high);
    }
    if high.1 == 0.0 {
        return finish(BracketResult::ExactZero(high.0), low, high);
    }
    if !opposite_signs(low.1, high.1) {
        return finish(BracketResult::Invalid, low, high);
    }
    // Preserve the explicit-origin probe, including an exact zero that an
    // asymmetric bracket's arithmetic midpoints might never sample.
    let origin = if low.0 <= 0.0 && high.0 >= 0.0 {
        let value = sample_at(&f, 0.0, &[low, high]);
        if value == 0.0 {
            return finish(BracketResult::ExactZero(0.0), low, high);
        }
        if !value.is_finite() {
            return finish(BracketResult::Invalid, low, high);
        }
        Some((0.0, value))
    } else {
        None
    };
    for _ in 0..limit {
        crate::work::checkpoint();
        if low.0.next_up() >= high.0 {
            return finish(
                BracketResult::Adjacent {
                    low: low.0,
                    high: high.0,
                },
                low,
                high,
            );
        }
        let middle = midpoint(low.0, high.0);
        if !(low.0 < middle && middle < high.0) {
            return finish(BracketResult::Invalid, low, high);
        }
        let at_middle = sample_at(&f, middle, origin.as_slice());
        if !at_middle.is_finite() {
            return finish(BracketResult::Invalid, low, high);
        }
        if at_middle == 0.0 {
            return finish(BracketResult::ExactZero(middle), low, high);
        }
        if opposite_signs(low.1, at_middle) {
            high = (middle, at_middle);
        } else {
            low = (middle, at_middle);
        }
    }
    finish(BracketResult::Exhausted, low, high)
}

/// Solve by walking the number line, for everything that is not a fraction of
/// two polynomials.
pub fn from_search(f: impl Fn(f64) -> f64) -> Solution {
    if holds_at_checked_values(|value| (f(value), 0.0)) {
        return Solution::CheckedValues;
    }
    search_walk(f, None)
}

/// Noise-safe numerical search that filters rounding-noise phantom roots using
/// sound interval enclosures and detects genuine continuous zero stretches
/// (e.g. `|sin(x)| = sin(x)`), verified against underflow via high-precision balls.
pub(super) fn from_search_checked(
    statement: &crate::expr::Statement,
    var: crate::expr::Var,
    angle: crate::eval::Angle,
) -> Solution {
    let f = |value: f64| super::difference(statement, crate::eval::Point::of(var, value), angle);
    let left = &statement.left;
    let right = statement.right.as_ref();
    let check_overlap = |at: f64| -> Option<bool> {
        super::interval::sides_overlap_at(left, right, crate::eval::Point::of(var, at), angle)
    };
    let confirm_flat = |at: f64| -> bool {
        super::ball::compare_point_real(left, right, var, at, angle)
            == super::ball::BallComparison::AgreesTight
    };
    let can_hold_on_intervals = super::interval::has_non_analytic_op(left)
        || right.is_some_and(super::interval::has_non_analytic_op)
        || super::interval::has_splitting_construct(left)
        || right.is_some_and(super::interval::has_splitting_construct);
    search_walk(
        f,
        Some(NoiseGuard {
            overlap: &check_overlap,
            confirm_flat: &confirm_flat,
            can_hold_on_intervals,
        }),
    )
}

#[derive(Clone, Copy)]
struct NoiseGuard<'a> {
    overlap: &'a dyn Fn(f64) -> Option<bool>,
    confirm_flat: &'a dyn Fn(f64) -> bool,
    can_hold_on_intervals: bool,
}

fn search_walk(f: impl Fn(f64) -> f64, guard: Option<NoiseGuard<'_>>) -> Solution {
    // Walk outward alternating sides so periodic functions do not exhaust the cap on one side
    // first.
    let mut radii: Vec<f64> = paces(0.0, NEAR, NEAR_STEPS / 2)
        .chain(paces(0.0, FAR, FAR_STEPS / 2))
        .chain(decades(1.0))
        .collect();
    radii.sort_by(f64::total_cmp);
    radii.dedup();
    let mut values = Vec::new();
    if f(0.0) == 0.0 && f(-1e-6) != 0.0 && f(1e-6) != 0.0 {
        let noise = guard.is_some_and(|g| {
            (g.overlap)(-1e-4) == Some(true)
                && (g.overlap)(1e-4) == Some(true)
                && (g.overlap)(-7.31e-4) == Some(true)
                && (g.overlap)(7.31e-4) == Some(true)
                && (g.confirm_flat)(-7.31e-4)
                && (g.confirm_flat)(7.31e-4)
        });
        if !noise {
            values.push(0.0);
        }
    }
    let (mut positive, mut negative) = (Walk::default(), Walk::default());
    let mut reach = 0.0;
    let mut confirmed_flat_stretch = false;
    for radius in radii {
        crate::work::checkpoint();
        if values.len() >= MOST_FOUND {
            break;
        }
        positive.visit_guarded(&f, radius, &mut values, guard, &mut confirmed_flat_stretch);
        negative.visit_guarded(&f, -radius, &mut values, guard, &mut confirmed_flat_stretch);
        if confirmed_flat_stretch {
            return Solution::OnIntervals;
        }
        reach = radius;
    }
    let values = settle(values);
    let more = values.len() > MOST_SHOWN;
    Solution::Values {
        values: nearest(values, MOST_SHOWN),
        complete: false,
        searched: Some((-reach, reach)),
        more,
    }
}

/// Finds all roots visible in [from, to] for plotting (unlike the answer line's few nearest zero);
/// sees at most one crossing per pace, so results never exceed steps.
pub fn between(f: impl Fn(f64) -> f64, from: f64, to: f64, steps: usize) -> Vec<f64> {
    if !(from.is_finite() && to.is_finite() && from < to) {
        return Vec::new();
    }
    let mut values = Vec::new();
    walk(&f, paces(from, to, steps), &mut values, usize::MAX);
    let mut values = settle(values);
    values.retain(|value| (from..=to).contains(value));
    values
}

fn paces(from: f64, to: f64, steps: usize) -> impl Iterator<Item = f64> {
    let width = (to - from) / steps as f64;
    (0..=steps).map(move |step| width.mul_add(step as f64, from))
}

fn decades(sign: f64) -> impl Iterator<Item = f64> {
    let steps = 2 * DECADES as usize * PER_DECADE;
    (0..=steps).map(move |step| {
        let power = step as f64 / PER_DECADE as f64 - f64::from(DECADES);
        sign * 10.0_f64.powf(power)
    })
}

/// Sampled agreement can describe a numerical result, never prove an
/// identity. Compare the residual to the sides themselves, so scaling a
/// nonzero function down does not turn its equation into an identity.
pub(super) fn holds_at_checked_values(sides: impl Fn(f64) -> (f64, f64)) -> bool {
    let mut looked = 0;
    for step in -20..=20 {
        crate::work::checkpoint();
        let at = f64::from(step) * 0.913_997_1 + 0.117_31;
        let (left, right) = sides(at);
        if !(left.is_finite() && right.is_finite()) {
            continue;
        }
        let scale = left.abs().max(right.abs());
        if (left - right).abs() > 32.0 * f64::EPSILON * scale {
            return false;
        }
        looked += 1;
    }
    looked > 8
}

/// The most values one walk collects before it stops looking. Eight are
/// shown, and the ones shown are the ones nearest zero, so the rest are only
/// there to be chosen between.
const MOST_FOUND: usize = MOST_SHOWN * 8;
/// Cap on dip refinements per walk: each dip costs ~100 extra evaluations, and oscillating
/// non-solutions like sin x = 2 dip between every pace.
const MOST_DIPS: usize = 48;
/// How far a dip has to fall below the paces either side of it before it is
/// worth closing in on, and how far below them it has to have fallen
/// afterwards to be a place the difference really reaches zero.
const WORTH_A_LOOK: f64 = 1e-3;
const TOUCHING: f64 = 1e-9;

fn walk(
    f: impl Fn(f64) -> f64,
    places: impl Iterator<Item = f64>,
    found: &mut Vec<f64>,
    most: usize,
) {
    let mut walk = Walk::default();
    for at in places {
        crate::work::checkpoint();
        if found.len() >= most {
            return;
        }
        walk.visit(&f, at, found);
    }
}

#[derive(Default)]
struct Walk {
    before: Option<(f64, f64)>,
    here: Option<(f64, f64)>,
    dips: usize,
    flat_run: usize,
    flat_start: Option<f64>,
}

impl Walk {
    fn visit(&mut self, f: impl Fn(f64) -> f64, at: f64, found: &mut Vec<f64>) {
        let mut ignored = false;
        self.visit_guarded(f, at, found, None, &mut ignored);
    }

    fn visit_guarded(
        &mut self,
        f: impl Fn(f64) -> f64,
        at: f64,
        found: &mut Vec<f64>,
        guard: Option<NoiseGuard<'_>>,
        confirmed_flat: &mut bool,
    ) {
        let now = (at, f(at));
        // Track continuous zero/noise-level stretches inside the NEAR band.
        // Only equations with non-analytic or splitting constructs can legitimately
        // hold on a proper open interval without holding globally.
        if let Some(g) = guard {
            if g.can_hold_on_intervals
                && at.abs() <= NEAR
                && now.1.is_finite()
                && now.1.abs() <= 1e-11
            {
                if (g.overlap)(at) == Some(true) {
                    if self.flat_run == 0 {
                        self.flat_start = Some(at);
                    }
                    self.flat_run += 1;
                    if self.flat_run >= 12 {
                        if let Some(start) = self.flat_start {
                            if (at - start).abs() > 1e-3 {
                                let mid = 0.5 * (start + at);
                                if (g.confirm_flat)(mid)
                                    && (g.confirm_flat)(0.75 * start + 0.25 * at)
                                    && (g.confirm_flat)(0.25 * start + 0.75 * at)
                                {
                                    *confirmed_flat = true;
                                    return;
                                }
                                // Refuted by high-precision ball; reset so we do not re-test every pace.
                                self.flat_run = 0;
                                self.flat_start = None;
                            }
                        }
                    }
                } else {
                    self.flat_run = 0;
                    self.flat_start = None;
                }
            } else {
                self.flat_run = 0;
                self.flat_start = None;
            }
        }
        let prev_len = found.len();
        if let Some(last) = self.here {
            crossing(&f, last, now, found);
        }
        if let (Some(first), Some(last)) = (self.before, self.here) {
            if touching(&f, first, last, now, found, self.dips) {
                self.dips += 1;
            }
        }
        // Filter out rounding-noise phantom roots whose shoulders overlap zero in
        // BOTH binary64 interval bounds AND 512-bit tight ball arithmetic (preserves
        // genuine high-order flat roots like `cos(x) - 1 + x^2/2 - x^4/24 = 0`).
        if let Some(g) = guard {
            if found.len() > prev_len {
                let mut kept = prev_len;
                for idx in prev_len..found.len() {
                    let root = found[idx];
                    let d1 = 1e-4 * (1.0 + root.abs());
                    let d2 = 7.31e-4 * (1.0 + root.abs());
                    let is_noise = (g.overlap)(root - d1) == Some(true)
                        && (g.overlap)(root + d1) == Some(true)
                        && (g.overlap)(root - d2) == Some(true)
                        && (g.overlap)(root + d2) == Some(true)
                        && (g.confirm_flat)(root - d2)
                        && (g.confirm_flat)(root + d2);
                    if !is_noise {
                        found[kept] = root;
                        kept += 1;
                    }
                }
                found.truncate(kept);
            }
        }
        self.before = self.here;
        self.here = Some(now);
    }
}

/// Refines a sign change between neighbouring paces, sorting them first because negative-side
/// decade walks run downwards and reversed bounds fail.
fn crossing(f: impl Fn(f64) -> f64, low: (f64, f64), high: (f64, f64), found: &mut Vec<f64>) {
    let (low, high) = if low.0 <= high.0 {
        (low, high)
    } else {
        (high, low)
    };
    if !opposite_signs(low.1, high.1) {
        return;
    }
    let refined = refine(&f, low, high, BISECTION_LIMIT);
    let candidate = match refined.result {
        BracketResult::ExactZero(root) => (root, 0.0),
        BracketResult::Adjacent { low, high } => {
            let [left, right] = refined.samples;
            if left.1.abs() <= right.1.abs() {
                (low, left.1)
            } else {
                (high, right.1)
            }
        }
        BracketResult::Exhausted | BracketResult::Invalid => return,
    };
    if is_a_root(&f, candidate, [low, high], 1e-6, &refined.samples) {
        found.push(candidate.0);
    }
}

/// Detects tangent roots without sign changes (e.g. sin x = 1) via parabolic dip estimation, using
/// a relative post-check to tell (x - r)^2 zeros from flat near-misses like gamma dips between
/// poles. Returns whether refinement ran (counted against the dip budget).
pub(super) fn touching(
    f: impl Fn(f64) -> f64,
    before: (f64, f64),
    here: (f64, f64),
    after: (f64, f64),
    found: &mut Vec<f64>,
    dips: usize,
) -> bool {
    // The two outer places in the order the line has them, for the same
    // reason [`crossing`] puts its two in order.
    let (before, after) = if before.0 <= after.0 {
        (before, after)
    } else {
        (after, before)
    };
    if !(before.1.is_finite() && here.1.is_finite() && after.1.is_finite()) {
        return false;
    }
    if here.1 == 0.0 {
        // Ignore runs of underflowed exact zeros (like e^x for very negative x).
        if before.1 != 0.0 && after.1 != 0.0 {
            found.push(here.0);
        }
        return false;
    }
    // A dip with a sign change in it is a crossing, and has been closed in on
    // as one already.
    if opposite_signs(before.1, here.1) || opposite_signs(here.1, after.1) {
        return false;
    }
    let outside = before.1.abs().min(after.1.abs());
    if here.1.abs() >= outside || dips >= MOST_DIPS {
        return false;
    }
    let Some(depth) = dip_depth(before, here, after) else {
        return false;
    };
    if depth.abs() > WORTH_A_LOOK * outside {
        return false;
    }
    let root = low_point(&f, before.0, after.0);
    let at_root = sample_at(&f, root, &[before, here, after]);
    if at_root.abs() <= TOUCHING * outside
        && is_a_root(&f, (root, at_root), [before, after], TOUCHING, &[here])
    {
        found.push(root);
    }
    true
}

/// How close to zero the parabola through three places comes between them,
/// when it turns between them at all.
fn dip_depth(before: (f64, f64), here: (f64, f64), after: (f64, f64)) -> Option<f64> {
    let first = (here.1 - before.1) / (here.0 - before.0);
    let second = (after.1 - here.1) / (after.0 - here.0);
    let curve = (second - first) / (after.0 - before.0);
    if curve == 0.0 || !curve.is_finite() {
        return None;
    }
    let at = 0.5 * (before.0 + here.0) - first / (2.0 * curve);
    if !(before.0 < at && at < after.0) {
        return None;
    }
    Some(curve.mul_add(
        (at - before.0) * (at - here.0),
        first.mul_add(at - before.0, before.1),
    ))
}

/// Close in on the lowest the difference gets between two places, by golden
/// section: every step throws away the part of the range the lowest point is
/// not in, and asks for one new value to do it.
pub(super) fn low_point(f: impl Fn(f64) -> f64, from: f64, to: f64) -> f64 {
    /// How far into a range the first of the two places inside it stands.
    const GOLDEN: f64 = 0.381_966_011_250_105_2;
    if from <= 0.0 && to >= 0.0 && f(0.0) == 0.0 {
        return 0.0;
    }
    let (mut low, mut high) = (from, to);
    let mut left = (high - low).mul_add(GOLDEN, low);
    let mut right = high - (high - low) * GOLDEN;
    let (mut at_left, mut at_right) = (f(left).abs(), f(right).abs());
    for _ in 0..100 {
        crate::work::checkpoint();
        if high - low <= f64::EPSILON * 4.0 * (1.0 + low.abs()) {
            break;
        }
        if at_left <= at_right {
            high = right;
            right = left;
            at_right = at_left;
            left = (high - low).mul_add(GOLDEN, low);
            at_left = f(left).abs();
        } else {
            low = left;
            left = right;
            at_left = at_right;
            right = high - (high - low) * GOLDEN;
            at_right = f(right).abs();
        }
    }
    0.5 * (low + high)
}

/// Distinguishes true roots from sign-changing poles: rejects large values (e.g. 1/x at 0) and
/// requires the candidate to be smaller than its neighbours (rejects poles where values are tiny
/// everywhere, e.g. factorial at negative integers).
fn is_a_root(
    f: impl Fn(f64) -> f64,
    candidate: Sample,
    outer: [Sample; 2],
    relative_cutoff: f64,
    retained: &[Sample],
) -> bool {
    let (root, residual) = candidate;
    let here = residual.abs();
    // Keep the legacy cutoff, operation order and neighborhood rule intact.
    // An accepted candidate never pays for or depends on the relative rescue.
    let reach = 1e-6 * (1.0 + root.abs());
    if here.is_nan() {
        return false;
    }
    if here <= reach {
        crate::work::checkpoint();
        let before = f(root - reach).abs();
        crate::work::checkpoint();
        let after = f(root + reach).abs();
        if !before.is_finite() || !after.is_finite() {
            return true;
        }
        return here <= before.min(after);
    }
    if !(root.is_finite() && here.is_finite() && here > 0.0) {
        return false;
    }
    if outer.iter().any(|sample| !sample.1.is_finite()) {
        return false;
    }
    let outside = outer[0].1.abs().min(outer[1].1.abs());
    if !(outside.is_finite() && outside > 0.0 && here < outside) || here / outside > relative_cutoff
    {
        return false;
    }
    let (before, after) = (root - reach, root + reach);
    if !(before.is_finite() && after.is_finite() && before < root && root < after) {
        return false;
    }
    let cached = [candidate, outer[0], outer[1]];
    let shoulder = |at: f64| {
        if let Some(sample) = retained
            .iter()
            .find(|sample| sample.0.to_bits() == at.to_bits())
        {
            sample.1
        } else {
            sample_at(&f, at, &cached)
        }
    };
    let (before, after) = (shoulder(before).abs(), shoulder(after).abs());
    if !(before.is_finite() && after.is_finite() && before > 0.0 && after > 0.0) {
        return false;
    }
    let local = before.min(after);
    here < local && here / local <= 1e-6
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::assert_cancelled;
    use std::cell::Cell;

    fn check_root(
        f: impl Fn(f64) -> f64,
        point: (f64, f64),
        shoulders: [(f64, f64); 2],
        tolerance: f64,
    ) -> bool {
        is_a_root(f, point, shoulders, tolerance, &[])
    }

    #[test]
    fn finite_nonzero_signs_do_not_depend_on_a_representable_product() {
        assert!(opposite_signs(-1e-200, 1e-200));
        assert!(opposite_signs(-f64::MAX, f64::MAX));
        for unusable in [0.0, -0.0, f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            assert!(!opposite_signs(unusable, 1.0));
            assert!(!opposite_signs(-1.0, unusable));
        }
        assert!(!opposite_signs(-1e-200, -1e-200));
    }

    #[test]
    fn bisection_reports_evaluated_zeros_including_endpoints_and_the_origin() {
        assert_eq!(bisect(|x| x, -0.1, 0.2), BracketResult::ExactZero(0.0));
        assert_eq!(bisect(|x| x - 1.0, 1.0, 2.0), BracketResult::ExactZero(1.0));
        assert_eq!(bisect(|x| x - 2.0, 1.0, 2.0), BracketResult::ExactZero(2.0));
    }

    #[test]
    fn adjacent_endpoints_are_a_distinct_result() {
        let low = 1.0_f64;
        let high = low.next_up();
        assert_eq!(
            bisect(|x| if x == low { -1.0 } else { 1.0 }, low, high),
            BracketResult::Adjacent { low, high }
        );
    }

    #[test]
    fn midpoints_stay_inside_extreme_finite_ranges() {
        for (low, high) in [
            (f64::MAX / 2.0, f64::MAX),
            (-f64::MAX, -f64::MAX / 2.0),
            (-f64::MAX, f64::MAX),
        ] {
            let middle = midpoint(low, high);
            assert!(middle.is_finite() && low < middle && middle < high);
        }
        let root = midpoint(f64::MAX / 2.0, f64::MAX);
        assert_eq!(
            bisect(|x| x - root, f64::MAX / 2.0, f64::MAX),
            BracketResult::ExactZero(root)
        );
    }

    #[test]
    fn refinement_crosses_the_finite_exponent_span_into_subnormals() {
        let tiny = f64::from_bits(1);
        let calls = Cell::new(0);
        let result = bisect(
            |x| {
                calls.set(calls.get() + 1);
                if x <= tiny {
                    -tiny
                } else {
                    tiny
                }
            },
            -f64::MAX,
            f64::MAX,
        );
        assert_eq!(
            result,
            BracketResult::Adjacent {
                low: tiny,
                high: tiny.next_up(),
            }
        );
        assert!(calls.get() > 100);
        assert!(calls.get() <= BISECTION_LIMIT + 3);
    }

    #[test]
    fn exhausted_or_invalid_refinement_never_supplies_an_approximation() {
        let result = refine(
            |x| if x < 0.37 { -1.0 } else { 1.0 },
            (0.0, -1.0),
            (1.0, 1.0),
            1,
        );
        assert_eq!(result.result, BracketResult::Exhausted);
        assert_eq!(bisect(|x| x, 2.0, 1.0), BracketResult::Invalid);
        assert_eq!(bisect(|_| 1.0, 1.0, 2.0), BracketResult::Invalid);
        assert_eq!(
            bisect(|x| x, f64::NEG_INFINITY, 1.0),
            BracketResult::Invalid
        );
        assert_eq!(
            bisect(|x| if x == 1.5 { f64::NAN } else { x - 1.5 }, 1.0, 2.0),
            BracketResult::Invalid
        );
    }

    #[test]
    fn extended_refinement_keeps_cooperative_cancellation() {
        assert_cancelled(8, || {
            bisect(|x| if x < 0.37 { -1.0 } else { 1.0 }, -f64::MAX, f64::MAX)
        });
    }

    fn legacy_is_a_root(f: impl Fn(f64) -> f64, root: f64) -> bool {
        let here = f(root).abs();
        if here.is_nan() || here > 1e-6 * (1.0 + root.abs()) {
            return false;
        }
        let reach = 1e-6 * (1.0 + root.abs());
        let before = f(root - reach).abs();
        let after = f(root + reach).abs();
        if !before.is_finite() || !after.is_finite() {
            return true;
        }
        here <= before.min(after)
    }

    #[test]
    fn legacy_neighborhood_outcomes_are_preserved_without_relative_evidence() {
        for (root, here, before, after) in [
            (0.0_f64, 1e-8, 1e-7, 1e-7),
            (0.0, 1e-8, 1e-9, 1e-7),
            (0.0, 1e-8, f64::INFINITY, 0.0),
            (0.0, 1e-8, f64::NAN, 0.0),
            (0.0, 0.0, 0.0, 0.0),
            (1e200, 1e190, 1e191, 1e191),
            (0.0, 1.0, 1e20, 1e20),
        ] {
            let f = |at: f64| {
                if at.to_bits() == root.to_bits() {
                    here
                } else if at < root {
                    before
                } else {
                    after
                }
            };
            assert_eq!(
                check_root(f, (root, here), [(-1.0, f64::NAN), (1.0, f64::NAN)], 1e-6),
                legacy_is_a_root(f, root),
            );
        }
    }

    #[test]
    fn legacy_acceptance_uses_exactly_the_original_two_shoulder_samples() {
        let calls = Cell::new(0);
        assert!(check_root(
            |_| {
                calls.set(calls.get() + 1);
                f64::INFINITY
            },
            (0.0, 1e-8),
            [(-1.0, f64::NAN), (1.0, f64::NAN)],
            TOUCHING,
        ));
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn relative_rescue_checks_original_shoulders_before_sampling_new_ones() {
        let calls = Cell::new(0);
        let f = |_| {
            calls.set(calls.get() + 1);
            1e100
        };
        assert!(!check_root(f, (0.0, 1e5), [(-1.0, 1e8), (1.0, 1e8)], 1e-6));
        assert_eq!(calls.get(), 0);
        assert!(check_root(f, (0.0, 1e5), [(-1.0, 1e12), (1.0, 1e12)], 1e-6));
        assert_eq!(calls.get(), 2);
        calls.set(0);
        assert!(!check_root(
            f,
            (0.0, 1e5),
            [(-1.0, 1e12), (1.0, 1e12)],
            TOUCHING
        ));
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn rescue_reuses_only_exact_coordinate_samples() {
        assert!(check_root(
            |_| panic!("retained shoulders must be reused"),
            (0.0, 1e5),
            [(-1e-6, 1e20), (1e-6, 1e20)],
            1e-6,
        ));
        let calls = Cell::new(0);
        let value = sample_at(
            |_| {
                calls.set(calls.get() + 1);
                2.0
            },
            0.0,
            &[(-0.0, 1.0)],
        );
        assert_eq!(value, 2.0);
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn unusable_rescue_evidence_and_flat_minima_are_not_roots() {
        let wide = [(-1.0, 1e20), (1.0, 1e20)];
        for shoulder in [0.0, 1e5, 1e10, f64::NAN, f64::INFINITY] {
            assert!(!check_root(|_| shoulder, (0.0, 1e5), wide, 1e-6));
        }
        for residual in [f64::NAN, f64::INFINITY] {
            assert!(!check_root(
                |_| panic!("unusable candidates must not sample shoulders"),
                (0.0, residual),
                wide,
                1e-6,
            ));
        }
        for outside in [0.0, f64::NAN, f64::INFINITY] {
            assert!(!check_root(
                |_| panic!("unusable coarse evidence must fail first"),
                (0.0, 1e5),
                [(-1.0, outside), (1.0, 1e20)],
                1e-6,
            ));
        }
        assert!(!check_root(
            |_| panic!("nonfinite shoulder coordinates must fail first"),
            (f64::MAX, 1e305),
            [(-1.0, 1e308), (1.0, 1e308)],
            1e-6,
        ));
    }

    #[test]
    fn large_finite_scales_preserve_the_exponential_crossing() {
        let expected = 5.0_f64.ln();
        for scale in [1.0, 1e100, 1e200] {
            let roots = between(|x| scale * (x.exp() - 5.0), 1.0, 2.0, 1);
            assert_eq!(roots.len(), 1, "scale {scale}");
            assert!((roots[0] - expected).abs() <= 4.0 * f64::EPSILON * expected);
            assert!((roots[0].exp() - 5.0).abs() <= 8.0 * f64::EPSILON * 5.0);
        }
    }

    #[test]
    fn tiny_crossings_work_in_both_walk_directions() {
        let f = |x: f64| 1e-200 * (x - 0.37).sin();
        let roots = between(f, 0.0, 1.0, 1);
        assert_eq!(roots, vec![0.37]);
        let mut reversed = Vec::new();
        crossing(f, (1.0, f(1.0)), (0.0, f(0.0)), &mut reversed);
        assert_eq!(reversed, roots);
        assert!(!touching(
            |_| panic!("a tiny crossing must not be refined again as a dip"),
            (-1.0, 1e-200),
            (0.0, -1e-201),
            (1.0, 1e-200),
            &mut Vec::new(),
            0,
        ));
    }

    #[test]
    fn large_scaled_touching_roots_keep_the_existing_dip_path() {
        for scale in [1.0, 1e100] {
            let roots = between(|x| scale * (x - 0.37).powi(2), 0.0, 1.0, 10);
            assert_eq!(roots.len(), 1, "scale {scale}");
            assert!((roots[0] - 0.37).abs() <= 8.0 * f64::EPSILON);
        }
        assert!(!touching(
            |_| panic!("the existing dip budget must prevent refinement"),
            (0.0, 0.37_f64.powi(2)),
            (0.4, 0.03_f64.powi(2)),
            (1.0, 0.63_f64.powi(2)),
            &mut Vec::new(),
            MOST_DIPS,
        ));
    }

    #[test]
    fn poles_nonzero_minima_and_exact_zero_plateaus_stay_unreported() {
        for scale in [1.0, 1e100, 1e-200] {
            assert!(between(|x| scale / (x - 0.37), 0.0, 1.0, 1).is_empty());
            assert!(between(|x| scale * ((x - 0.37).powi(2) + 1e-5), 0.0, 1.0, 4).is_empty());
        }
        assert!(between(
            |x| if (0.25..=0.75).contains(&x) { 0.0 } else { 1.0 },
            0.0,
            1.0,
            4
        )
        .is_empty());
    }
}
