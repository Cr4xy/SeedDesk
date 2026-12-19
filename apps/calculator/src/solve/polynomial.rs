//! Integer polynomials and exact dyadic sign predicates for root certificates.
//!
//! Coefficients are lowest degree first. Source arithmetic preserves every
//! scalar; primitive normalization is an explicit root/gcd operation. In
//! particular, a Sturm row loses only its *positive* content, never its sign.

use super::integer::{Error, Int, Result};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Polynomial {
    coefficients: Vec<Int>,
}

/// An exact value `numerator * 2^exponent`; neither field is a float proxy.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Dyadic {
    pub numerator: Int,
    pub exponent: i32,
}

impl Dyadic {
    pub const fn new(numerator: Int, exponent: i32) -> Self {
        Self {
            numerator,
            exponent,
        }
    }

    pub const fn zero() -> Self {
        Self::new(Int::zero(), 0)
    }

    pub fn try_clone(&self) -> Result<Self> {
        Ok(Self::new(self.numerator.try_clone()?, self.exponent))
    }

    /// Decode the finite binary value itself, including subnormals and the
    /// common zero represented by either floating-point sign of zero.
    pub fn from_f64(value: f64) -> Result<Self> {
        if !value.is_finite() {
            return Err(Error::Arithmetic);
        }
        let bits = value.to_bits();
        let field = ((bits >> 52) & 0x7ff) as i32;
        let mut coefficient = bits & ((1_u64 << 52) - 1);
        let exponent = if field == 0 {
            -1074
        } else {
            coefficient |= 1_u64 << 52;
            field - 1075
        };
        if coefficient == 0 {
            return Ok(Self::zero());
        }
        let mut numerator = Int::from_u64(coefficient)?;
        if bits >> 63 != 0 {
            numerator.negate();
        }
        Ok(Self::new(numerator, exponent))
    }

    pub fn add(&self, other: &Self) -> Result<Self> {
        if self.numerator.is_zero() {
            return other.try_clone();
        }
        if other.numerator.is_zero() {
            return self.try_clone();
        }
        let exponent = self.exponent.min(other.exponent);
        let left = self
            .numerator
            .shl(exponent_distance(self.exponent, exponent)?)?;
        let right = other
            .numerator
            .shl(exponent_distance(other.exponent, exponent)?)?;
        Ok(Self::new(left.add(&right)?, exponent))
    }

    /// This is the mathematical midpoint, even if it lies below the least
    /// subnormal or between the largest finite neighbouring values.
    pub fn midpoint(left: f64, right: f64) -> Result<Self> {
        let mut sum = Self::from_f64(left)?.add(&Self::from_f64(right)?)?;
        sum.exponent = sum.exponent.checked_sub(1).ok_or(Error::Resource)?;
        Ok(sum)
    }

    pub fn sign(&self) -> i8 {
        self.numerator.sign()
    }
}

fn exponent_distance(high: i32, low: i32) -> Result<usize> {
    usize::try_from(i64::from(high) - i64::from(low)).map_err(|_| Error::Resource)
}

fn zero_coefficients(length: usize) -> Result<Vec<Int>> {
    let mut coefficients = Vec::new();
    coefficients
        .try_reserve_exact(length)
        .map_err(|_| Error::Resource)?;
    coefficients.resize_with(length, Int::zero);
    Ok(coefficients)
}

impl Polynomial {
    /// Take already allocated coefficients, discarding trailing exact zeros.
    pub fn new(coefficients: Vec<Int>) -> Self {
        let mut polynomial = Self { coefficients };
        polynomial.trim();
        polynomial
    }

    pub const fn zero() -> Self {
        Self {
            coefficients: Vec::new(),
        }
    }

    pub fn constant(value: Int) -> Result<Self> {
        if value.is_zero() {
            return Ok(Self::zero());
        }
        let mut coefficients = zero_coefficients(1)?;
        coefficients[0] = value;
        Ok(Self::new(coefficients))
    }

    #[cfg(test)]
    pub fn one() -> Result<Self> {
        Self::constant(Int::from_i64(1)?)
    }

