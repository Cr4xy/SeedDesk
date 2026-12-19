//! Riemann zeta analytic continuation: Euler-Maclaurin with 12 Bernoulli terms on Re s >= 0 and |s|
//! <= 1/2 (N = |s| + 10 puts the remainder below f64 precision).
//! Elsewhere uses the functional equation at 1 - s, combining scales in log space before
//! conversion.

use crate::complex::{lanczos_log_parts, Complex};
use crate::eval::{compensated_add, compensated_total};

/// `B₂ₖ / (2k)!` for `k` from 1 to 12: what the Bernoulli numbers weigh the
/// odd derivatives of the tail by.
const CORRECTIONS: [f64; 12] = [
    0.083_333_333_333_333_33,
    -0.001_388_888_888_888_889,
    3.306_878_306_878_307e-5,
    -8.267_195_767_195_768e-7,
    2.087_675_698_786_81e-8,
    -5.284_190_138_687_493e-10,
    1.338_253_653_068_467_9e-11,
    -3.389_680_296_322_582_7e-13,
    8.586_062_056_277_845e-15,
    -2.174_868_698_558_062e-16,
    5.509_002_828_360_229_5e-18,
    -1.395_446_468_581_252_2e-19,
];

/// How many terms past `|s|` are added one by one.
const BEYOND: f64 = 10.0;

/// `ζ(s)`, paying a term out of `terms` for every term it adds up — or
/// nothing, and the terms spent, when that is more than they allow.
pub fn zeta(s: Complex, terms: &mut u64) -> Complex {
    if s.is_nan() {
        return Complex::NAN;
    }
    if s == Complex::ONE {
        return Complex::NAN;
    }
    // The continuation commutes with conjugation. Use the same arithmetic
    // for both halves of the plane so reflected phase cancellation cannot
    // give conjugate inputs independently rounded real components.
    if s.im < 0.0 {
        let value = zeta(Complex::new(s.re, -s.im), terms);
        return Complex::new(value.re, -value.im);
    }
    // This regular disk must precede reflection and the negative-even
    // guard: halving a negative subnormal can otherwise make a false zero.
    if s.norm() <= 0.5 || s.re >= 0.0 {
        return euler_maclaurin(s, terms);
    }
    if s.is_real() && (s.re / 2.0).fract() == 0.0 {
        return Complex::ZERO;
    }
    // Pay for the mirrored sum before doing fixed-size reflected work.
    let mirrored = zeta(Complex::ONE.minus(s), terms);
    if mirrored.is_nan() {
        return Complex::NAN;
    }
    reflected(s, mirrored)
}

/// All factors of the functional equation stay logarithmic until the final
/// components are formed. In particular, neither its sine nor Gamma(1-s)
/// has to be representable on its own.
fn reflected(s: Complex, mirrored: Complex) -> Complex {
    let (t, series) = lanczos_log_parts(Complex::ONE.minus(s));
    let log_radius = t.ln().re;
    let c = 0.5 - s.re;
    let (sine, scaled) = log_sin_pi_half(s);
    let mirrored_log = mirrored.ln();
    let height = s.im.abs();
    // The gamma logarithm contains -|y| atan(|y|/t.re), while the
    // scaled sine contains +pi |y|/2. Combine these analytically as
    // |y| atan(t.re/|y|), retaining a bounded answer at large heights.
    let cancelled_scale = if scaled {
        height * (t.re / height).atan()
    } else {
        -s.im * s.im.atan2(t.re)
    };
    let log_magnitude = compensated([
        s.re * std::f64::consts::TAU.ln(),
        -std::f64::consts::PI.ln(),
        c * log_radius,
        -t.re,
        cancelled_scale,
        series.re,
        0.5 * std::f64::consts::TAU.ln(),
        sine.re,
        mirrored_log.re,
    ]);
    if s.is_real() {
        // Gamma and the mirror are positive here. Keep the reduced sine's
        // sign outside the logarithm so the real adapter gets no phase dust.
        let sign = sin_cos_pi_half(s.re).0.signum();
        return Complex::real(log_magnitude.exp().copysign(sign));
    }
    // Combine the large linear phase terms before multiplying by y.
    let coefficient = compensated([1.0, std::f64::consts::TAU.ln(), -log_radius]);
    let phase_product = s.im * coefficient;
    let phase = compensated([
        phase_product,
        s.im.mul_add(coefficient, -phase_product),
        -c * s.im.atan2(t.re),
        series.im,
        sine.im,
        mirrored_log.im,
    ]);
    Complex::new(log_magnitude, phase).exp()
}

