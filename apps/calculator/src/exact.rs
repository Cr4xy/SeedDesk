//! Evaluates name-free expressions over exact `ratio * base^power` values before falling back to
//! `crate::eval`.
//! All-or-nothing: any declined subexpression hands the whole expression to `eval` so rounded
//! values never mix in.

use std::cmp::Ordering;

use crate::eval::{evaluate_within, Angle, Point, ANSWER_TERMS};
use crate::expr::{BinaryOp, Expr, Function, Series};
use crate::whole;

/// The most terms the series of one line may count exactly. Ratios of whole
/// numbers outgrow what is held here long before this in any series that does
/// not cancel, so going on would only be a slower way of declining.
const EXACT_TERMS: i128 = 10_000;

pub fn value(expr: &Expr, angle: Angle) -> f64 {
    value_with_exactness(expr, angle).0
}

/// Work out one calculation that has no names in it, also reporting whether
/// the returned `f64` equals the expression's exact rational value with zero
/// rounding error.
pub(crate) fn value_with_exactness(expr: &Expr, angle: Angle) -> (f64, bool) {
    let simplified = crate::simplify::simplify(expr);
    let expr = simplified.as_ref().unwrap_or(expr);
    match exactly(expr) {
        Some(exact) => {
            let value = exact.to_f64();
            let exact_binary = exact
                .ratio()
                .is_some_and(|ratio| Ratio::from_binary(value) == Some(ratio));
            (value, exact_binary)
        }
        None => (
            evaluate_within(expr, Point::ORIGIN, angle, ANSWER_TERMS),
            false,
        ),
    }
}

/// Collapse a closed expression into a tiny exact integer or fraction AST when
/// exact rational arithmetic solves it cleanly (`1/3`, `sqrt(2)^2 -> 2`, `0.1+0.2 -> 3/10`).
pub(crate) fn exact_rational_expr(expr: &Expr) -> Option<Expr> {
    let simplified = crate::simplify::simplify(expr);
    let expr = simplified.as_ref().unwrap_or(expr);
    let ratio = exactly(expr)?.ratio()?;
    const EXACT_F64_INT: i128 = 1_i128 << 52;
    if ratio.numerator().abs() > EXACT_F64_INT || ratio.denominator() > EXACT_F64_INT {
        return None;
    }
    if ratio.denominator() == 1 {
        Some(Expr::Number(ratio.numerator() as f64))
    } else {
        Some(Expr::Binary {
            op: BinaryOp::Divide,
            left: Box::new(Expr::Number(ratio.numerator() as f64)),
            right: Box::new(Expr::Number(ratio.denominator() as f64)),
        })
    }
}

/// Reduced rational (`i128` numerator/denominator).
/// All operations are checked and return `None` on overflow rather than wrapping, avoiding silent
/// corruption worse than float rounding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ratio {
    numerator: i128,
    /// Always above zero, so the sign of the ratio is the numerator's.
    denominator: i128,
}

impl Ratio {
    pub(crate) const ZERO: Self = Self {
        numerator: 0,
        denominator: 1,
    };
    pub(crate) const ONE: Self = Self {
        numerator: 1,
        denominator: 1,
    };
    pub(crate) const HALF: Self = Self {
        numerator: 1,
        denominator: 2,
    };
    pub(crate) const THIRD: Self = Self {
        numerator: 1,
        denominator: 3,
    };

    /// One ratio in lowest terms, or nothing when there is no such ratio: a
    /// denominator of zero, or a number with no negative of itself.
    pub(crate) fn new(numerator: i128, denominator: i128) -> Option<Self> {
        if denominator == 0 || numerator == i128::MIN || denominator == i128::MIN {
            return None;
        }
        let (numerator, denominator) = if denominator < 0 {
            (-numerator, -denominator)
        } else {
            (numerator, denominator)
        };
        let shared = as_signed(gcd(numerator.unsigned_abs(), denominator.unsigned_abs()))?;
        Some(Self {
            numerator: numerator / shared,
            denominator: denominator / shared,
        })
    }

    /// The exact binary value of a finite coefficient, without decimal
    /// reinterpretation. Decline when its ratio exceeds the checked integers.
    pub(crate) fn from_binary(value: f64) -> Option<Self> {
        if !value.is_finite() {
            return None;
        }
        if value == 0.0 {
            return Some(Self::ZERO);
        }
        let bits = value.to_bits();
        let exponent = ((bits >> 52) & 0x7ff) as i32;
        let mut mantissa = bits & ((1_u64 << 52) - 1);
        let mut power = if exponent == 0 {
            -1074
        } else {
            exponent - 1023 - 52
        };
        if exponent != 0 {
            mantissa |= 1_u64 << 52;
        }
        let zeros = mantissa.trailing_zeros();
        mantissa >>= zeros;
        power += zeros as i32;
        let mut numerator = i128::from(mantissa);
        let denominator = if power < 0 {
            1_i128.checked_shl(power.unsigned_abs())?
        } else {
            1
        };
        if denominator <= 0 {
            return None;
        }
        if power >= 0 {
            let factor = 1_i128.checked_shl(power as u32)?;
            if factor <= 0 {
                return None;
            }
            numerator = numerator.checked_mul(factor)?;
        }
        if value.is_sign_negative() {
            numerator = numerator.checked_neg()?;
        }
        Self::new(numerator, denominator)
    }

    pub(crate) const fn from_whole(value: i128) -> Self {
        Self {
            numerator: value,
            denominator: 1,
        }
    }

    pub(crate) const fn numerator(self) -> i128 {
        self.numerator
    }

    pub(crate) const fn denominator(self) -> i128 {
        self.denominator
    }

    pub(crate) const fn is_zero(self) -> bool {
        self.numerator == 0
    }

    pub(crate) const fn is_one(self) -> bool {
        self.numerator == 1 && self.denominator == 1
    }

    pub(crate) const fn is_negative(self) -> bool {
        self.numerator < 0
    }

    pub(crate) const fn is_positive(self) -> bool {
        self.numerator > 0
    }

    pub(crate) const fn as_whole(self) -> Option<i128> {
        if self.denominator == 1 {
            Some(self.numerator)
        } else {
            None
        }
    }

