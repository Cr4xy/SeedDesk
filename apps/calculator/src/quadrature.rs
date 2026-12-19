//! Adaptive 15-point Gauss–Kronrod quadrature (exact up to degree 23) with an embedded 7-point
//! Gauss error estimate, repeatedly halving the interval with greatest doubt.
//! Doubt is scaled as in QUADPACK so smooth integrals are not subdivided hundreds of times over
//! coarse-rule disagreement.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use crate::complex_range::{Scaled, ScaledProductSum};

/// The fifteen Kronrod points on one side of the middle, and the middle.
const NODES: [f64; 8] = [
    0.991_455_371_120_812_6,
    0.949_107_912_342_758_5,
    0.864_864_423_359_769_1,
    0.741_531_185_599_394_4,
    0.586_087_235_467_691_1,
    0.405_845_151_377_397_2,
    0.207_784_955_007_898_47,
    0.0,
];

const KRONROD: [f64; 8] = [
    0.022_935_322_010_529_225,
    0.063_092_092_629_978_55,
    0.104_790_010_322_250_18,
    0.140_653_259_715_525_92,
    0.169_004_726_639_267_9,
    0.190_350_578_064_785_4,
    0.204_432_940_075_298_9,
    0.209_482_141_084_727_83,
];

/// How much the seven of them that are Gauss points count in the seven-point
/// estimate: every second one, the middle last.
const GAUSS: [f64; 4] = [
    0.129_484_966_168_869_7,
    0.279_705_391_489_276_7,
    0.381_830_050_505_118_9,
    0.417_959_183_673_469_4,
];

pub const POINTS_PER_INTERVAL: u64 = 15;

/// How close the estimate has to come to stop looking: a part in ten million
/// million of the integral, which is as close as the twelve digits shown need.
const RELATIVE: f64 = 1e-13;

/// Fallback relative accuracy threshold (`1e-6`, well inside a plot pixel) when the point budget
/// runs out; estimates worse than this return `None`.
/// Returning a noisy guess would cause root search to find spurious zeros.
const TRUSTED: f64 = 1e-6;

/// What an integral can add up: a real number, or a complex one, whose two
/// parts are integrated together so that the doubt about each is measured
/// against the size of the whole.
pub trait Integrand: Copy {
    fn components(self) -> [f64; 2];
    fn from_components(parts: [f64; 2]) -> Self;
}

impl Integrand for f64 {
    fn components(self) -> [f64; 2] {
        [self, 0.0]
    }

    fn from_components(parts: [f64; 2]) -> Self {
        parts[0]
    }
}

fn absolute(value: Scaled) -> Scaled {
    Scaled {
        mantissa: value.mantissa.abs(),
        ..value
    }
}

fn negative(value: Scaled) -> Scaled {
    Scaled {
        mantissa: -value.mantissa,
        ..value
    }
}

/// Reuse the exact short-product bank for alignment and cancellation. In
/// particular, adding an opposite large value never erases a small residual
/// before cancellation has taken place.
fn sum<const N: usize>(values: [Scaled; N]) -> Scaled {
    let mut bank = ScaledProductSum::new();
    for value in values {
        bank.add_product_scaled(value.mantissa, 1.0, false, value.exponent);
    }
    bank.scaled()
}

/// Round a nonnegative bound outward. Unlike a nearest-rounded running
/// bound, this cannot lose contributions during a long final interval sum.
fn upper_sum<const N: usize>(values: [Scaled; N]) -> Scaled {
    let rounded = sum(values);
    if rounded.mantissa == 0.0 {
        rounded
    } else {
        Scaled::from_parts(rounded.mantissa.next_up(), rounded.exponent)
    }
}

fn product(a: Scaled, b: Scaled) -> Scaled {
    Scaled::from_parts(a.mantissa * b.mantissa, a.exponent + b.exponent)
}

fn times(value: Scaled, factor: f64) -> Scaled {
    product(value, Scaled::from_f64(factor))
}

/// Compare nonnegative normalized values without narrowing their exponents.
fn compare(a: Scaled, b: Scaled) -> Ordering {
    debug_assert!(a.mantissa >= 0.0 && b.mantissa >= 0.0);
    match (a.mantissa == 0.0, b.mantissa == 0.0) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a
            .exponent
            .cmp(&b.exponent)
            .then_with(|| a.mantissa.total_cmp(&b.mantissa)),
    }
}

fn maximum(a: Scaled, b: Scaled) -> Scaled {
    if compare(a, b).is_lt() {
        b
    } else {
        a
    }
}