/// Reduce in units of pi/2 before multiplying by pi. Rotating the small
/// residual keeps quadrantal zeros and signs exact, including huge integers.
fn sin_cos_pi_half(value: f64) -> (f64, f64) {
    let reduced = value % 4.0;
    let quadrant = reduced.round();
    let (sin, cos) = ((reduced - quadrant) * std::f64::consts::FRAC_PI_2).sin_cos();
    if quadrant == 0.0 || quadrant.abs() == 4.0 {
        (sin, cos)
    } else if quadrant == 1.0 || quadrant == -3.0 {
        (cos, -sin)
    } else if quadrant.abs() == 2.0 {
        (-sin, -cos)
    } else {
        (-cos, sin)
    }
}

/// Log sine with the growing exp(pi |Im s|/2) kept separate. The bounded
/// form uses exp_m1 so its imaginary component joins the direct form smoothly.
fn log_sin_pi_half(s: Complex) -> (Complex, bool) {
    let (sin, cos) = sin_cos_pi_half(s.re);
    let b = s.im * std::f64::consts::FRAC_PI_2;
    let height = b.abs();
    if height <= 1.0 {
        return (Complex::new(sin * b.cosh(), cos * b.sinh()).ln(), false);
    }
    let q = (-2.0 * height).exp();
    let difference = -(-2.0 * height).exp_m1();
    (
        Complex::new(0.5 * sin * (1.0 + q), 0.5 * cos * b.signum() * difference).ln(),
        true,
    )
}

/// Neumaier compensation keeps small parts when the reflection logarithms
/// or the direct continuation have terms of opposite signs.
fn compensated<const N: usize>(values: [f64; N]) -> f64 {
    let mut sum = 0.0;
    let mut error = 0.0;
    for value in values {
        compensated_add(&mut sum, &mut error, value);
    }
    compensated_total(sum, error)
}

/// Euler-Maclaurin is regular on |s| <= 1/2: with 12 corrections, Re(s) >= -1/2, and N >= 10, the
/// remainder is < 1.4e-20 and |s - 1| >= 1/2.
/// Only the O(10) sum and integral tail cancel, avoiding any tiny rounded distance to the reflected
/// pole.
fn euler_maclaurin(s: Complex, terms: &mut u64) -> Complex {
    let reach = (s.norm() + BEYOND).ceil();
    if reach > *terms as f64 {
        *terms = 0;
        return Complex::NAN;
    }
    // A whole number no larger than the terms allowed.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let added = reach as u64 - 1;
    let cost = added + CORRECTIONS.len() as u64;
    if cost > *terms {
        *terms = 0;
        return Complex::NAN;
    }
    *terms -= cost;
    let power = |n: f64| s.scaled(-n.ln()).exp();
    // The smallest first, so that they are not lost against the largest.
    let mut sum = Complex::ZERO;
    for n in (1..=added).rev() {
        crate::work::checkpoint();
        sum = sum.plus(power(n as f64));
    }
    // The tail from `N` on: its integral, half its first term, and the
    // corrections, each `(s + 2k − 1)(s + 2k) / N²` times the one before
    // but for the Bernoulli number.
    let first = power(reach);
    sum = sum
        .plus(first.scaled(reach).divided_by(s.minus(Complex::ONE)))
        .plus(first.scaled(0.5));
    let mut rising = s.times(first).scaled(1.0 / reach);
    for (k, weight) in (1..).zip(CORRECTIONS) {
        crate::work::checkpoint();
        sum = sum.plus(rising.scaled(weight));
        let k = f64::from(k);
        rising = rising
            .times(s.plus(Complex::real(2.0 * k - 1.0)))
            .times(s.plus(Complex::real(2.0 * k)))
            .scaled(1.0 / (reach * reach));
    }
    sum
}