    pub(crate) fn plus(self, other: Self) -> Option<Self> {
        // The denominators are reduced against each other first, so adding
        // halves and quarters does not run up a denominator of eight.
        let shared = as_signed(gcd(
            self.denominator.unsigned_abs(),
            other.denominator.unsigned_abs(),
        ))?;
        let step = other.denominator / shared;
        let left = self.numerator.checked_mul(step)?;
        let right = other.numerator.checked_mul(self.denominator / shared)?;
        Self::new(
            left.checked_add(right)?,
            self.denominator.checked_mul(step)?,
        )
    }

    pub(crate) fn negated(self) -> Option<Self> {
        Self::new(self.numerator.checked_neg()?, self.denominator)
    }

    pub(crate) fn minus(self, other: Self) -> Option<Self> {
        self.plus(other.negated()?)
    }

    pub(crate) fn times(self, other: Self) -> Option<Self> {
        // Crossing the two reductions keeps the products as small as they can
        // be, which is what decides whether a long calculation stays exact.
        let left = as_signed(gcd(
            self.numerator.unsigned_abs(),
            other.denominator.unsigned_abs(),
        ))?;
        let right = as_signed(gcd(
            other.numerator.unsigned_abs(),
            self.denominator.unsigned_abs(),
        ))?;
        Self::new(
            (self.numerator / left).checked_mul(other.numerator / right)?,
            (self.denominator / right).checked_mul(other.denominator / left)?,
        )
    }

    pub(crate) fn reciprocal(self) -> Option<Self> {
        Self::new(self.denominator, self.numerator)
    }

    pub(crate) fn divided_by(self, other: Self) -> Option<Self> {
        self.times(other.reciprocal()?)
    }

    pub(crate) fn power(self, exponent: i128) -> Option<Self> {
        if exponent < 0 {
            return self.reciprocal()?.power(exponent.checked_neg()?);
        }
        let mut result = Self::ONE;
        let mut base = self;
        let mut left = exponent;
        while left > 0 {
            crate::work::checkpoint();
            if left & 1 == 1 {
                result = result.times(base)?;
            }
            left >>= 1;
            if left > 0 {
                base = base.times(base)?;
            }
        }
        Some(result)
    }

    pub(crate) fn floor(self) -> Option<i128> {
        let quotient = self.numerator / self.denominator;
        if self.numerator % self.denominator != 0 && self.is_negative() {
            quotient.checked_sub(1)
        } else {
            Some(quotient)
        }
    }

    fn compare(self, other: Self) -> Option<Ordering> {
        let left = self.numerator.checked_mul(other.denominator)?;
        let right = other.numerator.checked_mul(self.denominator)?;
        Some(left.cmp(&right))
    }

    /// Converts to `f64` with a single round-to-nearest-even via bit-by-bit division and a sticky
    /// bit.
    /// Avoids double-rounding when terms exceed 53 bits (e.g. 80-bit ratios in step 6 of Newton's
    /// `sqrt(2)`).
    pub(crate) fn to_f64(self) -> f64 {
        const EXACT: u128 = 1 << 53;
        let magnitude = self.numerator.unsigned_abs();
        let below = self.denominator.unsigned_abs();
        let sign = if self.numerator < 0 { -1.0 } else { 1.0 };
        if magnitude < EXACT && below < EXACT {
            return sign * (magnitude as f64 / below as f64);
        }
        let mut quotient = magnitude / below;
        let mut rest = magnitude % below;
        let mut exponent = 0_i32;
        // 55 bits: 53 significand + 1 rounding bit + 1 for uniform shifting.
        while quotient < 1 << 54 && exponent > -1_200 {
            crate::work::checkpoint();
            // `rest` is below a positive i128, so doubling it stays in range.
            rest <<= 1;
            quotient <<= 1;
            if rest >= below {
                rest -= below;
                quotient |= 1;
            }
            exponent -= 1;
        }
        let mut sticky = rest != 0;
        while quotient >= 1 << 55 {
            crate::work::checkpoint();
            sticky |= quotient & 1 == 1;
            quotient >>= 1;
            exponent += 1;
        }
        let mut mantissa = quotient >> 2;
        let round = (quotient >> 1) & 1 == 1;
        sticky |= quotient & 1 == 1;
        if round && (sticky || mantissa & 1 == 1) {
            mantissa += 1;
        }
        sign * mantissa as f64 * 2_f64.powi(exponent + 2)
    }
}

/// Canonical `factor * base^power` value normalized by `settle` so equivalent forms match (e.g.
/// `sqrt(8)` becomes `2*sqrt(2)`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Exact {
    factor: Ratio,
    /// What the root is taken of: above zero always, and exactly one when
    /// there is no root.
    base: Ratio,
    /// Which root, written as the power it raises the base to: above zero and
    /// below one, or zero when there is no root.
    power: Ratio,
}

impl Exact {
    const fn of(value: Ratio) -> Self {
        Self {
            factor: value,
            base: Ratio::ONE,
            power: Ratio::ZERO,
        }
    }

    fn ratio(self) -> Option<Ratio> {
        self.power.is_zero().then_some(self.factor)
    }

    /// A root is above zero, so the sign of the number is the factor's.
    const fn is_negative(self) -> bool {
        self.factor.is_negative()
    }

    fn plus(self, other: Self) -> Option<Self> {
        if self.factor.is_zero() {
            return Some(other);
        }
        if other.factor.is_zero() {
            return Some(self);
        }
        // Two roots add only when they are the same root; `1 + √2` is a number
        // of a kind this does not hold, and is handed over rather than guessed
        // at.
        if self.base != other.base || self.power != other.power {
            return None;
        }
        settle(self.factor.plus(other.factor)?, self.base, self.power)
    }

    fn negated(self) -> Option<Self> {
        Some(Self {
            factor: self.factor.negated()?,
            ..self
        })
    }

    fn minus(self, other: Self) -> Option<Self> {
        self.plus(other.negated()?)
    }