fn norm(parts: [Scaled; 2]) -> Scaled {
    let largest = maximum(absolute(parts[0]), absolute(parts[1]));
    if largest.mantissa == 0.0 {
        return Scaled::ZERO;
    }
    let [re, im] = parts
        .map(|part| Scaled::from_parts(part.mantissa, part.exponent - largest.exponent).to_f64());
    // Only the magnitude may discard a negligible coordinate. The values
    // themselves never share this normalizer.
    Scaled::from_parts(re.hypot(im), largest.exponent)
}

/// A compensated sum with independently scaled high and residual parts.
/// The exact residual is rounded only after cancellation. Its own rounding
/// is bounded explicitly, as are the rounded inputs supplied by the caller.
#[derive(Clone, Copy, Debug)]
struct Accumulator {
    high: Scaled,
    residual: Scaled,
    rounding: Scaled,
}

impl Accumulator {
    const ZERO: Self = Self {
        high: Scaled::ZERO,
        residual: Scaled::ZERO,
        rounding: Scaled::ZERO,
    };

    fn add(&mut self, value: Scaled) {
        let high = sum([self.high, self.residual, value]);
        let residual = sum([self.high, self.residual, value, negative(high)]);
        // Twice epsilon bounds the residual's rounding, including far below
        // the native range. Outward addition keeps that bound conservative.
        self.rounding = upper_sum([self.rounding, times(absolute(residual), 2.0 * f64::EPSILON)]);
        self.high = high;
        self.residual = residual;
    }

    fn value(self) -> Scaled {
        sum([self.high, self.residual])
    }

    fn error(self) -> Scaled {
        upper_sum([
            self.rounding,
            times(absolute(self.value()), 2.0 * f64::EPSILON),
        ])
    }
}

/// One interval and its whole-value uncertainty, all before range narrowing.
#[derive(Clone, Copy, Debug)]
struct Interval {
    low: f64,
    high: f64,
    estimate: [Scaled; 2],
    doubt: Scaled,
    /// Integral of the term's size, including when signed parts cancel.
    size: Scaled,
}