    pub fn coeffs(&self) -> &[Int] {
        &self.coefficients
    }

    pub fn degree(&self) -> Option<usize> {
        self.coefficients.len().checked_sub(1)
    }

    pub fn is_zero(&self) -> bool {
        self.coefficients.is_empty()
    }

    pub fn is_constant(&self) -> bool {
        self.coefficients.len() <= 1
    }

    fn leading(&self) -> Option<&Int> {
        self.coefficients.last()
    }

    fn trim(&mut self) {
        while self.coefficients.last().is_some_and(Int::is_zero) {
            crate::work::checkpoint();
            self.coefficients.pop();
        }
    }

    pub fn try_clone(&self) -> Result<Self> {
        let mut coefficients = zero_coefficients(self.coefficients.len())?;
        for (copy, original) in coefficients.iter_mut().zip(&self.coefficients) {
            crate::work::checkpoint();
            *copy = original.try_clone()?;
        }
        Ok(Self::new(coefficients))
    }

    pub fn negated(&self) -> Result<Self> {
        let mut result = self.try_clone()?;
        result.negate();
        Ok(result)
    }

    fn negate(&mut self) {
        for coefficient in &mut self.coefficients {
            crate::work::checkpoint();
            coefficient.negate();
        }
    }

    pub fn add(&self, other: &Self) -> Result<Self> {
        self.combine(other, false)
    }

    pub fn sub(&self, other: &Self) -> Result<Self> {
        self.combine(other, true)
    }

    fn combine(&self, other: &Self, subtract: bool) -> Result<Self> {
        let mut coefficients =
            zero_coefficients(self.coefficients.len().max(other.coefficients.len()))?;
        for (index, coefficient) in coefficients.iter_mut().enumerate() {
            crate::work::checkpoint();
            let zero = Int::zero();
            let left = self.coefficients.get(index).unwrap_or(&zero);
            let right = other.coefficients.get(index).unwrap_or(&zero);
            *coefficient = if subtract {
                left.sub(right)?
            } else {
                left.add(right)?
            };
        }
        Ok(Self::new(coefficients))
    }

    pub fn scaled(&self, scalar: &Int) -> Result<Self> {
        if scalar.is_zero() {
            return Ok(Self::zero());
        }
        let mut coefficients = zero_coefficients(self.coefficients.len())?;
        for (out, coefficient) in coefficients.iter_mut().zip(&self.coefficients) {
            crate::work::checkpoint();
            *out = coefficient.mul(scalar)?;
        }
        Ok(Self::new(coefficients))
    }

    pub fn shifted(&self, places: usize) -> Result<Self> {
        if self.is_zero() {
            return Ok(Self::zero());
        }
        let length = self
            .coefficients
            .len()
            .checked_add(places)
            .ok_or(Error::Resource)?;
        let mut coefficients = zero_coefficients(length)?;
        for (out, coefficient) in coefficients[places..].iter_mut().zip(&self.coefficients) {
            crate::work::checkpoint();
            *out = coefficient.try_clone()?;
        }
        Ok(Self::new(coefficients))
    }

    pub fn mul(&self, other: &Self) -> Result<Self> {
        if self.is_zero() || other.is_zero() {
            return Ok(Self::zero());
        }
        let length = self
            .coefficients
            .len()
            .checked_add(other.coefficients.len())
            .and_then(|length| length.checked_sub(1))
            .ok_or(Error::Resource)?;
        let mut coefficients = zero_coefficients(length)?;
        for (left_degree, left) in self.coefficients.iter().enumerate() {
            for (right_degree, right) in other.coefficients.iter().enumerate() {
                crate::work::checkpoint();
                let product = left.mul(right)?;
                let slot = &mut coefficients[left_degree + right_degree];
                *slot = slot.add(&product)?;
            }
        }
        Ok(Self::new(coefficients))
    }

    #[cfg(test)]
    pub fn pow(&self, mut exponent: usize) -> Result<Self> {
        let mut result = Self::one()?;
        let mut base = self.try_clone()?;
        while exponent != 0 {
            crate::work::checkpoint();
            if exponent & 1 != 0 {
                result = result.mul(&base)?;
            }
            exponent >>= 1;
            if exponent != 0 {
                base = base.mul(&base)?;
            }
        }
        Ok(result)
    }