    fn times(self, other: Self) -> Option<Self> {
        let factor = self.factor.times(other.factor)?;
        if factor.is_zero() {
            return Some(Self::of(Ratio::ZERO));
        }
        let (base, power) = if self.power.is_zero() {
            (other.base, other.power)
        } else if other.power.is_zero() {
            (self.base, self.power)
        } else if self.base == other.base {
            (self.base, self.power.plus(other.power)?)
        } else {
            // Two different roots are written over the one root both of them
            // fit into: `√2 · ∛3` is the sixth root of `8 · 9`.
            let root = lcm(self.power.denominator, other.power.denominator)?;
            let left = self.base.power(
                self.power
                    .numerator
                    .checked_mul(root / self.power.denominator)?,
            )?;
            let right = other.base.power(
                other
                    .power
                    .numerator
                    .checked_mul(root / other.power.denominator)?,
            )?;
            (left.times(right)?, Ratio::new(1, root)?)
        };
        settle(factor, base, power)
    }

    fn reciprocal(self) -> Option<Self> {
        let factor = self.factor.reciprocal()?;
        if self.power.is_zero() {
            return Some(Self::of(factor));
        }
        settle(factor, self.base, self.power.negated()?)
    }

    fn divided_by(self, other: Self) -> Option<Self> {
        self.times(other.reciprocal()?)
    }

    fn raised_to(self, exponent: Ratio) -> Option<Self> {
        if exponent.is_zero() {
            return Some(Self::of(Ratio::ONE));
        }
        let factor = raised(self.factor, exponent)?;
        if self.power.is_zero() {
            return Some(factor);
        }
        // The powers are multiplied rather than the bases raised, so fifty-one
        // squarings of `2^(1/2^51)` walk the exponent back to one instead of
        // building a base nothing could hold.
        factor.times(settle(Ratio::ONE, self.base, self.power.times(exponent)?)?)
    }

    fn compare(self, other: Self) -> Option<Ordering> {
        if self.base == other.base && self.power == other.power {
            return self.factor.compare(other.factor);
        }
        None
    }

    fn to_f64(self) -> f64 {
        if self.power.is_zero() {
            return self.factor.to_f64();
        }
        let base = self.base.to_f64();
        // Match eval's sqrt/cbrt rounding instead of powf.
        let radical = if self.power == Ratio::HALF {
            base.sqrt()
        } else if self.power == Ratio::THIRD {
            base.cbrt()
        } else {
            base.powf(self.power.to_f64())
        };
        self.factor.to_f64() * radical
    }
}

/// Normalizes `factor * base^power` so `0 < power < 1` (pulling whole powers into `factor`) and
/// extracts any perfect power from `base` (e.g. `8^(1/2)` -> `2*sqrt(2)`).
fn settle(factor: Ratio, base: Ratio, power: Ratio) -> Option<Exact> {
    let mut factor = factor;
    let mut base = base;
    let mut power = power;
    if base.is_zero() {
        // Zero to a positive power is zero; zero to any other is a thing
        // floating point says better than this does.
        return power.is_positive().then_some(Exact::of(Ratio::ZERO));
    }
    if base.is_negative() {
        return None;
    }
    // A base reduces at most once and the whole part comes out at most once
    // after that, so this settles long before it runs out of turns.
    for _ in 0..8 {
        crate::work::checkpoint();
        if factor.is_zero() {
            return Some(Exact::of(Ratio::ZERO));
        }
        if power.is_zero() || base.is_one() {
            return Some(Exact::of(factor));
        }
        let whole_part = power.floor()?;
        if whole_part != 0 {
            factor = factor.times(base.power(whole_part)?)?;
            power = power.minus(Ratio::from_whole(whole_part))?;
            continue;
        }
        let root = perfect_power(base);
        if root <= 1 {
            return Some(Exact {
                factor,
                base,
                power,
            });
        }
        base = nth_root(base, root)?;
        power = power.times(Ratio::from_whole(i128::from(root)))?;
    }
    None
}

fn raised(value: Ratio, exponent: Ratio) -> Option<Exact> {
    if value.is_zero() {
        return exponent.is_positive().then_some(Exact::of(Ratio::ZERO));
    }
    if value.is_one() {
        return Some(Exact::of(Ratio::ONE));
    }
    if value.is_negative() {
        // An even root of a negative number is not a real number at all. An
        // odd one is the real root it has, which is the same branch `cbrt(−8)`
        // answers with elsewhere in the calculator.
        if is_even(exponent.denominator) {
            return None;
        }
        let magnitude = raised(value.negated()?, exponent)?;
        return if is_even(exponent.numerator) {
            Some(magnitude)
        } else {
            magnitude.negated()
        };
    }
    settle(
        Ratio::ONE,
        value.power(exponent.numerator)?,
        Ratio::new(1, exponent.denominator)?,
    )
}

const fn is_even(value: i128) -> bool {
    value % 2 == 0
}

fn gcd(mut left: u128, mut right: u128) -> u128 {
    while right != 0 {
        crate::work::checkpoint();
        let next = left % right;
        left = right;
        right = next;
    }
    if left == 0 {
        1
    } else {
        left
    }
}

fn lcm(left: i128, right: i128) -> Option<i128> {
    let shared = as_signed(gcd(left.unsigned_abs(), right.unsigned_abs()))?;
    (left / shared).checked_mul(right)
}

fn as_signed(value: u128) -> Option<i128> {
    i128::try_from(value).ok()
}

/// The largest power one whole number is of another: 3 for 8, 6 for 64, and 1
/// for anything that is no power at all. One is every power of itself, and
/// answers zero to say so.
fn whole_power_exponent(value: u128) -> u32 {
    if value <= 1 {
        return 0;
    }
    // Nothing is a higher power of anything than it is a power of two.
    let most = 127 - value.leading_zeros();
    for exponent in (2..=most).rev() {
        crate::work::checkpoint();
        if integer_root(value, exponent).is_some() {
            return exponent;
        }
    }
    1
}

fn perfect_power(base: Ratio) -> u32 {
    let numerator = whole_power_exponent(base.numerator.unsigned_abs());
    let denominator = whole_power_exponent(base.denominator.unsigned_abs());
    match (numerator, denominator) {
        (0, other) | (other, 0) => other,
        (left, right) => u32::try_from(gcd(u128::from(left), u128::from(right)))
            .expect("a power of a whole number is smaller than the number"),
    }
}

