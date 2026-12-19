//! Uses Miller's downward recurrence: upward recurrence loses digits to cancellation once k > x,
//! whereas downward recurrence settles onto the true values up to a factor normalized via J₀ + 2J₂
//! + 2J₄ + … = 1 in ~1 step per unit of x.

/// How far past the order or the argument, whichever is larger, the
/// recurrence starts: forty steps and ten times the square root of it,
/// which leaves the start forgotten long before it reaches anything kept.
fn start(order: f64, x: f64) -> f64 {
    let larger = x.max(order);
    2.0 * ((larger + 40.0 + 10.0 * larger.sqrt()) / 2.0).ceil()
}

/// Below this the first terms of the power series hold every digit, and the
/// recurrence's first steps would overflow.
const SMALL: f64 = 1e-4;

/// Computes besselj(n, x) for integer orders, paying one unit from terms per recurrence or series
/// step; returns NaN (with spent terms deducted) if the allowance runs out.
pub fn bessel_j(order: f64, x: f64, terms: &mut u64) -> f64 {
    if !(order.is_finite() && x.is_finite()) || order.fract() != 0.0 {
        return f64::NAN;
    }
    // J₋ₙ = (−1)ⁿ Jₙ, and Jₙ(−x) = (−1)ⁿ Jₙ(x).
    let odd = order.rem_euclid(2.0) == 1.0;
    let sign = if odd && (order < 0.0) != (x < 0.0) {
        -1.0
    } else {
        1.0
    };
    let x = x.abs();
    if x == 0.0 {
        return if order == 0.0 { 1.0 } else { 0.0 };
    }
    let order = order.abs();
    if x < SMALL {
        return sign * series(order, x, terms);
    }
    let top = start(order, x);
    if top > *terms as f64 {
        *terms = 0;
        return f64::NAN;
    }
    // Whole, not negative and no more than the terms allowed, by the checks
    // above.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (order, top) = (order as u64, top as u64);
    *terms -= top;
    sign * miller(order, x, top)
}

fn miller(order: u64, x: f64, top: u64) -> f64 {
    const RESCALE: f64 = 1e250;
    let (mut above, mut here) = (0.0_f64, 1e-300_f64);
    let (mut wanted, mut evens) = (0.0, 0.0);
    for k in (1..=top).rev() {
        crate::work::checkpoint();
        let below = (2.0 * k as f64 / x).mul_add(here, -above);
        above = here;
        here = below;
        let index = k - 1;
        if index == order {
            wanted = here;
        }
        if index > 0 && index % 2 == 0 {
            evens += 2.0 * here;
        }
        if here.abs() > RESCALE {
            here /= RESCALE;
            above /= RESCALE;
            wanted /= RESCALE;
            evens /= RESCALE;
        }
    }
    wanted / (evens + here)
}

/// The first few terms of `Jₙ(x) = Σ (−1)ᵏ (x/2)²ᵏ⁺ⁿ / (k! (n + k)!)`, which
/// for `x` below [`SMALL`] is all of it a double can hold.
fn series(order: f64, x: f64, terms: &mut u64) -> f64 {
    let half = x / 2.0;
    // Since half < 2^-14, term underflows to 0 by step 77 even for huge f64 order, keeping j exact
    // in u32/f64 and later denominators finite.
    let mut term = 1.0;
    let mut j = 0_u32;
    while f64::from(j) < order {
        crate::work::checkpoint();
        if *terms == 0 {
            return f64::NAN;
        }
        *terms -= 1;
        j += 1;
        term *= half / f64::from(j);
        if term == 0.0 {
            return term;
        }
    }
    let mut total = 0.0;
    for k in 0..4_u32 {
        crate::work::checkpoint();
        if *terms == 0 {
            return f64::NAN;
        }
        *terms -= 1;
        total += term;
        let k = f64::from(k + 1);
        term *= -half * half / (k * (order + k));
    }
    total
}

#[cfg(test)]
mod tests {
    use super::{bessel_j, start, SMALL};
    use crate::test_support::{assert_cancelled, assert_rel_le, assert_rel_lt, close_within};

    #[test]
    fn the_small_argument_series_pays_for_both_loops() {
        let x = 1e-5_f64;
        // Relative to the leading term, the omitted correction is below
        // x⁴/64 for either order, far smaller than a rounding at this x.
        for (order, needed, expected) in [
            (0.0, 4, 1.0 - x * x / 4.0),
            (3.0, 7, x.powi(3) / 48.0 * (1.0 - x * x / 16.0)),
        ] {
            let mut funded = 100;
            let reference = bessel_j(order, x, &mut funded);
            assert_rel_le(reference, expected, 4.0 * f64::EPSILON);
            assert_eq!(funded, 100 - needed);
            for allowance in 0..=8 {
                let mut terms = allowance;
                let value = bessel_j(order, x, &mut terms);
                if allowance < needed {
                    assert!(value.is_nan(), "order {order}, allowance {allowance}");
                    assert_eq!(terms, 0);
                } else {
                    assert_eq!(value, reference, "order {order}, allowance {allowance}");
                    assert_eq!(terms, allowance - needed);
                }
            }
        }
    }

