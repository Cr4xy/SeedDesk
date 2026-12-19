//! Exact sums of up to four binary64 products without an exponent-wide buffer: each <=106-bit
//! product spans at most 5 radix-2^32 bins, solved in two sparse passes treating empty gaps as
//! zero/all-ones runs (including arbitrarily long borrows).

use crate::complex::Complex;

const SIGNIFICAND_UNIT: f64 = 1.0 / ((1_u64 << 52) as f64);

/// A signed normalized binary64 significand and a separate binary exponent.
/// Zero has significand and exponent zero; every other significand has
/// magnitude in [1, 2). The exponent need not fit a native binary64 value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Scaled {
    pub(crate) mantissa: f64,
    pub(crate) exponent: i32,
}

impl Scaled {
    pub(crate) const ZERO: Self = Self {
        mantissa: 0.0,
        exponent: 0,
    };

    pub(crate) fn from_f64(value: f64) -> Self {
        Self::from_parts(value, 0)
    }

    /// Normalize a finite significand without scaling it into the native
    /// exponent range. The caller's exponent must fit i32 after normalization.
    pub(crate) fn from_parts(mantissa: f64, exponent: i32) -> Self {
        debug_assert!(mantissa.is_finite());
        let (coefficient, power, negative) = decode(mantissa);
        if coefficient == 0 {
            return Self::ZERO;
        }
        let leading = 63 - coefficient.leading_zeros();
        let significand = (coefficient << (52 - leading)) as f64 * SIGNIFICAND_UNIT;
        Self {
            mantissa: if negative { -significand } else { significand },
            exponent: exponent
                .checked_add(power + leading as i32)
                .expect("scaled binary exponent fits i32"),
        }
    }

    pub(crate) fn sqrt(self) -> Self {
        debug_assert!(self.mantissa >= 0.0);
        if self.mantissa == 0.0 {
            return Self::ZERO;
        }
        let half = self.exponent.div_euclid(2);
        Self::from_parts(
            (self.mantissa
                * if self.exponent.rem_euclid(2) == 0 {
                    1.0
                } else {
                    2.0
                })
            .sqrt(),
            half,
        )
    }

    /// Divide normalized parts before combining their exponents. In
    /// particular, neither an overflowing numerator nor divisor is formed.
    pub(crate) fn divided_by(self, divisor: Self) -> Self {
        debug_assert!(divisor.mantissa != 0.0);
        Self::from_parts(
            self.mantissa / divisor.mantissa,
            self.exponent
                .checked_sub(divisor.exponent)
                .expect("scaled quotient exponent fits i32"),
        )
    }

    /// Pack each final value independently. Subnormal output is rounded to
    /// nearest, ties to even, without constructing a tiny power-of-two factor.
    pub(crate) fn to_f64(self) -> f64 {
        if self.mantissa == 0.0 {
            return 0.0;
        }
        debug_assert!(self.mantissa.is_finite());
        debug_assert!((1.0..2.0).contains(&self.mantissa.abs()));
        let sign = self.mantissa.to_bits() & (1_u64 << 63);
        let fraction = self.mantissa.to_bits() & ((1_u64 << 52) - 1);
        if self.exponent > 1023 {
            return f64::from_bits(sign | (0x7ff_u64 << 52));
        }
        if self.exponent >= -1022 {
            return f64::from_bits(sign | ((self.exponent + 1023) as u64) << 52 | fraction);
        }
        if self.exponent < -1075 {
            return f64::from_bits(sign);
        }
        let shift = (-1022 - self.exponent) as u32;
        let coefficient = fraction | (1_u64 << 52);
        let mut rounded = coefficient >> shift;
        let below = coefficient & ((1_u64 << shift) - 1);
        let halfway = 1_u64 << (shift - 1);
        if below > halfway || (below == halfway && rounded & 1 != 0) {
            rounded += 1;
        }
        // Carry out of the largest subnormal is the smallest normal's bits.
        f64::from_bits(sign | rounded)
    }
}