    pub fn derivative(&self) -> Result<Self> {
        let Some(degree) = self.degree() else {
            return Ok(Self::zero());
        };
        let mut coefficients = zero_coefficients(degree)?;
        for (index, out) in coefficients.iter_mut().enumerate() {
            crate::work::checkpoint();
            let power = u64::try_from(index + 1).map_err(|_| Error::Resource)?;
            *out = self.coefficients[index + 1].mul(&Int::from_u64(power)?)?;
        }
        Ok(Self::new(coefficients))
    }

    /// Divide only by positive content. The leading sign survives unchanged.
    pub fn primitive(&self) -> Result<Self> {
        let mut content = Int::zero();
        for coefficient in &self.coefficients {
            crate::work::checkpoint();
            content = content.gcd(coefficient)?;
            if content.is_one() {
                break;
            }
        }
        if content.is_zero() || content.is_one() {
            return self.try_clone();
        }
        let mut coefficients = zero_coefficients(self.coefficients.len())?;
        for (out, coefficient) in coefficients.iter_mut().zip(&self.coefficients) {
            crate::work::checkpoint();
            *out = coefficient.exact_div(&content)?;
        }
        Ok(Self::new(coefficients))
    }

    /// Root/factor/gcd normalization, never applied independently to PRS rows.
    pub fn canonical(&self) -> Result<Self> {
        let mut primitive = self.primitive()?;
        if primitive
            .leading()
            .is_some_and(|leading| leading.sign() < 0)
        {
            primitive.negate();
        }
        Ok(primitive)
    }

    /// Fixed-k pseudo remainder: `lc(B)^k * rem_Q(A,B)`, including every
    /// skipped elimination when cancellation drops more than one degree.
    pub fn pseudo_remainder(&self, divisor: &Self) -> Result<Self> {
        let Some(divisor_degree) = divisor.degree() else {
            return Err(Error::Arithmetic);
        };
        let Some(degree) = self.degree() else {
            return Ok(Self::zero());
        };
        if degree < divisor_degree {
            return self.try_clone();
        }
        let steps = degree - divisor_degree + 1;
        let leading = divisor.leading().ok_or(Error::Arithmetic)?;
        let mut remainder = self.try_clone()?;
        for _ in 0..steps {
            crate::work::checkpoint();
            let cancellation = if let Some(current) = remainder
                .degree()
                .filter(|degree| *degree >= divisor_degree)
            {
                let coefficient = remainder.leading().ok_or(Error::Arithmetic)?;
                Some(
                    divisor
                        .scaled(coefficient)?
                        .shifted(current - divisor_degree)?,
                )
            } else {
                None
            };
            remainder = remainder.scaled(leading)?;
            if let Some(cancellation) = cancellation {
                remainder = remainder.sub(&cancellation)?;
            }
        }
        Ok(remainder)
    }

    /// Exact division over integer coefficients; no rounded or rational
    /// quotient is substituted if a coefficient or the remainder is inexact.
    pub fn exact_div(&self, divisor: &Self) -> Result<Self> {
        let Some(divisor_degree) = divisor.degree() else {
            return Err(Error::Arithmetic);
        };
        let Some(degree) = self.degree() else {
            return Ok(Self::zero());
        };
        if degree < divisor_degree {
            return Err(Error::Arithmetic);
        }
        let mut quotient = zero_coefficients(degree - divisor_degree + 1)?;
        let mut remainder = self.try_clone()?;
        while let Some(current) = remainder
            .degree()
            .filter(|degree| *degree >= divisor_degree)
        {
            crate::work::checkpoint();
            let coefficient = remainder
                .leading()
                .ok_or(Error::Arithmetic)?
                .exact_div(divisor.leading().ok_or(Error::Arithmetic)?)?;
            let shift = current - divisor_degree;
            for (index, value) in divisor.coefficients.iter().enumerate() {
                crate::work::checkpoint();
                let slot = &mut remainder.coefficients[shift + index];
                *slot = slot.sub(&coefficient.mul(value)?)?;
            }
            quotient[shift] = coefficient;
            remainder.trim();
            if remainder.degree().is_some_and(|next| next >= current) {
                return Err(Error::Arithmetic);
            }
        }
        if !remainder.is_zero() {
            return Err(Error::Arithmetic);
        }
        Ok(Self::new(quotient))
    }