pub fn real_zeta(s: f64, terms: &mut u64) -> f64 {
    let value = zeta(Complex::real(s), terms);
    if value.is_real() {
        value.re
    } else {
        f64::NAN
    }
}

#[cfg(test)]
mod tests {
    use super::{real_zeta, zeta};
    use crate::complex::Complex;
    use crate::test_support::{assert_cancelled, assert_rel_lt, c, close_within as close};

    const PLENTY: u64 = 1_000_000;

    fn at(re: f64, im: f64) -> Complex {
        let mut terms = PLENTY;
        zeta(c(re, im), &mut terms)
    }

    fn real(s: f64) -> f64 {
        let mut terms = PLENTY;
        real_zeta(s, &mut terms)
    }

    #[track_caller]
    fn assert_reflected_close(value: Complex, expected: Complex, height: f64) {
        let tolerance = 64.0 * f64::EPSILON * (1.0 + height * (height + 2.0).ln());
        assert!(value.re.is_finite() && value.im.is_finite(), "{value:?}");
        assert!(
            value.minus(expected).norm() <= tolerance * expected.norm(),
            "{value:?} != {expected:?} at height {height}"
        );
    }

    #[test]
    fn the_series_comes_to_its_known_sums() {
        let pi = std::f64::consts::PI;
        for (s, expected) in [
            (2.0, pi * pi / 6.0),
            (4.0, pi.powi(4) / 90.0),
            (3.0, 1.202_056_903_159_594_2),
            (40.0, 1.0 + 2f64.powi(-40)),
        ] {
            assert!(close(real(s), expected, 1e-15), "ζ({s}) = {}", real(s));
        }
    }

    #[test]
    fn its_continuation_reaches_past_where_the_series_does() {
        for (s, expected) in [
            (0.5, -1.460_354_508_809_586_8),
            (-1.0, -1.0 / 12.0),
            (-3.0, 1.0 / 120.0),
        ] {
            assert!(close(real(s), expected, 1e-14), "ζ({s}) = {}", real(s));
        }
        assert_eq!(real(0.0), -0.5);
        for trivial in [-2.0, -4.0, -40.0] {
            assert_eq!(real(trivial), 0.0, "ζ({trivial})");
        }
        assert!(real(1.0).is_nan(), "the pole");
        let i = at(0.0, 1.0);
        assert!(close(i.re, 0.003_300_223_685_324_1, 1e-12), "{i:?}");
        assert!(close(i.im, -0.418_155_449_141_321_7, 1e-13), "{i:?}");
        // Either side of the line where the two ways of working it out meet.
        let (left, right) = (at(-1e-9, 5.0), at(1e-9, 5.0));
        assert!(left.minus(right).norm() < 1e-8, "{left:?} {right:?}");
    }

    #[test]
    fn the_first_zeros_on_the_critical_line_are_zeros() {
        for height in [
            14.134_725_141_734_694,
            21.022_039_638_771_555,
            25.010_857_580_145_69,
        ] {
            let value = at(0.5, height);
            assert!(value.norm() < 1e-12, "ζ(1/2 + {height}i) = {value:?}");
            assert!(at(0.5, height + 0.01).norm() > 1e-3, "and only there");
        }
    }

    #[test]
    fn far_up_the_line_it_is_paid_for() {
        let mut terms = 2_000;
        assert!(zeta(c(0.5, 1e9), &mut terms).is_nan());
        assert_eq!(terms, 0, "a sum past the terms spends them");
        let mut terms = 2_000;
        assert!(!zeta(c(0.5, 100.0), &mut terms).is_nan());
        assert_eq!(terms, 2_000 - 110 - 12, "|s| + 10 terms and 12 corrections");
    }