impl PartialEq for Interval {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Interval {}

impl PartialOrd for Interval {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Interval {
    fn cmp(&self, other: &Self) -> Ordering {
        compare(self.doubt, other.doubt)
    }
}

/// Preserve the direct difference for narrow intervals; only opposite large
/// bounds need the divided-endpoint path. A subnormal half stays scaled even
/// if its coordinate offset rounds to zero.
fn half_width(low: f64, high: f64) -> Scaled {
    let width = high - low;
    if width.is_finite() {
        Scaled::from_parts(width, -1)
    } else {
        Scaled::from_f64(high / 2.0 - low / 2.0)
    }
}

fn estimate<T: Integrand>(
    term: &mut impl FnMut(f64) -> T,
    low: f64,
    high: f64,
) -> Option<Interval> {
    let middle = low.midpoint(high);
    let half = half_width(low, high);
    let mut samples = [[Scaled::ZERO; 2]; 15];
    let mut capture = |coordinate| {
        let parts = term(coordinate).components();
        parts
            .iter()
            .all(|part| part.is_finite())
            .then(|| parts.map(Scaled::from_f64))
    };
    samples[14] = capture(middle)?;
    for index in 0..7 {
        crate::work::checkpoint();
        let offset = half.to_f64() * NODES[index];
        // Finite ordered input is checked before estimation. This fence
        // corrects endpoint rounding, without changing the accepted bounds.
        samples[2 * index] = capture((middle - offset).clamp(low, high))?;
        samples[2 * index + 1] = capture((middle + offset).clamp(low, high))?;
    }
    let mut kronrod = [Accumulator::ZERO; 2];
    let mut gauss = [Accumulator::ZERO; 2];
    let mut size = Accumulator::ZERO;
    for (index, sample) in samples.iter().enumerate() {
        let weight = KRONROD[index / 2];
        for component in 0..2 {
            kronrod[component].add(times(sample[component], weight));
            if index == 14 || index / 2 % 2 == 1 {
                let weight = if index == 14 {
                    GAUSS[3]
                } else {
                    GAUSS[index / 4]
                };
                gauss[component].add(times(sample[component], weight));
            }
        }
        size.add(times(norm(*sample), weight));
    }
    let mean = kronrod.map(|part| times(part.value(), 0.5));
    let mut spread = Accumulator::ZERO;
    for (index, sample) in samples.iter().enumerate() {
        if index % 2 == 0 && index < 14 {
            crate::work::checkpoint();
        }
        let difference = std::array::from_fn(|part| sum([sample[part], negative(mean[part])]));
        spread.add(times(norm(difference), KRONROD[index / 2]));
    }
    let accumulation_error = product(norm(kronrod.map(Accumulator::error)), half);
    let estimate = kronrod.map(|part| product(part.value(), half));
    let gauss = gauss.map(|part| product(part.value(), half));
    let size = product(size.value(), half);
    let spread = product(spread.value(), half);
    let difference = std::array::from_fn(|part| sum([estimate[part], negative(gauss[part])]));
    let mut doubt = norm(difference);
    if spread.mantissa != 0.0 && doubt.mantissa != 0.0 {
        let ratio = times(doubt.divided_by(spread), 200.0);
        doubt = if compare(ratio, Scaled::from_f64(1.0)).is_lt() {
            product(spread, product(ratio, ratio.sqrt()))
        } else {
            spread
        };
    }
    // The existing roundoff floor also covers weighted inputs, norms,
    // products and mean/spread arithmetic. Retain the compensated-sum
    // bound explicitly as well. Keeping the same floor on both sides of
    // the refinement test lets roundoff-limited cancellation stop looking.
    doubt = maximum(
        maximum(doubt, accumulation_error),
        times(size, 50.0 * f64::EPSILON),
    );
    Some(Interval {
        low,
        high,
        estimate,
        doubt,
        size,
    })
}

/// Integrate `term` over `[low, high]` using at most `points` evaluations; returns `None` if any
/// sample is non-finite or accuracy fails to reach [`TRUSTED`].
/// When `points` runs out, the closest estimate within [`TRUSTED`] is returned so budgeted plot
/// curves stay within a pixel.
pub fn integrate<T: Integrand>(
    term: &mut impl FnMut(f64) -> T,
    low: f64,
    high: f64,
    points: u64,
) -> Option<T> {
    if points < POINTS_PER_INTERVAL || !low.is_finite() || !high.is_finite() || low > high {
        return None;
    }
    let first = estimate(term, low, high)?;
    let mut used = POINTS_PER_INTERVAL;
    let mut total = [Accumulator::ZERO; 2];
    let mut doubt = Accumulator::ZERO;
    let mut size = Accumulator::ZERO;
    for (total, estimate) in total.iter_mut().zip(first.estimate) {
        total.add(estimate);
    }
    doubt.add(first.doubt);
    size.add(first.size);
    let mut intervals = BinaryHeap::from([first]);
    while compare(
        absolute(doubt.value()),
        maximum(
            times(norm(total.map(Accumulator::value)), RELATIVE),
            times(absolute(size.value()), 50.0 * f64::EPSILON),
        ),
    )
    .is_gt()
        && points - used >= 2 * POINTS_PER_INTERVAL
    {
        crate::work::checkpoint();
        let Some(worst) = intervals.pop() else {
            break;
        };
        let middle = worst.low.midpoint(worst.high);
        if middle <= worst.low || middle >= worst.high {
            intervals.push(worst);
            break;
        }
        let left = estimate(term, worst.low, middle)?;
        let right = estimate(term, middle, worst.high)?;
        used += 2 * POINTS_PER_INTERVAL;
        for (part, total) in total.iter_mut().enumerate() {
            total.add(negative(worst.estimate[part]));
            total.add(left.estimate[part]);
            total.add(right.estimate[part]);
        }
        doubt.add(negative(worst.doubt));
        doubt.add(left.doubt);
        doubt.add(right.doubt);
        size.add(negative(worst.size));
        size.add(left.size);
        size.add(right.size);
        intervals.push(left);
        intervals.push(right);
    }
    // Rebuild all final statistics rather than certifying a running
    // replacement total, whose roundoff grows with every subdivision.
    let mut total = [Accumulator::ZERO; 2];
    let mut doubt = Accumulator::ZERO;
    let mut size = Accumulator::ZERO;
    for interval in intervals {
        crate::work::checkpoint();
        for (total, estimate) in total.iter_mut().zip(interval.estimate) {
            total.add(estimate);
        }
        doubt.add(interval.doubt);
        size.add(interval.size);
    }
    let rounding = norm(total.map(Accumulator::error));
    let uncertainty = upper_sum([doubt.value(), doubt.error(), rounding]);
    let total = total.map(Accumulator::value);
    if compare(
        uncertainty,
        times(maximum(norm(total), times(size.value(), TRUSTED)), TRUSTED),
    )
    .is_gt()
    {
        return None;
    }
    let parts = total.map(Scaled::to_f64);
    parts
        .iter()
        .all(|part| part.is_finite())
        .then(|| T::from_components(parts))
}

#[cfg(test)]
mod tests {
    use super::{half_width, integrate, sum, Accumulator, Integrand, Scaled, POINTS_PER_INTERVAL};
    use crate::test_support::{assert_rel_le, c, close_within};