#[derive(Clone, Copy, Default)]
struct ShortProduct {
    words: [u32; 4],
    exponent: i32,
    negative: bool,
}

impl ShortProduct {
    fn start(self) -> i32 {
        self.exponent.div_euclid(32)
    }

    fn end(self) -> i32 {
        self.start() + 4
    }

    fn digit(self, bin: i32) -> u32 {
        let index = bin - self.start();
        if !(0..=4).contains(&index) {
            return 0;
        }
        let offset = self.exponent.rem_euclid(32) as u32;
        let low = self.words.get(index as usize).copied().unwrap_or(0);
        if offset == 0 {
            return low;
        }
        let previous = if index > 0 {
            self.words[(index - 1) as usize]
        } else {
            0
        };
        (low << offset) | (previous >> (32 - offset))
    }
}

/// A fixed bank of at most four finite products. It is reused between the
/// real and imaginary coordinates; no dense accumulator is initialized.
#[derive(Default)]
pub(crate) struct ScaledProductSum {
    products: [ShortProduct; 4],
    count: usize,
}

impl ScaledProductSum {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn clear(&mut self) {
        self.count = 0;
    }

    pub(crate) fn add_product(&mut self, a: f64, b: f64) {
        self.add_product_scaled(a, b, false, 0);
    }

    pub(crate) fn subtract_product(&mut self, a: f64, b: f64) {
        self.add_product_scaled(a, b, true, 0);
    }

    fn add_scaled_product(&mut self, a: Scaled, b: Scaled, negative: bool) {
        self.add_product_scaled(
            a.mantissa,
            b.mantissa,
            negative,
            a.exponent
                .checked_add(b.exponent)
                .expect("scaled product exponent fits i32"),
        );
    }

    /// Add (-1)^negative * a*b * 2^exponent_adjustment exactly. The finite
    /// operands and the adjusted product's exponent must fit this interface;
    /// exceeding the four-record capacity is a programming error.
    pub(crate) fn add_product_scaled(
        &mut self,
        a: f64,
        b: f64,
        negative: bool,
        exponent_adjustment: i32,
    ) {
        debug_assert!(a.is_finite() && b.is_finite());
        let (a, ae, an) = decode(a);
        let (b, be, bn) = decode(b);
        if a == 0 || b == 0 {
            return;
        }
        assert!(self.count < 4, "short product sum holds at most four terms");
        let product = u128::from(a) * u128::from(b);
        self.products[self.count] = ShortProduct {
            words: [
                product as u32,
                (product >> 32) as u32,
                (product >> 64) as u32,
                (product >> 96) as u32,
            ],
            exponent: (ae + be)
                .checked_add(exponent_adjustment)
                .expect("short product exponent fits i32"),
            negative: negative ^ an ^ bn,
        };
        self.count += 1;
    }

    /// Exact sign and zero classification followed by one binary64 rounding
    /// of the normalized magnitude. A nonzero exact sum cannot underflow here.
    pub(crate) fn scaled(&self) -> Scaled {
        if self.count == 0 {
            return Scaled::ZERO;
        }
        let mut nonzero = false;
        let carry = self.walk(false, |digit, _, _| nonzero |= digit != 0);
        if !nonzero && carry == 0 {
            return Scaled::ZERO;
        }
        let negative = carry < 0;
        let mut extraction = Extraction::default();
        let carry = self.walk(negative, |digit, bin, count| {
            extraction.run(digit, bin, count);
        });
        debug_assert_eq!(carry, 0);
        extraction.rounded(negative)
    }