fn integer_root(value: u128, exponent: u32) -> Option<u128> {
    if exponent == 0 {
        return None;
    }
    if exponent == 1 {
        return Some(value);
    }
    let mut low = 1_u128;
    // Every root of a number below 2^128 is below this.
    let mut high = 1_u128 << (128 / exponent + 1);
    while low <= high {
        crate::work::checkpoint();
        let middle = low + (high - low) / 2;
        match middle.checked_pow(exponent) {
            Some(raised) if raised == value => return Some(middle),
            Some(raised) if raised < value => low = middle + 1,
            _ => high = middle - 1,
        }
    }
    None
}

fn nth_root(base: Ratio, root: u32) -> Option<Ratio> {
    Ratio::new(
        as_signed(integer_root(base.numerator.unsigned_abs(), root)?)?,
        as_signed(integer_root(base.denominator.unsigned_abs(), root)?)?,
    )
}

fn exactly(expr: &Expr) -> Option<Exact> {
    crate::work::grow(|| {
        within(
            expr,
            &mut Counting {
                counted: Vec::new(),
                terms: EXACT_TERMS,
            },
        )
    })
}

/// Convert canonical positive decimal digits (`digits * 10^exp10`) into a
/// checked `i128` [`Ratio`], declining cleanly when either side overflows `i128`.
pub(crate) fn ratio_from_decimal(digits: &str, exp10: i32) -> Option<Ratio> {
    if digits.is_empty() || digits.len() > 39 {
        return None;
    }
    let mantissa = digits.parse::<i128>().ok()?;
    if mantissa <= 0 {
        return None;
    }
    if exp10 >= 0 {
        let scale = 10_i128.checked_pow(exp10 as u32)?;
        let numerator = mantissa.checked_mul(scale)?;
        Ratio::new(numerator, 1)
    } else {
        let denominator = 10_i128.checked_pow(exp10.unsigned_abs())?;
        Ratio::new(mantissa, denominator)
    }
}

/// The reduced parity proven by exact constant arithmetic. Nonintegral
/// numeric leaves include decimal approximations and named irrational
/// constants, so they cannot prove a rational branch.
pub(crate) fn odd_root_parity(expr: &Expr) -> Option<bool> {
    fn constant(expr: &Expr) -> bool {
        crate::work::grow(|| match expr {
            Expr::Number(value) => value.is_finite() && value.fract() == 0.0,
            Expr::Decimal { exp10, .. } => *exp10 >= 0,
            Expr::Negate(inner) | Expr::Factorial(inner) => constant(inner),
            Expr::Binary { left, right, .. } => constant(left) && constant(right),
            Expr::Call { arguments, .. } => arguments.iter().all(constant),
            Expr::Constant(_)
            | Expr::Variable(_)
            | Expr::Index(_)
            | Expr::AngleUnit
            | Expr::Imaginary
            | Expr::Series { .. }
            | Expr::Flow(_) => false,
        })
    }
    if !constant(expr) {
        return None;
    }
    let ratio = exactly(expr)?.ratio()?;
    (ratio.denominator > 1 && ratio.denominator % 2 == 1).then_some(ratio.numerator % 2 != 0)
}

struct Counting {
    counted: Vec<Option<Exact>>,
    terms: i128,
}

fn within(expr: &Expr, counting: &mut Counting) -> Option<Exact> {
    crate::work::grow(|| {
        match expr {
            Expr::Number(value) => decimal(*value).map(Exact::of),
            Expr::Decimal { digits, exp10, .. } => {
                ratio_from_decimal(digits, *exp10).map(Exact::of)
            }
            Expr::Variable(_) => None,
            Expr::Index(slot) => counting.counted.get(*slot).copied().flatten(),
            // One radian is one, but these numbers cannot tell whether the line
            // is being worked out in radians, and in degrees it is not a ratio.
            Expr::Constant(_) | Expr::AngleUnit | Expr::Imaginary => None,
            // An integral is worked out from a few values of its term, and an
            // escape is counted smoothly through a logarithm: neither is exact.
            Expr::Series {
                kind: Series::Integral | Series::Escape | Series::Family | Series::Orbit,
                ..
            } => None,
            // A flow takes steps the length of which its own errors decide.
            Expr::Flow(_) => None,
            // An iteration may start from any exact number, and is exact for as
            // long as every step is: Newton's square root of two stays a ratio
            // until the last moment.
            Expr::Series {
                kind: Series::Iterate,
                slot,
                term,
                from,
                to,
            } => {
                let start = within(from, counting)?;
                let times = within(to, counting)?.ratio()?.as_whole()?;
                if times < 0 || times > counting.terms {
                    return None;
                }
                counting.terms -= times;
                counting.counted.resize(*slot, None);
                counting.counted.push(Some(start));
                let mut value = start;
                for _ in 0..times {
                    crate::work::checkpoint();
                    counting.counted[*slot] = Some(value);
                    value = within(term, counting)?;
                }
                counting.counted.truncate(*slot);
                Some(value)
            }
            Expr::Series {
                kind,
                slot,
                term,
                from,
                to,
            } => {
                let from = within(from, counting)?.ratio()?.as_whole()?;
                let to = within(to, counting)?.ratio()?.as_whole()?;
                series(*kind, *slot, term, from, to, counting)
            }
            Expr::Negate(inner) => within(inner, counting)?.negated(),
            Expr::Factorial(inner) => factorial(within(inner, counting)?),
            Expr::Binary { op, left, right } => {
                let left = within(left, counting)?;
                let right = within(right, counting)?;
                match op {
                    BinaryOp::Add => left.plus(right),
                    BinaryOp::Subtract => left.minus(right),
                    BinaryOp::Multiply => left.times(right),
                    BinaryOp::Divide => left.divided_by(right),
                    BinaryOp::Power | BinaryOp::OddRootPower { .. } => {
                        left.raised_to(right.ratio()?)
                    }
                    BinaryOp::Remainder => remainder(left.ratio()?, right.ratio()?).map(Exact::of),
                }
            }
            Expr::Call {
                function,
                arguments,
            } => {
                let mut values = Vec::with_capacity(arguments.len());
                for argument in arguments {
                    crate::work::checkpoint();
                    values.push(within(argument, counting)?);
                }
                call(*function, &values)
            }
        }
    })
}