    fn close(left: Option<f64>, right: f64, within: f64) -> bool {
        left.is_some_and(|left| close_within(left, right, within))
    }

    fn counted<V: Integrand>(
        mut f: impl FnMut(f64) -> V,
        low: f64,
        high: f64,
        budget: u64,
    ) -> (Option<V>, u64) {
        let mut asked = 0;
        let value = integrate(
            &mut |u| {
                asked += 1;
                f(u)
            },
            low,
            high,
            budget,
        );
        (value, asked)
    }

    #[test]
    fn a_polynomial_is_integrated_exactly_by_one_estimate() {
        let (cube, asked) = counted(|u: f64| u.powi(3) - 2.0 * u, 0.0, 2.0, 1_000);
        assert!(close(cube, 0.0, 1e-15), "{cube:?}");
        let square = integrate(&mut |u: f64| u * u, 0.0, 1.0, 1_000);
        assert!(close(square, 1.0 / 3.0, 1e-15), "{square:?}");
        assert!(
            asked <= 3 * POINTS_PER_INTERVAL,
            "a plain integral is not halved over and over: {asked} points"
        );
    }

    #[test]
    fn the_points_go_where_the_term_is_hard() {
        // A peak a hundredth wide and ten thousand high, off to one side:
        // the first fifteen points see only its foothills, and that is
        // enough to go and look.
        let (peak, asked) = counted(|u: f64| 1.0 / (1e-4 + (u - 0.3).powi(2)), 0.0, 1.0, 20_000);
        let exact = 100.0 * (70_f64.atan() + 30_f64.atan());
        assert!(close(peak, exact, 1e-12), "{peak:?} should be {exact}");
        assert!(asked < 2_000, "{asked} points");
        let kink = integrate(&mut |u: f64| u.abs(), -1.0, 3.0, 20_000);
        assert!(close(kink, 5.0, 1e-12), "{kink:?}");
        let root = integrate(&mut |u: f64| 1.0 / u.sqrt(), 0.0, 1.0, 200_000);
        assert!(close(root, 2.0, 1e-6), "{root:?}");
    }

    #[test]
    fn an_estimate_the_points_could_not_pin_down_is_no_answer() {
        // The sine integral out to a hundred billion: thousands of points
        // cannot follow sixteen billion turns, and what they come to is a
        // guess that a root search would read zeros out of.
        let far = integrate(&mut |u: f64| u.sin() / u, 1e-300, 1e11, 2_000);
        assert_eq!(far, None);
        let near = integrate(&mut |u: f64| u.sin() / u, 1e-300, 10.0, 2_000);
        assert!(close(near, 1.658_347_594_218_874, 1e-12), "{near:?}");
    }

    #[test]
    fn running_out_of_points_answers_the_closest_estimate_found() {
        let few = integrate(&mut |u: f64| (10.0 * u).sin(), 0.0, 10.0, 600);
        let exact = (1.0 - 100_f64.cos()) / 10.0;
        assert!(close(few, exact, 1e-2), "{few:?} should be near {exact}");
        assert_eq!(integrate(&mut |u: f64| u, 0.0, 1.0, 14), None);
        assert!(integrate(
            &mut |u: f64| if u > 0.5 { f64::NAN } else { u },
            0.0,
            1.0,
            1_000
        )
        .is_none());
    }

    #[test]
    fn large_constants_are_weighted_before_narrowing_their_range() {
        for value in [1e308, -1e308] {
            for width in [1.0, 0.1, 1e-308] {
                for budget in [POINTS_PER_INTERVAL, 1_000] {
                    let (result, asked) = counted(|_| value, 0.0, width, budget);
                    assert_rel_le(result.unwrap(), value * width, 4.0 * f64::EPSILON);
                    assert_eq!(asked, POINTS_PER_INTERVAL);
                }
            }
        }
    }