    /// 4 u32 digits + carry fit i64 with carry in [-4, 4]; one empty word normalizes carry to 0/-1,
    /// making remaining gap words 0 or all-ones.
    fn walk(&self, negate: bool, mut emit: impl FnMut(u32, i32, i32)) -> i64 {
        const RADIX: i64 = 1_i64 << 32;
        let products = &self.products[..self.count];
        let mut bin = products.iter().map(|p| p.start()).min().unwrap_or(0);
        let end = products.iter().map(|p| p.end()).max().unwrap_or(0) + 2;
        let mut carry = 0_i64;
        while bin < end {
            let mut total = carry;
            let mut occupied = false;
            let mut next = end;
            for product in products {
                if (product.start()..=product.end()).contains(&bin) {
                    occupied = true;
                    let digit = i64::from(product.digit(bin));
                    total += if product.negative ^ negate {
                        -digit
                    } else {
                        digit
                    };
                } else if product.start() > bin {
                    next = next.min(product.start());
                }
            }
            let digit = total.rem_euclid(RADIX) as u32;
            carry = total.div_euclid(RADIX);
            emit(digit, bin, 1);
            bin += 1;
            if !occupied && bin < next {
                debug_assert!(carry == 0 || carry == -1);
                emit(if carry == 0 { 0 } else { u32::MAX }, bin, next - bin);
                bin = next;
            }
        }
        debug_assert!(carry == 0 || carry == -1);
        carry
    }
}

#[derive(Clone, Copy, Default)]
struct Window {
    low: u32,
    middle: u32,
    high: u32,
    sticky: bool,
}

#[derive(Default)]
struct Extraction {
    live: Window,
    last: Window,
    last_bin: i32,
}

impl Extraction {
    fn run(&mut self, digit: u32, bin: i32, count: i32) {
        if count < 3 {
            for index in 0..count {
                self.live.sticky |= self.live.low != 0;
                self.live.low = self.live.middle;
                self.live.middle = self.live.high;
                self.live.high = digit;
                if digit != 0 {
                    self.last = self.live;
                    self.last_bin = bin + index;
                }
            }
        } else {
            self.live.sticky |= self.live.low != 0
                || self.live.middle != 0
                || self.live.high != 0
                || (count > 3 && digit != 0);
            self.live.low = digit;
            self.live.middle = digit;
            self.live.high = digit;
            if digit != 0 {
                self.last = self.live;
                self.last_bin = bin + count - 1;
            }
        }
    }

    fn rounded(self, negative: bool) -> Scaled {
        debug_assert_ne!(self.last.high, 0);
        let bits = (u128::from(self.last.high) << 64)
            | (u128::from(self.last.middle) << 32)
            | u128::from(self.last.low);
        // Even a one-bit high word leaves 65 significant snapshot bits.
        let width = 128 - bits.leading_zeros();
        let shift = width - 53;
        let mut coefficient = (bits >> shift) as u64;
        let below = bits & ((1_u128 << shift) - 1);
        let halfway = 1_u128 << (shift - 1);
        if below > halfway || (below == halfway && (self.last.sticky || coefficient & 1 != 0)) {
            coefficient += 1;
        }
        let mut exponent = self
            .last_bin
            .checked_mul(32)
            .and_then(|base| base.checked_add(width as i32 - 65))
            .expect("scaled sum exponent fits i32");
        if coefficient == 1_u64 << 53 {
            coefficient >>= 1;
            exponent += 1;
        }
        let mantissa = coefficient as f64 * SIGNIFICAND_UNIT;
        Scaled {
            mantissa: if negative { -mantissa } else { mantissa },
            exponent,
        }
    }
}

/// Decode a finite binary64 as sign * coefficient * 2^exponent. The integer
/// coefficient has at most 53 bits, including for subnormal input.
fn decode(value: f64) -> (u64, i32, bool) {
    let bits = value.to_bits();
    let field = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1_u64 << 52) - 1);
    (
        if field == 0 {
            fraction
        } else {
            fraction | (1_u64 << 52)
        },
        if field == 0 { -1074 } else { field - 1075 },
        bits >> 63 != 0,
    )
}

/// Principal root of separately scaled coordinates. Only the bounded radius
/// calculation may discard a tiny coordinate. The original imaginary scale
/// supplies the small component, so cancellation cannot erase it.
pub(crate) fn principal_root_from_scaled_parts(x: Scaled, y: Scaled) -> Complex {
    let (re, im) = principal_root_scaled_parts(x, y);
    Complex::new(re.to_f64(), im.to_f64())
}