    #[test]
    fn reflection_retains_finite_negative_odd_values() {
        // Exact zeta(-n)=-B_(n+1)/(n+1). The Bernoulli numbers were
        // derived as rationals from sum(binomial(m+1,k)*B_k,k=0..m)=0;
        // these rounded constants do not use reflection or Lanczos.
        for (s, expected) in [
            (-149.0, -1.428_406_750_044_352_8e141),
            (-169.0, -1.740_946_592_037_767_7e169),
            (-171.0, 1.281_948_986_348_224_3e172),
            (-173.0, -9.662_412_110_856_092e174),
            (-201.0, -1.856_869_081_012_594_5e216),
        ] {
            let value = at(s, 0.0);
            assert!(value.is_real(), "zeta({s}) = {value:?}");
            assert_rel_lt(value.re, expected, 5e-13);
            assert_eq!(real(s), value.re);
        }
    }

    #[test]
    fn reflection_combines_large_sine_and_tiny_gamma_before_conversion() {
        // References use independent 85-digit Euler-Maclaurin (N=2000, 40 rational-Bernoulli
        // corrections, remainder < 1e-80, no reflection or gamma).
        // Tolerance allows 64 eps per unit of O(y log y) phase size rather than hiding phase errors
        // behind a fixed bound.
        for (re, im, expected) in [
            (
                -0.1,
                450.0,
                c(0.782_664_014_233_576_5, -7.501_880_340_039_301),
            ),
            (-0.1, 454.0, c(2.938_163_518_751_094, 12.928_208_361_100_03)),
            (
                -0.1,
                1000.0,
                c(-14.939_462_242_330_313, 13.210_907_285_835_08),
            ),
            (
                -0.5,
                1000.0,
                c(-123.540_674_677_099_59, 90.000_077_494_702_26),
            ),
            (
                -1.0,
                1000.0,
                c(-1_575.360_186_804_989, 1_109.537_965_641_949_5),
            ),
        ] {
            for allowance in [crate::eval::SAMPLE_TERMS, crate::eval::ANSWER_TERMS] {
                let mut terms = allowance;
                let value = zeta(c(re, im), &mut terms);
                assert_reflected_close(value, expected, im);
                let remaining = terms;
                let mut terms = allowance;
                let conjugate = zeta(c(re, -im), &mut terms);
                assert_eq!((conjugate.re, conjugate.im), (value.re, -value.im));
                assert_eq!(terms, remaining, "conjugation keeps the same term cost");
            }
        }
    }

    #[test]
    fn reflected_scales_still_cancel_at_answer_budget_height() {
        // Isolates the reflection factor with mirrored zeta=1 (without running a 10^7-term sum) to
        // test O(10^7) scale cancellation.
        // References use 85-digit Stirling log-gamma with 12 rational Bernoulli terms (log error <
        // 1e-167).
        let height = crate::eval::ANSWER_TERMS as f64 - 24.0;
        for (re, expected) in [
            (-0.1, c(-2_838.484_807_996_146_6, 4_429.907_012_322_622)),
            (
                -20.0,
                c(-7.401_175_139_832_219e126, 1.155_017_715_484_062_2e127),
            ),
        ] {
            assert_reflected_close(
                super::reflected(c(re, height), Complex::ONE),
                expected,
                height,
            );
        }
    }

    #[test]
    fn the_regular_disk_uses_the_original_tiny_argument() {
        // Independent 85-digit direct calculation (N=30, 40 corrections, truncation < 1e-63); tiny
        // inputs match zeta'(0) = -ln(2pi)/2.
        for (s, expected) in [
            (-1e-20, -0.5),
            (-1e-18, -0.5),
            (-1e-15, -0.499_999_999_999_999_06),
            (-1e-12, -0.499_999_999_999_081_07),
            (-f64::from_bits(1), -0.5),
            (-f64::MIN_POSITIVE, -0.5),
        ] {
            let value = at(s, 0.0);
            assert!(value.is_real(), "zeta({s}) = {value:?}");
            assert!(
                (value.re - expected).abs() <= 8e-15,
                "zeta({s}) = {value:?}"
            );
        }
        for height in [f64::from_bits(1), 1e-20, 1e-12] {
            let value = at(-1e-20, height);
            let conjugate = at(-1e-20, -height);
            assert!((value.re + 0.5).abs() <= 8e-15, "{value:?}");
            assert_eq!((conjugate.re, conjugate.im), (value.re, -value.im));
            let expected_im = -0.5 * std::f64::consts::TAU.ln() * height;
            assert!((value.im - expected_im).abs() <= 8e-15 * height + 8.0 * f64::from_bits(1));
        }
        assert_eq!(real(0.0), -0.5);
    }