    /// Primitive positive-leading gcd over Q[x]. Positive scalar contents
    /// are irrelevant to the root-domain operations that consume this gcd.
    pub fn gcd(&self, other: &Self) -> Result<Self> {
        let mut left = self.canonical()?;
        let mut right = other.canonical()?;
        while !right.is_zero() {
            crate::work::checkpoint();
            let next = left.pseudo_remainder(&right)?.canonical()?;
            left = right;
            right = next;
        }
        left.canonical()
    }

    pub fn square_free(&self) -> Result<Self> {
        let polynomial = self.canonical()?;
        if polynomial.is_zero() {
            return Err(Error::Arithmetic);
        }
        let common = polynomial.gcd(&polynomial.derivative()?)?;
        polynomial.exact_div(&common)?.canonical()
    }

    pub fn yun(&self) -> Result<Vec<YunFactor>> {
        let polynomial = self.canonical()?;
        if polynomial.is_zero() {
            return Err(Error::Arithmetic);
        }
        let mut common = polynomial.gcd(&polynomial.derivative()?)?;
        let mut remaining = polynomial.exact_div(&common)?;
        let mut factors = Vec::new();
        factors
            .try_reserve_exact(polynomial.degree().unwrap_or(0))
            .map_err(|_| Error::Resource)?;
        let mut multiplicity = 1usize;
        while !remaining.is_constant() {
            crate::work::checkpoint();
            let shared = remaining.gcd(&common)?;
            let factor = remaining.exact_div(&shared)?;
            if !factor.is_constant() {
                factors.push(YunFactor {
                    polynomial: factor.canonical()?,
                    multiplicity,
                });
            }
            common = common.exact_div(&shared)?;
            remaining = shared;
            multiplicity = multiplicity.checked_add(1).ok_or(Error::Resource)?;
        }
        Ok(factors)
    }

    /// Homogeneous Horner evaluation at an exact rational `num / den` (`den > 0`).
    pub fn sign_at_rational(&self, num: &Int, den: &Int) -> Result<i8> {
        if den.sign() <= 0 {
            return Err(Error::Arithmetic);
        }
        let Some(degree) = self.degree() else {
            return Ok(0);
        };
        if num.is_zero() {
            return Ok(self.coefficients[0].sign());
        }
        let mut value = self.coefficients[degree].try_clone()?;
        let mut den_power = Int::from_i64(1)?;
        for coefficient in self.coefficients[..degree].iter().rev() {
            crate::work::checkpoint();
            den_power = den_power.mul(den)?;
            value = value.mul(num)?.add(&coefficient.mul(&den_power)?)?;
        }
        Ok(value.sign())
    }

    /// Homogeneous Horner evaluation. A negative exponent multiplies each
    /// coefficient by its exact denominator power instead of rounding x.
    pub fn sign_at(&self, point: &Dyadic) -> Result<i8> {
        let Some(degree) = self.degree() else {
            return Ok(0);
        };
        if point.numerator.is_zero() {
            return Ok(self.coefficients[0].sign());
        }
        let mut value = self.coefficients[degree].try_clone()?;
        if point.exponent >= 0 {
            let shift = usize::try_from(point.exponent).map_err(|_| Error::Resource)?;
            let integer = point.numerator.shl(shift)?;
            for coefficient in self.coefficients[..degree].iter().rev() {
                crate::work::checkpoint();
                value = value.mul(&integer)?.add(coefficient)?;
            }
        } else {
            let shift = usize::try_from(-i64::from(point.exponent)).map_err(|_| Error::Resource)?;
            for (step, coefficient) in self.coefficients[..degree].iter().rev().enumerate() {
                crate::work::checkpoint();
                let denominator_power = shift.checked_mul(step + 1).ok_or(Error::Resource)?;
                value = value
                    .mul(&point.numerator)?
                    .add(&coefficient.shl(denominator_power)?)?;
            }
        }
        Ok(value.sign())
    }