/// One series counted out over whole numbers, term by exact term. Bounds that
/// are not whole are left to floating point, which counts from them all the
/// same.
fn series(
    kind: Series,
    slot: usize,
    term: &Expr,
    from: i128,
    to: i128,
    counting: &mut Counting,
) -> Option<Exact> {
    let count = to.checked_sub(from)?.checked_add(1)?.max(0);
    if count > counting.terms {
        return None;
    }
    counting.terms -= count;
    counting.counted.resize(slot, None);
    counting.counted.push(None);
    let mut total = Exact::of(match kind {
        Series::Sum
        | Series::Integral
        | Series::Iterate
        | Series::Escape
        | Series::Family
        | Series::Orbit => Ratio::ZERO,
        Series::Product => Ratio::ONE,
    });
    for step in from..=to {
        crate::work::checkpoint();
        counting.counted[slot] = Some(Exact::of(Ratio::from_whole(step)));
        let value = within(term, counting)?;
        total = match kind {
            Series::Sum => total.plus(value)?,
            Series::Product => total.times(value)?,
            Series::Integral
            | Series::Iterate
            | Series::Escape
            | Series::Family
            | Series::Orbit => return None,
        };
    }
    counting.counted.truncate(slot);
    Some(total)
}

/// Converts a finite `f64` via its shortest decimal representation rather than its binary fraction,
/// recovering what the user typed so `0.1 + 0.2 - 0.3` cancels exactly to `0`.
pub(crate) fn decimal(value: f64) -> Option<Ratio> {
    if !value.is_finite() {
        return None;
    }
    let written = format!("{value}");
    if written.len() > 48 {
        return None;
    }
    let (whole_part, fraction) = written.split_once('.').unwrap_or((written.as_str(), ""));
    let mut digits = String::with_capacity(written.len());
    digits.push_str(whole_part);
    digits.push_str(fraction);
    Ratio::new(
        digits.parse().ok()?,
        10_i128.checked_pow(u32::try_from(fraction.len()).ok()?)?,
    )
}

/// The remainder that is never negative, which is the one the rest of the
/// calculator answers with.
fn remainder(left: Ratio, right: Ratio) -> Option<Ratio> {
    if right.is_zero() {
        return None;
    }
    let step = if right.is_negative() {
        right.negated()?
    } else {
        right
    };
    let whole_part = left.divided_by(step)?.floor()?;
    left.minus(step.times(Ratio::from_whole(whole_part))?)
}

fn factorial(value: Exact) -> Option<Exact> {
    let count = value.ratio()?.as_whole()?;
    if count < 0 {
        return None;
    }
    let mut product = 1_i128;
    for step in 2..=count {
        crate::work::checkpoint();
        product = product.checked_mul(step)?;
    }
    Some(Exact::of(Ratio::from_whole(product)))
}

fn call(function: Function, values: &[Exact]) -> Option<Exact> {
    let first = *values.first()?;
    match function {
        Function::Sqrt => first.raised_to(Ratio::HALF),
        Function::Cbrt => first.raised_to(Ratio::THIRD),
        Function::Abs => {
            if first.is_negative() {
                first.negated()
            } else {
                Some(first)
            }
        }
        // An exact number is real: its own real part and conjugate, with no
        // imaginary part, and pointing along the line — exactly nought
        // radians when it is positive, and π, which is no ratio, otherwise.
        Function::Re | Function::Conj => Some(first),
        Function::Im => Some(Exact::of(Ratio::ZERO)),
        Function::Arg if !first.factor.is_zero() && !first.is_negative() => {
            Some(Exact::of(Ratio::ZERO))
        }
        Function::Sign => {
            let ratio = first.factor;
            Some(Exact::of(Ratio::from_whole(if ratio.is_zero() {
                0
            } else if ratio.is_negative() {
                -1
            } else {
                1
            })))
        }
        Function::Floor => rounded(first, Rounding::Down),
        Function::Ceil => rounded(first, Rounding::Up),
        Function::Round => rounded(first, Rounding::Nearest),
        Function::Min | Function::Max => {
            let wanted = if function == Function::Min {
                Ordering::Greater
            } else {
                Ordering::Less
            };
            let mut chosen = first;
            for value in values.iter().skip(1) {
                crate::work::checkpoint();
                if chosen.compare(*value)? == wanted {
                    chosen = *value;
                }
            }
            Some(chosen)
        }
        Function::Modulo => remainder(first.ratio()?, values.get(1)?.ratio()?).map(Exact::of),
        Function::Hypot => {
            let second = *values.get(1)?;
            let squares = first.times(first)?.plus(second.times(second)?)?;
            squares.raised_to(Ratio::HALF)
        }
        Function::Gamma => factorial(Exact::of(first.ratio()?.minus(Ratio::ONE)?)),
        Function::Log => {
            let (base, of) = if values.len() >= 2 {
                (values[0].ratio()?, values[1])
            } else {
                (Ratio::from_whole(10), first)
            };
            logarithm(base, of).map(Exact::of)
        }
        Function::Log2 => logarithm(Ratio::from_whole(2), first).map(Exact::of),
        Function::IsPrime => {
            let n = first.ratio()?;
            let prime = n
                .as_whole()
                .and_then(|n| u64::try_from(n).ok())
                .is_some_and(whole::is_prime);
            Some(Exact::of(Ratio::from_whole(i128::from(prime))))
        }
        Function::Mobius => {
            let n = u64::try_from(first.ratio()?.as_whole()?)
                .ok()
                .filter(|n| *n >= 1)?;
            Some(Exact::of(Ratio::from_whole(i128::from(whole::mobius(n)))))
        }
        // Exactly as far as the sieve reaches; past it the count is paid for
        // out of the many more terms a floating-point answer may count.
        Function::PrimePi => {
            let n = first.ratio()?.floor()?;
            let count = match u64::try_from(n) {
                Ok(n) => whole::prime_count(n, &mut 0)?,
                Err(_) if n < 0 => 0,
                Err(_) => return None,
            };
            Some(Exact::of(Ratio::from_whole(i128::from(count))))
        }
        Function::Gcd | Function::Lcm => {
            let mut wholes = Vec::with_capacity(values.len());
            for value in values {
                crate::work::checkpoint();
                wholes.push(value.ratio()?.as_whole()?.unsigned_abs());
            }
            let answer = if function == Function::Gcd {
                wholes.into_iter().fold(0, whole::gcd)
            } else if wholes.contains(&0) {
                0
            } else {
                wholes.into_iter().try_fold(1_u128, |least, value| {
                    (least / whole::gcd(least, value)).checked_mul(value)
                })?
            };
            Some(Exact::of(Ratio::from_whole(i128::try_from(answer).ok()?)))
        }
        // A sine and a natural logarithm have exact answers almost nowhere,
        // and the almost is not worth a wrong one.
        _ => None,
    }
}