    #[test]
    fn an_underflowed_prefactor_stops_and_pays_only_for_executed_steps() {
        for x in [f64::from_bits(1), 1e-5, f64::from_bits(SMALL.to_bits() - 1)] {
            let mut expected_steps = 0_u32;
            let mut prefactor = 1.0;
            while prefactor != 0.0 {
                expected_steps += 1;
                prefactor *= (x / 2.0) / f64::from(expected_steps);
            }
            assert!(expected_steps <= 77);
            let expected_steps = u64::from(expected_steps);
            for (order, argument, negative) in [
                (3000.0, x, false),
                (3001.0, -x, true),
                (-3001.0, x, true),
                (-3001.0, -x, false),
                (9_000_000.0, x, false),
                (9_000_001.0, -x, true),
                (18_446_744_073_709_551_616.0, x, false),
                (f64::MAX, x, false),
                (-f64::MAX, -x, false),
            ] {
                for allowance in [expected_steps - 1, expected_steps, expected_steps + 5] {
                    let mut terms = allowance;
                    let value = bessel_j(order, argument, &mut terms);
                    if allowance < expected_steps {
                        assert!(value.is_nan(), "order {order}, x {argument}");
                        assert_eq!(terms, 0);
                    } else {
                        assert_eq!(value, 0.0, "order {order}, x {argument}");
                        assert_eq!(value.is_sign_negative(), negative);
                        assert_eq!(terms, allowance - expected_steps);
                    }
                }
            }
        }
    }

    #[test]
    fn the_series_is_selected_immediately_below_its_boundary() {
        let x = f64::from_bits(SMALL.to_bits() - 1);
        for (order, needed) in [(0.0, 4), (3.0, 7)] {
            let mut terms = needed;
            assert!(bessel_j(order, x, &mut terms).is_finite());
            assert_eq!(terms, 0);
        }
    }

    #[test]
    fn miller_keeps_its_full_cost_at_and_above_the_boundary() {
        for x in [SMALL, f64::from_bits(SMALL.to_bits() + 1)] {
            for (order, needed) in [(0.0, 42_u32), (3.0, 62)] {
                assert_eq!(start(order, x), f64::from(needed));
                let needed = u64::from(needed);
                for allowance in [needed - 1, needed, needed + 1] {
                    let mut terms = allowance;
                    let value = bessel_j(order, x, &mut terms);
                    if allowance < needed {
                        assert!(value.is_nan());
                        assert_eq!(terms, 0);
                    } else {
                        assert!(value.is_finite());
                        assert_eq!(terms, allowance - needed);
                    }
                }
            }
        }
    }

    #[test]
    fn zero_arguments_and_invalid_inputs_keep_their_allowance() {
        for order in [0.0, -0.0, 3.0, -3.0, f64::MAX, -f64::MAX] {
            for x in [0.0, -0.0] {
                let mut terms = 0;
                let value = bessel_j(order, x, &mut terms);
                let expected: f64 = if order == 0.0 { 1.0 } else { 0.0 };
                assert_eq!(value.to_bits(), expected.to_bits());
                assert_eq!(terms, 0);
            }
        }
        for (order, x) in [
            (0.5, 0.0),
            (0.5, 1e-5),
            (f64::INFINITY, 1e-5),
            (f64::NAN, 1e-5),
            (3.0, f64::INFINITY),
            (3.0, f64::NAN),
        ] {
            let mut terms = 7;
            assert!(bessel_j(order, x, &mut terms).is_nan());
            assert_eq!(terms, 7);
        }
    }

    #[test]
    fn the_small_argument_prefactor_remains_cancellable() {
        let mut terms = 100;
        assert_cancelled(4, || bessel_j(f64::MAX, 1e-5, &mut terms));
        assert_eq!(terms, 97, "only the three completed steps are charged");
    }

    fn j(order: f64, x: f64) -> f64 {
        let mut terms = 1_000_000;
        bessel_j(order, x, &mut terms)
    }

    #[test]
    fn the_values_come_out_to_within_a_few_roundings() {
        for (order, x, expected) in [
            (0.0, 1.0, 0.765_197_686_557_966_6),
            (1.0, 1.0, 0.440_050_585_744_933_55),
            (0.0, 10.0, -0.245_935_764_451_348_3),
            (5.0, 10.0, -0.234_061_528_186_793_64),
            (0.0, 100.0, 0.019_985_850_304_223_122),
            (1.0, 2.404_825_557_695_773, 0.519_147_497_289_466_9),
        ] {
            let value = j(order, x);
            assert!(
                close_within(value, expected, 1e-15),
                "J{order}({x}) = {value}, not {expected}"
            );
        }
        assert_rel_lt(j(50.0, 1.0), 2.906_004_948_173_273e-80, 1e-12);
    }

    #[test]
    fn the_first_zeros_are_zeros() {
        for (order, zero) in [
            (0.0, 2.404_825_557_695_773),
            (0.0, 5.520_078_110_286_311),
            (1.0, 3.831_705_970_207_512),
            (2.0, 5.135_622_301_840_683),
        ] {
            assert!(j(order, zero).abs() < 1e-15, "J{order}({zero})");
        }
    }

    #[test]
    fn orders_and_arguments_below_nought_mirror_those_above() {
        assert_eq!(j(-3.0, 2.0), -j(3.0, 2.0));
        assert_eq!(j(3.0, -2.0), -j(3.0, 2.0));
        assert_eq!(j(-3.0, -2.0), j(3.0, 2.0));
        assert_eq!(j(2.0, -2.0), j(2.0, 2.0));
        assert_eq!(j(0.0, 0.0), 1.0);
        assert_eq!(j(4.0, 0.0), 0.0);
        assert_rel_lt(j(1.0, 1e-6), 5e-7, 1e-12);
        assert!(j(0.5, 1.0).is_nan(), "a whole order only");
    }

    #[test]
    fn far_out_it_is_paid_for() {
        let mut terms = 2_000;
        assert!(!bessel_j(0.0, 1000.0, &mut terms).is_nan());
        let mut terms = 2_000;
        assert!(bessel_j(0.0, 1e6, &mut terms).is_nan());
        assert_eq!(terms, 0, "a recurrence past the terms spends them");
    }
}