    pub fn sturm(&self) -> Result<Sturm> {
        Sturm::new(self)
    }
}

#[derive(Debug)]
pub(super) struct YunFactor {
    pub polynomial: Polynomial,
    pub multiplicity: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Endpoint {
    pub variations: usize,
    pub is_root: bool,
}

#[derive(Debug)]
pub(super) struct Sturm {
    rows: Vec<Polynomial>,
}

impl Sturm {
    pub fn new(polynomial: &Polynomial) -> Result<Self> {
        if polynomial.is_zero() {
            return Err(Error::Arithmetic);
        }
        let first = polynomial.primitive()?;
        let derivative = first.derivative()?.primitive()?;
        let mut rows = Vec::new();
        let length = polynomial.coefficients.len();
        rows.try_reserve_exact(length)
            .map_err(|_| Error::Resource)?;
        rows.push(first);
        if !derivative.is_zero() {
            rows.push(derivative);
        }
        while rows.len() >= 2 {
            crate::work::checkpoint();
            let left = &rows[rows.len() - 2];
            let right = &rows[rows.len() - 1];
            let steps = left.degree().ok_or(Error::Arithmetic)?
                - right.degree().ok_or(Error::Arithmetic)?
                + 1;
            let mut next = left.pseudo_remainder(right)?;
            // prem = b^k rem; -sign(b)^k prem is a POSITIVE multiple
            // of -rem. A negative b with odd k therefore keeps prem's sign.
            let negative_leading_odd =
                right.leading().ok_or(Error::Arithmetic)?.sign() < 0 && steps & 1 != 0;
            if !negative_leading_odd {
                next.negate();
            }
            next = next.primitive()?;
            if next.is_zero() {
                break;
            }
            rows.push(next);
        }
        Ok(Self { rows })
    }

    /// Omit zero entries. At a simple root of the first row this is V(t+),
    /// so an open interval (a,b) has V(a)-V(b)-1[Q(b)=0] roots.
    pub fn at(&self, point: &Dyadic) -> Result<Endpoint> {
        let mut previous = 0;
        let mut variations = 0;
        let mut is_root = false;
        for (index, row) in self.rows.iter().enumerate() {
            crate::work::checkpoint();
            let sign = row.sign_at(point)?;
            if index == 0 {
                is_root = sign == 0;
            }
            if sign != 0 {
                variations += usize::from(previous != 0 && sign != previous);
                previous = sign;
            }
        }
        Ok(Endpoint {
            variations,
            is_root,
        })
    }

    pub fn at_rational(&self, num: &Int, den: &Int) -> Result<Endpoint> {
        let mut previous = 0;
        let mut variations = 0;
        let mut is_root = false;
        for (index, row) in self.rows.iter().enumerate() {
            crate::work::checkpoint();
            let sign = row.sign_at_rational(num, den)?;
            if index == 0 {
                is_root = sign == 0;
            }
            if sign != 0 {
                variations += usize::from(previous != 0 && sign != previous);
                previous = sign;
            }
        }
        Ok(Endpoint {
            variations,
            is_root,
        })
    }