enum Rounding {
    Down,
    Up,
    Nearest,
}

fn rounded(value: Exact, towards: Rounding) -> Option<Exact> {
    let ratio = value.ratio()?;
    let whole_part = match towards {
        Rounding::Down => ratio.floor()?,
        Rounding::Up => ratio.negated()?.floor()?.checked_neg()?,
        // Half is rounded away from zero, which is where the rest of the
        // calculator rounds it.
        Rounding::Nearest if ratio.is_negative() => ratio
            .minus(Ratio::HALF)?
            .negated()?
            .floor()?
            .checked_neg()?,
        Rounding::Nearest => ratio.plus(Ratio::HALF)?.floor()?,
    };
    Some(Exact::of(Ratio::from_whole(whole_part)))
}

/// Computes exact rational `log_base(of)` when `of` is a whole power or rational root of `base`
/// (e.g. `log2(8)`).
fn logarithm(base: Ratio, of: Exact) -> Option<Ratio> {
    if !base.is_positive() || base.is_one() {
        return None;
    }
    if let Some(ratio) = of.ratio() {
        return whole_logarithm(base, ratio).map(Ratio::from_whole);
    }
    if !of.factor.is_one() {
        return None;
    }
    Ratio::from_whole(whole_logarithm(base, of.base)?).times(of.power)
}