    #[test]
    fn complex_values_keep_independent_scales_and_finite_components() {
        for value in [c(1e308, 1e-308), c(-1e-308, 1e308), c(1e308, -1e308)] {
            let (result, asked) = counted(|_| value, 0.0, 1.0, POINTS_PER_INTERVAL);
            let result = result.unwrap();
            for (actual, expected) in [(result.re, value.re), (result.im, value.im)] {
                assert_rel_le(actual, expected, 4.0 * f64::EPSILON);
            }
            assert_eq!(asked, POINTS_PER_INTERVAL);
        }
        for (value, low, high, expected, ulps) in [
            (c(1e308, -1e308), 0.0, 1e-308, 1.0, 4.0),
            (c(1e-308, -1e-308), -1e308, 1e308, 2.0, 8.0),
        ] {
            let result = integrate(&mut |_| value, low, high, POINTS_PER_INTERVAL).unwrap();
            assert!((result.re - expected).abs() <= ulps * f64::EPSILON);
            assert!((result.im + expected).abs() <= ulps * f64::EPSILON);
        }
    }

    #[test]
    fn wide_finite_bounds_have_finite_samples_inside_the_interval() {
        for (low, high) in [
            (-1e308, 1e308),
            (-f64::MAX, f64::MAX),
            (-f64::MAX, 1e308),
            (-1e308, f64::MAX),
            (f64::MAX / 2.0, f64::MAX),
            (-f64::MAX, -f64::MAX / 2.0),
        ] {
            let (result, asked) = counted(
                |coordinate| {
                    assert!(
                        coordinate.is_finite() && coordinate >= low && coordinate <= high,
                        "{coordinate} outside [{low}, {high}]"
                    );
                    1e-308
                },
                low,
                high,
                POINTS_PER_INTERVAL,
            );
            // Scale the endpoints before subtracting; the true width itself
            // may not have a native representation.
            let expected = high * 1e-308 - low * 1e-308;
            assert_rel_le(result.unwrap(), expected, 8.0 * f64::EPSILON);
            assert_eq!(asked, POINTS_PER_INTERVAL);
        }
    }

    #[test]
    fn subnormal_and_adjacent_widths_retain_their_direct_difference() {
        let tiny = f64::from_bits(1);
        let half = half_width(0.0, tiny);
        assert_eq!(half.mantissa, 1.0);
        assert_eq!(half.exponent, -1075);
        let result = integrate(&mut |_| 1e308, 0.0, tiny, POINTS_PER_INTERVAL).unwrap();
        assert_rel_le(result, 1e308 * tiny, 4.0 * f64::EPSILON);
        for low in [f64::MIN_POSITIVE, 1.0, 1e308] {
            let high = f64::from_bits(low.to_bits() + 1);
            assert_eq!(half_width(low, high).to_f64(), (high - low) / 2.0);
        }
    }

    #[test]
    fn cancellation_retains_scaled_size_and_compensated_residuals() {
        let huge = Scaled::from_f64(1e308);
        let tiny = Scaled::from_f64(1e-308);
        let mut accumulator = Accumulator::ZERO;
        for value in [huge, tiny, Scaled::from_f64(-1e308)] {
            accumulator.add(value);
        }
        assert_eq!(accumulator.value(), tiny);
        let double = sum([huge, huge]);
        assert!(!double.to_f64().is_finite());
        assert_eq!(sum([double, Scaled::from_f64(-1e308)]), huge);
        let result = integrate(
            &mut |coordinate: f64| coordinate * 1e308,
            -1.0,
            1.0,
            POINTS_PER_INTERVAL,
        )
        .unwrap();
        assert_eq!(result, 0.0);
    }

    #[test]
    fn accumulated_roundoff_covers_a_discarded_third_scale() {
        let mut accumulator = Accumulator::ZERO;
        // Two retained significands cannot hold all three scales. Once the
        // first two cancel, the missing contribution must remain in doubt.
        for _ in 0..1_000 {
            for value in [1e308, 1.0, 1e-20, -1e308, -1.0] {
                accumulator.add(Scaled::from_f64(value));
            }
        }
        let error = sum([
            Scaled::from_f64(1_000.0 * 1e-20),
            super::negative(accumulator.value()),
        ]);
        assert!(!super::compare(super::absolute(error), accumulator.error()).is_gt());
    }

    #[test]
    fn nonfinite_samples_and_nonrepresentable_answers_are_refused() {
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(integrate(&mut |_| value, 0.0, 1.0, POINTS_PER_INTERVAL).is_none());
            assert!(integrate(&mut |_| c(1.0, value), 0.0, 1.0, POINTS_PER_INTERVAL).is_none());
        }
        assert!(integrate(&mut |_| 1e308, 0.0, 2.0, POINTS_PER_INTERVAL).is_none());
        assert!(integrate(&mut |_| 1.0, f64::NEG_INFINITY, 1.0, POINTS_PER_INTERVAL).is_none());
    }
}