    pub fn at_infinity(&self, positive: bool) -> usize {
        let mut previous = 0;
        let mut variations = 0;
        for row in &self.rows {
            crate::work::checkpoint();
            let mut sign = row.leading().map_or(0, Int::sign);
            if !positive && row.degree().is_some_and(|degree| degree & 1 != 0) {
                sign = -sign;
            }
            if sign != 0 {
                variations += usize::from(previous != 0 && sign != previous);
                previous = sign;
            }
        }
        variations
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{dyadic, int, poly as p};
    use super::Dyadic;
    use crate::solve::integer::Int;

    #[test]
    fn pseudo_remainder_retains_fixed_power_across_degree_drops_and_negative_lc() {
        // A=B*Q+R is independent custody of the rational remainder R.
        for divisor in [p(&[1, -2]), p(&[1, 0, -2]), p(&[2, 0, 3])] {
            for quotient in [p(&[3, 0, 0, 1]), p(&[0, -1]), p(&[2])] {
                let remainder = p(&[2]);
                let dividend = divisor.mul(&quotient).unwrap().add(&remainder).unwrap();
                let steps = dividend.degree().unwrap() - divisor.degree().unwrap() + 1;
                let mut power = int(1);
                for _ in 0..steps {
                    power = power.mul(divisor.coeffs().last().unwrap()).unwrap();
                }
                assert_eq!(
                    dividend.pseudo_remainder(&divisor).unwrap(),
                    remainder.scaled(&power).unwrap()
                );
                assert_eq!(
                    dividend
                        .sub(&remainder)
                        .unwrap()
                        .exact_div(&divisor)
                        .unwrap(),
                    quotient
                );
            }
        }
    }

    #[test]
    fn sturm_keeps_negative_rows_and_counts_exact_zero_endpoints_once() {
        // Three roots -2, 0, 1. Also negate the source: independently
        // forcing each subsequent row positive would corrupt these counts.
        for source in [p(&[0, -2, 1, 1]), p(&[0, 2, -1, -1])] {
            let chain = source.sturm().unwrap();
            assert_eq!(chain.at_infinity(false) - chain.at_infinity(true), 3);
            let left = chain.at(&dyadic(-2.0)).unwrap();
            let middle = chain.at(&Dyadic::zero()).unwrap();
            let right = chain.at(&dyadic(1.0)).unwrap();
            assert!(left.is_root && middle.is_root && right.is_root);
            assert_eq!(
                left.variations - middle.variations - usize::from(middle.is_root),
                0
            );
            assert_eq!(
                left.variations - right.variations - usize::from(right.is_root),
                1
            );
        }
        // No real roots; a negative-leading row must not acquire a
        // positive leading coefficient merely because it was normalized.
        let chain = p(&[1, 0, 1]).sturm().unwrap();
        assert_eq!(chain.at_infinity(false), chain.at_infinity(true));
    }

    #[test]
    fn yun_retains_nonmonic_factors_and_multiplicity() {
        let repeated = p(&[-1, 2]).pow(3).unwrap();
        let other = p(&[2, 1]).pow(2).unwrap();
        let source = repeated.mul(&other).unwrap().scaled(&int(-12)).unwrap();
        let factors = source.yun().unwrap();
        assert_eq!(factors.len(), 2);
        assert_eq!(
            (factors[0].multiplicity, &factors[0].polynomial),
            (2, &p(&[2, 1]))
        );
        assert_eq!(
            (factors[1].multiplicity, &factors[1].polynomial),
            (3, &p(&[-1, 2]))
        );
        assert_eq!(source.square_free().unwrap(), p(&[-2, 3, 2]));
    }

    #[test]
    fn exact_signs_keep_subnormals_and_true_midpoints() {
        let tiny = f64::from_bits(1);
        let midpoint = Dyadic::midpoint(0.0, tiny).unwrap();
        assert_eq!((midpoint.exponent, &midpoint.numerator), (-1075, &int(1)));
        assert_eq!(p(&[0, 1]).sign_at(&midpoint).unwrap(), 1);
        let at = dyadic(0.1);
        assert_eq!(
            at.numerator,
            Int::from_u64(3_602_879_701_896_397)
                .unwrap()
                .shl(1)
                .unwrap()
        );
        assert_eq!(at.exponent, -56);
        // 10*(the binary64 approximation of 0.1)-1 is strictly positive.
        assert_eq!(p(&[-1, 10]).sign_at(&at).unwrap(), 1);
        assert_eq!(Dyadic::midpoint(-f64::MAX, f64::MAX).unwrap().sign(), 0);
        let positive = p(&[1, 0, -2, 0, 1]).add(&p(&[1])).unwrap();
        assert_eq!(positive.sign_at(&dyadic(1.0)).unwrap(), 1);
    }
}