/// Keep both root components scaled for a subsequent quotient. An
/// intermediate root component may exceed the native range while that
/// quotient remains finite.
pub(crate) fn principal_root_scaled_parts(x: Scaled, y: Scaled) -> (Scaled, Scaled) {
    if x.mantissa == 0.0 && y.mantissa == 0.0 {
        return (Scaled::ZERO, Scaled::ZERO);
    }
    let largest = match (x.mantissa == 0.0, y.mantissa == 0.0) {
        (true, _) => y.exponent,
        (_, true) => x.exponent,
        _ => x.exponent.max(y.exponent),
    };
    let half = largest.div_euclid(2);
    let u = Scaled::from_parts(x.mantissa.abs(), x.exponent - 2 * half).to_f64();
    let v = Scaled::from_parts(y.mantissa.abs(), y.exponent - 2 * half).to_f64();
    let h = ((u.hypot(v) + u) / 2.0).sqrt();
    let large = Scaled::from_parts(h, half);
    let small = Scaled::from_parts(y.mantissa.abs() / (2.0 * h), y.exponent - half);
    let (re, mut im) = if x.mantissa < 0.0 {
        (small, large)
    } else {
        (large, small)
    };
    if y.mantissa < 0.0 && im.mantissa != 0.0 {
        im.mantissa = -im.mantissa;
    }
    (re, im)
}

fn squared_sum_parts(a: Complex, b: Complex, bank: &mut ScaledProductSum) -> (Scaled, Scaled) {
    bank.clear();
    bank.add_product(a.re, a.re);
    bank.subtract_product(a.im, a.im);
    bank.add_product(b.re, b.re);
    bank.subtract_product(b.im, b.im);
    let x = bank.scaled();
    bank.clear();
    bank.add_product_scaled(a.re, a.im, false, 1);
    bank.add_product_scaled(b.re, b.im, false, 1);
    (x, bank.scaled())
}

/// Finite complex sqrt(a*a+b*b), with exact cancellation in each radicand
/// coordinate. The caller preserves real, nonfinite and zero-operand routes.
pub(crate) fn finite_hypot(a: Complex, b: Complex) -> Complex {
    let mut bank = ScaledProductSum::new();
    let (x, y) = squared_sum_parts(a, b, &mut bank);
    principal_root_from_scaled_parts(x, y)
}