fn whole_logarithm(base: Ratio, of: Ratio) -> Option<i128> {
    if !of.is_positive() {
        return None;
    }
    if of.is_one() {
        return Some(0);
    }
    for times in 1..=128_i128 {
        crate::work::checkpoint();
        if base.power(times) == Some(of) {
            return Some(times);
        }
        if base.power(-times) == Some(of) {
            return Some(-times);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{decimal, exactly, Ratio};
    use crate::analysis::{Analysis, Outcome};
    use crate::eval::{evaluate, Angle, Point};
    use crate::expr::{BinaryOp, Expr, Function};
    use crate::test_support::ast::{bin, call1, neg, num, pow};
    use crate::test_support::{
        analyse, close_within, eval_rad as in_floating_point, exact_rad as worked,
        nested_unary_postfix, parse_expr as read,
    };

    fn is_exact(input: &str) -> bool {
        exactly(&read(input)).is_some()
    }

    fn close(left: f64, right: f64) -> bool {
        close_within(left, right, 1e-12)
    }

    #[track_caller]
    fn assert_worked(cases: &[(&str, f64)]) {
        for &(input, expected) in cases {
            assert_eq!(worked(input), expected, "{input}");
        }
    }

    fn roots_then_squares(roots: usize, squares: usize) -> String {
        nested_unary_postfix("\u{221a}(", "2", roots, "\u{b2}", squares)
    }

    #[test]
    fn a_root_taken_fifty_one_times_and_undone_fifty_one_times_is_where_it_began() {
        let input = roots_then_squares(51, 51);
        assert_eq!(worked(&input), 2.0);
        assert!(
            !close(in_floating_point(&input), 2.0),
            "and floating point loses it entirely: {}",
            in_floating_point(&input)
        );
    }

    #[test]
    fn one_square_too_many_or_too_few_is_exactly_the_answer_it_should_be() {
        assert_eq!(worked(&roots_then_squares(51, 52)), 4.0);
        assert_eq!(worked(&roots_then_squares(51, 50)), 2.0_f64.sqrt());
        assert_eq!(
            worked(&roots_then_squares(51, 0)),
            worked("2^(1/2251799813685248)")
        );
        assert_eq!(worked(&roots_then_squares(3, 3)), 2.0);
    }

    #[test]
    fn a_root_and_a_power_cancel_however_they_are_written() {
        assert_worked(&[
            ("\u{221a}2 * \u{221a}2", 2.0),
            ("(\u{221a}2)\u{b2}", 2.0),
            ("(2^(1/3))^3", 2.0),
            ("cbrt(7)^3", 7.0),
            ("(5^(2/3))^(3/2)", 5.0),
            ("\u{221a}(\u{221a}16)", 2.0),
        ]);
        assert_eq!(
            in_floating_point("(\u{221a}2)\u{b2}"),
            2.0000000000000004,
            "which is what the same square costs in floating point"
        );
    }

    #[test]
    fn a_root_is_written_the_smallest_way_it_can_be() {
        assert_worked(&[
            ("\u{221a}8", 8.0_f64.sqrt()),
            ("\u{221a}8", 2.0 * 2.0_f64.sqrt()),
            ("\u{221a}2 * \u{221a}3", 6.0_f64.sqrt()),
            ("\u{221a}2 * cbrt(3)", 72.0_f64.powf(1.0 / 6.0)),
            ("\u{221a}2 + \u{221a}8", 3.0 * 2.0_f64.sqrt()),
            ("\u{221a}(1/4)", 0.5),
            ("\u{221a}18 / \u{221a}2", 3.0),
        ]);
    }

    #[test]
    fn ratios_stay_ratios_until_the_last_moment() {
        assert_worked(&[
            ("(1/3) * 3", 1.0),
            ("1/3 + 1/3 + 1/3", 1.0),
            ("0.1 + 0.2 - 0.3", 0.0),
            ("(1/49) * 49", 1.0),
            ("100000000000000000 + 1 - 100000000000000000", 1.0),
        ]);
        assert_ne!(in_floating_point("0.1 + 0.2 - 0.3"), 0.0);
        assert_eq!(
            in_floating_point("100000000000000000 + 1 - 100000000000000000"),
            0.0,
            "where floating point had already forgotten the one"
        );
    }

    #[test]
    fn the_functions_with_exact_answers_answer_exactly() {
        assert_worked(&[
            ("hypot(3, 4)", 5.0),
            ("\u{221a}(3\u{b2} + 4\u{b2})", 5.0),
            ("cbrt(-8)", -2.0),
            ("(-8)^(2/3)", 4.0),
            ("abs(-3/4)", 0.75),
            ("sign(-4)", -1.0),
            ("floor(-2.5)", -3.0),
            ("ceil(-2.5)", -2.0),
            ("round(2.5)", 3.0),
            ("round(-2.5)", -3.0),
            ("min(3, 1, 2)", 1.0),
            ("max(3, 1, 2)", 3.0),
            ("-7 % 3", 2.0),
            ("mod(7.5, 2)", 1.5),
            ("20!", 2_432_902_008_176_640_000.0),
            ("gamma(6)", 120.0),
            ("log2(8)", 3.0),
            ("log(1000)", 3.0),
            ("log(2, 1/8)", -3.0),
            ("log2(\u{221a}2)", 0.5),
        ]);
    }

    #[test]
    fn a_large_lcm_declines_exact_storage_and_keeps_its_finite_value() {
        let input = "lcm(4503599627370496,4503599627370495,4503599627370497)";
        let expected = f64::from_bits((156_u64 + 1023) << 52);
        assert!(!is_exact(input), "bounded exact arithmetic still declines");
        assert_eq!(worked(input), expected);
        assert_eq!(in_floating_point(input), expected);
        let analysis = analyse(input);
        assert!(matches!(analysis.outcome, Outcome::Value(answer) if answer == expected));
        assert!(analysis.recordable().is_some());

        let sampled = analyse("lcm(x,4503599627370495,4503599627370497)");
        assert!(matches!(sampled.outcome, Outcome::Curve { .. }));
        assert_eq!(
            sampled.sample(Point::at(4_503_599_627_370_496.0, 0.0)),
            expected
        );
        assert_eq!(sampled.sample(Point::ORIGIN), 0.0);

        let following = Analysis::after(Some(expected), "ANS / 2^156", Angle::Radians, &[]);
        assert!(matches!(following.outcome, Outcome::Value(1.0)));
    }

    #[test]
    fn lcm_zero_is_order_independent_in_exact_and_floating_calls() {
        let large = ["4503599627370496", "4503599627370495", "4503599627370497"];
        for zero in ["0", "sin(0)", "floor(sin(0.5))"] {
            for position in 0..=large.len() {
                let mut arguments = large.to_vec();
                arguments.insert(position, zero);
                let input = format!("lcm({})", arguments.join(","));
                assert_eq!(is_exact(&input), zero == "0", "{input}");
                assert_eq!(worked(&input), 0.0, "{input}");
                assert_eq!(in_floating_point(&input), 0.0, "{input}");
            }
        }
        // Analytical simplification reduces `sin(0)` to exact `0`, so
        // `lcm(sin(0), 2^64)` matches `lcm(0, 2^64)`; an unsimplified
        // floating-point zero still validates `2^64` before zero absorbs it.
        assert_eq!(worked("lcm(sin(0),2^64)"), 0.0);
        assert!(in_floating_point("lcm(sin(0),2^64)").is_nan());
        for input in [
            "lcm(0,0.5)",
            "lcm(0.5,sin(0))",
            "lcm(floor(sin(0.5)),2^64)",
            "lcm(0,2^128)",
        ] {
            assert!(worked(input).is_nan(), "{input}");
        }

        // LCM's small integer conversion follows the same nearest-even
        // convention as Ratio::to_f64, while the exact engine stays bounded.
        let ratio = Ratio::from_whole(3 * ((1_i128 << 53) - 1));
        assert_eq!(worked("lcm(9007199254740991,3)"), ratio.to_f64());
        assert_eq!(in_floating_point("lcm(9007199254740991,3)"), ratio.to_f64());
    }

    #[test]
    fn what_these_numbers_do_not_hold_is_handed_to_floating_point() {
        for input in [
            "sin(1)",
            "ln(2)",
            "exp(1)",
            "1 + \u{221a}2",
            "2^\u{221a}2",
            "0.5!",
            "log(7)",
            "min(1, \u{221a}2)",
            "1/0",
            "0/0",
        ] {
            assert!(!is_exact(input), "{input} is not one of these numbers");
            let (worked, floating) = (worked(input), in_floating_point(input));
            assert!(
                worked == floating || (worked.is_nan() && floating.is_nan()),
                "{input} answered {worked} rather than the {floating} it did before"
            );
        }
    }

    #[test]
    fn an_exact_answer_is_the_floating_point_one_wherever_that_was_already_right() {
        for input in [
            "1 + 2 * 3",
            "(1 + 2) * 3",
            "10 - 3 - 2",
            "7 / 2",
            "2^10",
            "-2^2",
            "2^0.5",
            "2^-3",
            "\u{221a}9",
            "cbrt(27)",
            "5!",
            "7 % 3",
            "1e12 * 1e12",
            "0.1 * 0.2",
            "(-2)^3",
            "abs(-3)",
            "hypot(5, 12)",
        ] {
            assert!(
                close(worked(input), in_floating_point(input)),
                "{input} answered {} rather than {}",
                worked(input),
                in_floating_point(input)
            );
        }
    }

    #[test]
    fn a_number_that_outgrows_the_whole_numbers_here_declines_rather_than_wraps() {
        assert!(is_exact("2^100"), "which is still well inside them");
        assert_eq!(worked("2^100"), in_floating_point("2^100"));
        for input in ["2^1000", "40!", "1e300 * 1e300"] {
            assert!(!is_exact(input), "{input}");
        }
        assert_eq!(worked("2^1000"), in_floating_point("2^1000"));
        assert!(worked("1e400").is_infinite());
    }

    fn next(seed: &mut u64) -> usize {
        *seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (*seed >> 33) as usize
    }

    fn generated(seed: &mut u64, depth: usize) -> Expr {
        const LEAVES: [f64; 10] = [1.0, 2.0, 3.0, 5.0, 7.0, 12.0, 0.5, 0.25, 1.5, -4.0];
        if depth == 0 {
            return num(LEAVES[next(seed) % LEAVES.len()]);
        }
        let left = generated(seed, depth - 1);
        match next(seed) % 8 {
            0 => neg(left),
            1 => call1(Function::Sqrt, call1(Function::Abs, left)),
            2 => call1(Function::Cbrt, left),
            3 => pow(
                call1(Function::Abs, left),
                num([0.5, 2.0, 3.0, 1.0 / 3.0, -1.0][next(seed) % 5]),
            ),
            // Omits `BinaryOp::Remainder` from differential fuzzing intentionally: a 1-ULP float
            // drift near a step boundary flips `exact` and `eval` onto opposite sides of the
            // discontinuity.
            other => bin(
                [
                    BinaryOp::Add,
                    BinaryOp::Subtract,
                    BinaryOp::Multiply,
                    BinaryOp::Divide,
                ][other - 4],
                left,
                generated(seed, depth - 1),
            ),
        }
    }

    #[test]
    fn an_exact_answer_never_disagrees_with_the_floating_point_one() {
        let mut seed = 0x5eed_de5c_u64;
        let mut exact_answers = 0;
        for _ in 0..4_000 {
            let expr = generated(&mut seed, 4);
            let floating = evaluate(&expr, Point::ORIGIN, Angle::Radians);
            let Some(worked) = exactly(&expr) else {
                continue;
            };
            exact_answers += 1;
            let worked = worked.to_f64();
            if !floating.is_finite() {
                // The exact numbers reach one or two places floating point
                // gives up at, `(−8)^(2/3)` among them.
                continue;
            }
            let room = 1e-6 * floating.abs().max(worked.abs()).max(1.0);
            assert!(
                (worked - floating).abs() <= room,
                "{expr:?} came out as {worked} exactly and {floating} in floating point"
            );
        }
        assert!(
            exact_answers > 1_000,
            "only {exact_answers} of four thousand were exact, which is too few to be testing much"
        );
    }

    #[test]
    fn a_long_ratio_is_the_nearest_number_to_it_rounded_once() {
        for (numerator, denominator, nearest) in [
            (
                1_572_584_048_032_918_633_353_217,
                1_111_984_844_349_868_137_938_112,
                std::f64::consts::SQRT_2,
            ),
            (
                1_000_000_000_000_000_000_000_000_000_001,
                300_000_000_000_000_000_000_000_000_000,
                3.333_333_333_333_333_5,
            ),
            (
                -1_267_650_600_228_229_401_496_703_205_377,
                422_212_465_065_984,
                -3_002_399_751_580_330.5,
            ),
            (
                1,
                30_000_000_000_000_000_000_000_000_000_000_000_000,
                3.333_333_333_333_333_6e-38,
            ),
            (i128::MAX, 3, 5.671_372_782_015_641e37),
            (1, 3, 1.0 / 3.0),
        ] {
            let ratio = Ratio::new(numerator, denominator).expect("a ratio");
            assert_eq!(ratio.to_f64(), nearest, "{numerator}/{denominator}");
        }
    }

    #[test]
    fn a_typed_decimal_is_the_decimal_that_was_typed() {
        for (value, expected) in [
            (0.1, Ratio::new(1, 10)),
            (-0.5, Ratio::new(-1, 2)),
            (42.0, Ratio::new(42, 1)),
            (2e3, Ratio::new(2000, 1)),
            (0.0, Ratio::new(0, 1)),
            (f64::NAN, None),
            (f64::INFINITY, None),
            (1e-300, None),
        ] {
            assert_eq!(decimal(value), expected, "{value}");
        }
    }

    #[test]
    fn the_arithmetic_answers_nothing_rather_than_wrapping_around() {
        let largest = Ratio::from_whole(i128::MAX);
        assert_eq!(largest.times(largest), None);
        assert_eq!(largest.plus(largest), None);
        assert_eq!(Ratio::new(1, 0), None);
        assert_eq!(Ratio::ONE.divided_by(Ratio::ZERO), None);
        assert_eq!(Ratio::from_whole(i128::MIN).negated(), None);
        assert_eq!(Ratio::new(1, i128::MIN), None);
    }

    #[test]
    fn every_ratio_is_kept_in_lowest_terms() {
        assert_eq!(Ratio::new(6, 4), Ratio::new(3, 2));
        assert_eq!(Ratio::new(-6, -4), Ratio::new(3, 2));
        assert_eq!(Ratio::new(6, -4), Ratio::new(-3, 2));
        assert_eq!(Ratio::new(0, 7), Some(Ratio::ZERO));
        assert_eq!(
            Ratio::new(1, 2).and_then(|half| half.plus(half)),
            Some(Ratio::ONE)
        );
        assert_eq!(
            Ratio::from_whole(2).power(51).and_then(Ratio::as_whole),
            Some(1 << 51)
        );
        assert_eq!(Ratio::from_whole(-7).floor(), Some(-7));
        assert_eq!(Ratio::new(-7, 2).and_then(Ratio::floor), Some(-4));
        assert_eq!(Ratio::new(7, 2).and_then(Ratio::floor), Some(3));
    }

    #[test]
    fn a_series_of_exact_terms_is_counted_out_exactly() {
        assert!(is_exact("sum(1/n, n, 1, 10)"));
        assert_worked(&[
            ("sum(1/n, n, 1, 10)", 7381.0 / 2520.0),
            ("sum(0.1, n, 1, 10)", 1.0),
            ("prod(sqrt(2), n, 1, 10)", 32.0),
            ("sum(n^3, n, 1, 100) - sum(n, n, 1, 100)^2", 0.0),
        ]);
        assert!(
            !is_exact("sum(sqrt(n), n, 1, 3)"),
            "roots of different numbers do not add up to one root"
        );
        assert!(!is_exact("sum(n, n, 0.5, 3)"));
        assert!(close(
            worked("sum(sqrt(n), n, 1, 3)"),
            1.0 + 2_f64.sqrt() + 3_f64.sqrt()
        ));
    }
}