    #[test]
    fn the_direct_disk_and_log_sine_boundaries_agree() {
        // Independent direct 85-digit references (N=30,40 corrections).
        for (s, expected) in [
            (
                Complex::real(-0.5),
                Complex::real(-0.207_886_224_977_354_57),
            ),
            (
                c(0.0, 0.5),
                c(-0.299_197_878_922_470_6, -0.359_371_179_264_801_96),
            ),
            (
                c(-0.3, 0.4),
                c(-0.226_896_916_646_367_53, -0.183_059_300_436_830_25),
            ),
        ] {
            for scale in [1.0_f64.next_down(), 1.0, 1.0_f64.next_up()] {
                let value = at(s.re * scale, s.im * scale);
                assert!(value.minus(expected).norm() <= 1e-14, "{s:?}: {value:?}");
            }
        }
        // Around |pi Im(s)/2|=1 either formula is bounded. Compare against
        // direct continuation, an independent path that uses no log-sine.
        let join = 2.0 / std::f64::consts::PI;
        for re in [-0.1, -0.5, -1.0] {
            for im in [join.next_down(), join, join.next_up()] {
                let s = c(re, im);
                let direct = super::euler_maclaurin(s, &mut { PLENTY });
                let reflected = at(re, im);
                assert!(
                    reflected.minus(direct).norm() < 2e-14,
                    "{s:?}: {reflected:?} {direct:?}"
                );
            }
        }
    }

    #[test]
    fn reflection_keeps_exact_quadrants_and_nearby_trivial_zero_signs() {
        for (argument, expected) in [
            (-4.0, (0.0, 1.0)),
            (-3.0, (1.0, 0.0)),
            (-2.0, (0.0, -1.0)),
            (-1.0, (-1.0, 0.0)),
            (0.0, (0.0, 1.0)),
            (1.0, (1.0, 0.0)),
            (2.0, (0.0, -1.0)),
            (3.0, (-1.0, 0.0)),
            (4_503_599_627_370_495.0, (-1.0, 0.0)),
        ] {
            assert_eq!(super::sin_cos_pi_half(argument), expected);
        }
        // The derivative follows from the functional equation and the
        // independently known positive series: zeta'(-2)=-zeta(3)/(4pi^2).
        let derivative = -1.202_056_903_159_594_2 / (4.0 * std::f64::consts::PI.powi(2));
        for s in [(-2.0_f64).next_down(), (-2.0_f64).next_up()] {
            assert_rel_lt(real(s), derivative * (s + 2.0), 3e-13);
        }
        let expected = c(3.288_175_809_371_26e-18, -3.044_845_705_839_327e-10);
        let value = at(-2.0, 1e-8);
        assert!(
            value.minus(expected).norm() <= 5e-14 * expected.norm(),
            "{value:?}"
        );
    }

    #[test]
    fn both_continuations_keep_their_terms_and_checkpoints() {
        for (s, cost) in [
            (Complex::real(-1e-20), 21),
            (Complex::real(-0.5), 22),
            (Complex::real(-171.0), 193),
            (c(-0.1, 1000.0), 1022),
        ] {
            let mut terms = cost;
            assert!(!zeta(s, &mut terms).is_nan(), "{s:?}");
            assert_eq!(terms, 0);
            let mut terms = cost - 1;
            assert!(zeta(s, &mut terms).is_nan(), "{s:?}");
            assert_eq!(terms, 0);
        }
        // One entry checkpoint plus the existing 9+12 direct checkpoints.
        assert!(crate::work::with_checkpoints(22, || {
            !zeta(Complex::real(-1e-20), &mut { PLENTY }).is_nan()
        }));
        assert_cancelled(21, || zeta(Complex::real(-1e-20), &mut { PLENTY }));
        // Refusal spends no fixed-factor checkpoints before the mirrored
        // sum has had its budget checked.
        assert!(crate::work::with_checkpoints(1, || {
            zeta(c(-0.1, 1000.0), &mut 0).is_nan()
        }));
    }
}