/// Finite complex (a*da+b*db)/sqrt(a*a+b*b) on Hypot's principal branch: exact product cancellation
/// precedes coordinate extraction, keeping intermediates scaled until the final quotient (zero root
/// stays undefined).
pub(crate) fn finite_hypot_slope(a: Complex, b: Complex, da: Complex, db: Complex) -> Complex {
    let mut bank = ScaledProductSum::new();
    let (x, y) = squared_sum_parts(a, b, &mut bank);
    let (hr, hi) = principal_root_scaled_parts(x, y);
    if hr.mantissa == 0.0 && hi.mantissa == 0.0 {
        return Complex::NAN;
    }

    bank.clear();
    bank.add_product(a.re, da.re);
    bank.subtract_product(a.im, da.im);
    bank.add_product(b.re, db.re);
    bank.subtract_product(b.im, db.im);
    let nr = bank.scaled();
    bank.clear();
    bank.add_product(a.re, da.im);
    bank.add_product(a.im, da.re);
    bank.add_product(b.re, db.im);
    bank.add_product(b.im, db.re);
    let ni = bank.scaled();

    bank.clear();
    bank.add_scaled_product(hr, hr, false);
    bank.add_scaled_product(hi, hi, false);
    let denominator = bank.scaled();
    bank.clear();
    bank.add_scaled_product(nr, hr, false);
    bank.add_scaled_product(ni, hi, false);
    let re = bank.scaled().divided_by(denominator).to_f64();
    bank.clear();
    bank.add_scaled_product(ni, hr, false);
    bank.add_scaled_product(nr, hi, true);
    let im = bank.scaled().divided_by(denominator).to_f64();
    Complex::new(re, im)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::c;

    fn scaled(mantissa: f64, exponent: i32) -> Scaled {
        Scaled::from_parts(mantissa, exponent)
    }

    fn power(exponent: i32) -> f64 {
        scaled(1.0, exponent).to_f64()
    }

    #[track_caller]
    fn close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() <= expected.abs() * 4.0 * f64::EPSILON,
            "{actual:?} != {expected:?}"
        );
    }

    #[track_caller]
    fn close_complex(actual: Complex, re: f64, im: f64) {
        close(actual.re, re);
        close(actual.im, im);
    }

    #[test]
    fn sharp_cancellation_keeps_small_cross_products_and_exact_zero() {
        let (huge, tiny) = (power(1000), power(-1000));
        let (a, b) = (c(huge, tiny), c(tiny, huge));
        let root = finite_hypot(a, b);
        close_complex(root, 2.0_f64.sqrt(), 2.0_f64.sqrt());
        assert_eq!(finite_hypot(a, c(-tiny, huge)), Complex::ZERO);
        let conjugate = finite_hypot(c(huge, -tiny), c(tiny, -huge));
        assert_eq!((root.re, root.im), (conjugate.re, -conjugate.im));
    }

    #[test]
    fn scaled_packing_rounds_subnormals_once_and_handles_extremes() {
        for value in [
            f64::from_bits(1),
            f64::from_bits(3),
            f64::MIN_POSITIVE,
            f64::MAX,
            -f64::MAX,
            power(-1000),
            power(1000),
        ] {
            assert_eq!(Scaled::from_f64(value).to_f64().to_bits(), value.to_bits());
        }
        assert_eq!(scaled(1.0, -1075).to_f64(), 0.0);
        for (m, e, bits) in [
            (1.0 + f64::EPSILON, -1075, 1),
            (1.5, -1074, 2),
            (1.25, -1073, 2),
            (1.75, -1073, 4),
        ] {
            assert_eq!(scaled(m, e).to_f64().to_bits(), bits);
        }
        assert_eq!(scaled(1.0, 1024).to_f64(), f64::INFINITY);
    }

    #[test]
    fn root_keeps_separate_component_scales_and_principal_axis() {
        for (re, im, expected) in [
            (
                scaled(1.0, 2000),
                scaled(1.0, 1),
                c(power(1000), power(-1000)),
            ),
            (scaled(-1.0, 2048), Scaled::ZERO, c(0.0, f64::INFINITY)),
            (
                scaled(-1.0, 2000),
                scaled(-1.0, 1),
                c(power(-1000), -power(1000)),
            ),
            (scaled(1.0, 2048), scaled(1.0, 1025), c(f64::INFINITY, 1.0)),
        ] {
            assert_eq!(principal_root_from_scaled_parts(re, im), expected);
        }
        let minimum = f64::from_bits(1);
        assert_eq!(
            finite_hypot(c(minimum, minimum), Complex::ZERO),
            c(minimum, minimum)
        );
    }

    #[test]
    fn normalized_square_root_and_quotient_do_not_narrow_intermediates() {
        let mut numerator = ScaledProductSum::new();
        numerator.add_product(power(1000), power(1000));
        let mut denominator = ScaledProductSum::new();
        denominator.add_product(power(1000), power(1000));
        assert_eq!(
            numerator.scaled().divided_by(denominator.scaled()).to_f64(),
            1.0
        );
        assert_eq!(denominator.scaled().sqrt().to_f64(), power(1000));
        assert_eq!(scaled(1.0, -2000).sqrt().to_f64(), power(-1000));
    }

    #[test]
    fn hypot_slope_keeps_extreme_real_and_complex_denominators_scaled() {
        for coordinate in [1e308, f64::MAX, -1e308, -f64::MAX] {
            let value = Complex::real(coordinate);
            let slope = finite_hypot_slope(value, value, Complex::ONE, Complex::ONE);
            close(slope.re, 2.0_f64.sqrt().copysign(coordinate));
            assert_eq!(slope.im, 0.0);
        }
        let (value, direction) = (c(f64::MAX, f64::MAX), c(1.0, 1.0));
        close_complex(
            finite_hypot_slope(value, value, direction, direction),
            2.0_f64.sqrt(),
            2.0_f64.sqrt(),
        );
        let (small, large) = (Complex::real(power(-1000)), Complex::real(power(1000)));
        assert_eq!(
            finite_hypot_slope(small, large, large, Complex::ZERO),
            small
        );
        let slope = finite_hypot_slope(small, small, large, large);
        close(slope.re, 2.0_f64.sqrt() * power(1000));
        assert_eq!(slope.im, 0.0);
    }

    #[test]
    fn hypot_slope_cancels_exact_numerators_before_range_narrowing() {
        let huge = Complex::real(f64::MAX);
        assert_eq!(
            finite_hypot_slope(huge, huge, huge, Complex::real(-f64::MAX)),
            Complex::ZERO,
        );
        let (a, b) = (c(power(1000), power(-1000)), c(power(-1000), power(1000)));
        // a*da+b*db is exactly 4i although every large square overflows.
        close_complex(
            finite_hypot_slope(a, b, a, b),
            2.0_f64.sqrt(),
            2.0_f64.sqrt(),
        );
    }

    #[test]
    fn hypot_slope_preserves_principal_branch_conjugacy_and_undefined_zero() {
        let direction = c(2.0, 1.0);
        let slope = finite_hypot_slope(c(3.0, 4.0), Complex::ZERO, direction, Complex::ZERO);
        close_complex(slope, 2.0, 1.0);
        let conjugate =
            finite_hypot_slope(c(3.0, -4.0), Complex::ZERO, c(2.0, -1.0), Complex::ZERO);
        assert_eq!((slope.re, slope.im), (conjugate.re, -conjugate.im));
        close_complex(
            finite_hypot_slope(c(-3.0, 4.0), Complex::ZERO, direction, Complex::ZERO),
            -2.0,
            -1.0,
        );
        assert_eq!(
            finite_hypot_slope(
                c(0.0, power(1000)),
                Complex::ZERO,
                Complex::I,
                Complex::ZERO
            ),
            Complex::I
        );
        assert!(finite_hypot_slope(Complex::ONE, Complex::I, Complex::ONE, Complex::ZERO).is_nan());
        assert!(
            finite_hypot_slope(Complex::ZERO, Complex::ZERO, Complex::ZERO, Complex::ZERO).is_nan()
        );
    }

    // An independent dense signed-magnitude oracle lives only in tests.
    // It adds each exact coefficient into positive/negative arrays, compares
    // them, subtracts with borrow, then reads individual bits for rounding.
    fn oracle(terms: &[(f64, f64, bool, i32)]) -> Scaled {
        const ANCHOR: i32 = -2304;
        const WORDS: usize = 144;
        let mut positive = [0_u32; WORDS];
        let mut negative = [0_u32; WORDS];
        for &(a, b, subtract, shift) in terms {
            let (a, ae, an) = decode(a);
            let (b, be, bn) = decode(b);
            let product = u128::from(a) * u128::from(b);
            let place = ae + be + shift - ANCHOR;
            let bank = if subtract ^ an ^ bn {
                &mut negative
            } else {
                &mut positive
            };
            for bit in 0..106 {
                if product & (1_u128 << bit) != 0 {
                    let offset = place as usize + bit;
                    let mut index = offset / 32;
                    let mut carry = 1_u64 << (offset % 32);
                    while carry != 0 {
                        let value = u64::from(bank[index]) + carry;
                        bank[index] = value as u32;
                        carry = value >> 32;
                        index += 1;
                    }
                }
            }
        }
        let ordering = positive.iter().rev().cmp(negative.iter().rev());
        if ordering.is_eq() {
            return Scaled::ZERO;
        }
        let is_negative = ordering.is_lt();
        let (mut magnitude, subtract) = if is_negative {
            (negative, positive)
        } else {
            (positive, negative)
        };
        let mut borrow = false;
        for index in 0..WORDS {
            let (first, first_borrow) = magnitude[index].overflowing_sub(subtract[index]);
            let (last, last_borrow) = first.overflowing_sub(u32::from(borrow));
            magnitude[index] = last;
            borrow = first_borrow || last_borrow;
        }
        assert!(!borrow);
        let highest = magnitude.iter().rposition(|&word| word != 0).unwrap();
        let top = highest * 32 + 31 - magnitude[highest].leading_zeros() as usize;
        let bit = |index: usize| magnitude[index / 32] >> (index % 32) & 1;
        let mut coefficient = 0_u64;
        for index in 0..53 {
            coefficient = (coefficient << 1) | u64::from(bit(top - index));
        }
        let guard = bit(top - 53);
        let sticky = (0..top - 53).any(|index| bit(index) != 0);
        if guard != 0 && (sticky || coefficient & 1 != 0) {
            coefficient += 1;
        }
        Scaled::from_parts(
            if is_negative {
                -(coefficient as f64)
            } else {
                coefficient as f64
            },
            ANCHOR + top as i32 - 52,
        )
    }

    fn check(terms: &[(f64, f64, bool, i32)]) {
        let mut bank = ScaledProductSum::new();
        for &(a, b, negative, shift) in terms {
            bank.add_product_scaled(a, b, negative, shift);
        }
        assert_eq!(bank.scaled(), oracle(terms), "terms: {terms:?}");
    }

    #[test]
    fn sparse_stream_matches_dense_oracle_at_edges_carries_borrows_and_ties() {
        let minimum = f64::from_bits(1);
        let maximum = f64::MAX;
        for shift in [0, 1, 31] {
            for a in [minimum, f64::MIN_POSITIVE, 1.0, power(1000), maximum] {
                for b in [minimum, 1.0 + f64::EPSILON, maximum] {
                    check(&[(a, b, false, shift), (minimum, minimum, true, 0)]);
                    check(&[(a, b, true, shift), (minimum, minimum, false, 0)]);
                }
            }
        }
        check(&[(maximum, maximum, false, 0); 4]);
        check(&[
            (power(1000), power(1000), false, 0),
            (minimum, minimum, true, 0),
        ]);
        check(&[(1.0, 1.0, false, 0), (1.0, power(-53), false, 0)]);
        check(&[
            (1.0 + f64::EPSILON, 1.0, false, 0),
            (1.0, power(-53), false, 0),
        ]);
        for negative in [false, true] {
            check(&[
                (1.0, 1.0, false, 0),
                (1.0, power(-53), false, 0),
                (minimum, minimum, negative, 0),
            ]);
        }
    }

    #[test]
    fn run_extraction_matches_individual_words_for_short_and_long_runs() {
        for length in [1, 2, 3, 4, 31, 132] {
            for digit in [0, u32::MAX] {
                let mut sparse = Extraction::default();
                let mut dense = Extraction::default();
                sparse.run(7, -5, 1);
                dense.run(7, -5, 1);
                sparse.run(digit, -4, length);
                for index in 0..length {
                    dense.run(digit, -4 + index, 1);
                }
                sparse.run(1, length - 4, 1);
                dense.run(1, length - 4, 1);
                assert_eq!(sparse.rounded(false), dense.rounded(false));
            }
        }
    }

    #[test]
    fn sparse_stream_matches_integer_oracle_for_mixed_significands_and_supports() {
        let mut seed = 0x1234_5678_9abc_def0_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..128 {
            let mut terms = [(0.0, 0.0, false, 0); 4];
            for term in &mut terms {
                let a = next();
                let b = next();
                // Explicit finite exponent fields cover normals and, when
                // zero, subnormals without relying on random NaN filtering.
                let finite = |bits: u64| {
                    f64::from_bits(
                        (bits & ((1_u64 << 63) | ((1_u64 << 52) - 1)))
                            | (((bits >> 52) % 2047) << 52),
                    )
                };
                *term = (finite(a), finite(b), next() & 1 != 0, (next() % 32) as i32);
            }
            check(&terms);
        }
    }
}
