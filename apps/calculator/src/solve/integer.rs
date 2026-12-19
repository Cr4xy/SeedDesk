//! Private exact integers for polynomial certificates.
//!
//! Magnitudes have little-endian base-2^32 limbs and no high zero limb. Zero
//! alone has sign zero and an empty buffer. Every growing buffer is reserved
//! fallibly before it is filled; fixed limb chunks also observe cancellation.
use std::cmp::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Error {
    Resource,
    Arithmetic,
}
pub(super) type Result<T> = std::result::Result<T, Error>;

const CHUNK: usize = 64;
const BASE: u64 = 1_u64 << 32;

#[derive(Debug)]
pub(super) struct Int {
    sign: i8,
    limbs: Vec<u32>,
}

impl PartialEq for Int {
    fn eq(&self, other: &Self) -> bool {
        self.sign == other.sign && self.cmp_abs(other) == Ordering::Equal
    }
}
impl Eq for Int {}

impl Int {
    pub(super) const fn zero() -> Self {
        Self {
            sign: 0,
            limbs: Vec::new(),
        }
    }

    pub(super) fn from_i64(value: i64) -> Result<Self> {
        let mut result = Self::from_u64(value.unsigned_abs())?;
        if value < 0 {
            result.negate();
        }
        Ok(result)
    }

    pub(super) fn from_u64(value: u64) -> Result<Self> {
        crate::work::checkpoint();
        if value == 0 {
            return Ok(Self::zero());
        }
        let mut limbs = buffer(if value >> 32 == 0 { 1 } else { 2 })?;
        limbs.push(value as u32);
        if value >> 32 != 0 {
            limbs.push((value >> 32) as u32);
        }
        Ok(Self { sign: 1, limbs })
    }

    pub(super) fn try_clone(&self) -> Result<Self> {
        crate::work::checkpoint();
        Ok(Self {
            sign: self.sign,
            limbs: copy(&self.limbs)?,
        })
    }

    pub(super) fn sign(&self) -> i8 {
        self.sign
    }

    pub(super) fn is_zero(&self) -> bool {
        self.sign == 0
    }

    pub(super) fn is_one(&self) -> bool {
        self.sign == 1 && self.limbs.len() == 1 && self.limbs[0] == 1
    }

    pub(super) fn cmp(&self, other: &Self) -> Ordering {
        crate::work::checkpoint();
        match self.sign.cmp(&other.sign) {
            Ordering::Equal => match self.sign {
                -1 => self.cmp_abs(other).reverse(),
                0 => Ordering::Equal,
                _ => self.cmp_abs(other),
            },
            order => order,
        }
    }

    pub(super) fn cmp_abs(&self, other: &Self) -> Ordering {
        crate::work::checkpoint();
        match self.limbs.len().cmp(&other.limbs.len()) {
            Ordering::Equal => {
                for (i, (left, right)) in self
                    .limbs
                    .iter()
                    .rev()
                    .zip(other.limbs.iter().rev())
                    .enumerate()
                {
                    checkpoint(i);
                    let order = left.cmp(right);
                    if order != Ordering::Equal {
                        return order;
                    }
                }
                Ordering::Equal
            }
            order => order,
        }
    }

    pub(super) fn negated(&self) -> Result<Self> {
        let mut result = self.try_clone()?;
        result.negate();
        Ok(result)
    }

    pub(super) fn abs(&self) -> Result<Self> {
        let mut result = self.try_clone()?;
        if !result.is_zero() {
            result.sign = 1;
        }
        Ok(result)
    }

    pub(super) fn negate(&mut self) {
        self.sign = -self.sign;
    }

    pub(super) fn add(&self, other: &Self) -> Result<Self> {
        crate::work::checkpoint();
        if self.is_zero() {
            return other.try_clone();
        }
        if other.is_zero() {
            return self.try_clone();
        }
        if self.sign == other.sign {
            return Self::add_magnitudes(self, other, self.sign);
        }
        match self.cmp_abs(other) {
            Ordering::Less => Self::sub_magnitudes(other, self, other.sign),
            Ordering::Equal => Ok(Self::zero()),
            Ordering::Greater => Self::sub_magnitudes(self, other, self.sign),
        }
    }

    pub(super) fn sub(&self, other: &Self) -> Result<Self> {
        crate::work::checkpoint();
        if other.is_zero() {
            return self.try_clone();
        }
        if self.is_zero() {
            return other.negated();
        }
        if self.sign != other.sign {
            return Self::add_magnitudes(self, other, self.sign);
        }
        match self.cmp_abs(other) {
            Ordering::Less => Self::sub_magnitudes(other, self, -self.sign),
            Ordering::Equal => Ok(Self::zero()),
            Ordering::Greater => Self::sub_magnitudes(self, other, self.sign),
        }
    }

    fn add_magnitudes(left: &Self, right: &Self, sign: i8) -> Result<Self> {
        let len = left.limbs.len().max(right.limbs.len());
        let capacity = len.checked_add(1).ok_or(Error::Resource)?;
        let mut limbs = buffer(capacity)?;
        let mut carry = 0_u64;
        for i in 0..len {
            checkpoint(i);
            let sum = u64::from(left.limbs.get(i).copied().unwrap_or(0))
                + u64::from(right.limbs.get(i).copied().unwrap_or(0))
                + carry;
            limbs.push(sum as u32);
            carry = sum >> 32;
        }
        if carry != 0 {
            limbs.push(carry as u32);
        }
        Ok(Self { sign, limbs })
    }

    /// The caller proves left's magnitude is strictly greater than right's.
    fn sub_magnitudes(left: &Self, right: &Self, sign: i8) -> Result<Self> {
        let mut limbs = buffer(left.limbs.len())?;
        let mut borrow = false;
        for (i, &left) in left.limbs.iter().enumerate() {
            checkpoint(i);
            let right = right.limbs.get(i).copied().unwrap_or(0);
            let (word, first) = left.overflowing_sub(right);
            let (word, second) = word.overflowing_sub(u32::from(borrow));
            limbs.push(word);
            borrow = first || second;
        }
        if borrow {
            return Err(Error::Arithmetic);
        }
        Ok(Self::normalized(sign, limbs))
    }

    pub(super) fn mul(&self, other: &Self) -> Result<Self> {
        crate::work::checkpoint();
        if self.is_zero() || other.is_zero() {
            return Ok(Self::zero());
        }
        let len = self
            .limbs
            .len()
            .checked_add(other.limbs.len())
            .ok_or(Error::Resource)?;
        let mut limbs = zeroed(len)?;
        for (i, &left) in self.limbs.iter().enumerate() {
            crate::work::checkpoint();
            let mut carry = 0_u64;
            for (j, &right) in other.limbs.iter().enumerate() {
                checkpoint(j);
                // (B-1)^2 + (B-1) + (B-1) = B^2-1, so u64 suffices.
                let product = u64::from(left) * u64::from(right) + u64::from(limbs[i + j]) + carry;
                limbs[i + j] = product as u32;
                carry = product >> 32;
            }
            limbs[i + other.limbs.len()] = carry as u32;
        }
        Ok(Self::normalized(self.sign * other.sign, limbs))
    }

    pub(super) fn shl(&self, bits: usize) -> Result<Self> {
        crate::work::checkpoint();
        if self.is_zero() {
            return Ok(Self::zero());
        }
        if bits == 0 {
            return self.try_clone();
        }
        let words = bits / 32;
        let shift = bits % 32;
        let len = self
            .limbs
            .len()
            .checked_add(words)
            .and_then(|len| len.checked_add(usize::from(shift != 0)))
            .ok_or(Error::Resource)?;
        let mut limbs = zeroed(len)?;
        let mut carry = 0_u64;
        for (i, &word) in self.limbs.iter().enumerate() {
            checkpoint(i);
            let value = (u64::from(word) << shift) | carry;
            limbs[i + words] = value as u32;
            carry = value >> 32;
        }
        if shift != 0 {
            limbs[self.limbs.len() + words] = carry as u32;
        }
        Ok(Self::normalized(self.sign, limbs))
    }

    /// Truncate the magnitude; a negative value is shifted toward zero.
    pub(super) fn shr(&self, bits: usize) -> Result<Self> {
        crate::work::checkpoint();
        let words = bits / 32;
        if words >= self.limbs.len() {
            return Ok(Self::zero());
        }
        let shift = bits % 32;
        let mut limbs = buffer(self.limbs.len() - words)?;
        for (i, &word) in self.limbs[words..].iter().enumerate() {
            checkpoint(i);
            let next = self.limbs.get(words + i + 1).copied().unwrap_or(0);
            limbs.push(if shift == 0 {
                word
            } else {
                (word >> shift) | (next << (32 - shift))
            });
        }
        Ok(Self::normalized(self.sign, limbs))
    }

    /// Quotient truncates toward zero; a nonzero remainder has dividend sign.
    pub(super) fn div_rem(&self, divisor: &Self) -> Result<(Self, Self)> {
        crate::work::checkpoint();
        if divisor.is_zero() {
            return Err(Error::Arithmetic);
        }
        let (mut quotient, mut remainder) = Self::divide_magnitudes(self, divisor)?;
        if !quotient.is_zero() {
            quotient.sign = self.sign * divisor.sign;
        }
        if !remainder.is_zero() {
            remainder.sign = self.sign;
        }
        Ok((quotient, remainder))
    }

    pub(super) fn exact_div(&self, divisor: &Self) -> Result<Self> {
        let (quotient, remainder) = self.div_rem(divisor)?;
        if remainder.is_zero() {
            Ok(quotient)
        } else {
            Err(Error::Arithmetic)
        }
    }

    pub(super) fn gcd(&self, other: &Self) -> Result<Self> {
        crate::work::checkpoint();
        let mut left = self.abs()?;
        let mut right = other.abs()?;
        while !right.is_zero() {
            crate::work::checkpoint();
            let (_, remainder) = Self::divide_magnitudes(&left, &right)?;
            left = right;
            right = remainder;
        }
        Ok(left)
    }

    pub(super) fn bit_len(&self) -> Result<usize> {
        let Some(&top) = self.limbs.last() else {
            return Ok(0);
        };
        (self.limbs.len() - 1)
            .checked_mul(32)
            .and_then(|bits| bits.checked_add((32 - top.leading_zeros()) as usize))
            .ok_or(Error::Resource)
    }

    /// IEEE round-to-nearest, ties-to-even; an unrepresentable magnitude is infinity.
    pub(super) fn to_f64(&self) -> f64 {
        crate::work::checkpoint();
        if self.is_zero() {
            return 0.0;
        }
        // A normalized integer with more than 32 limbs is at least 2^1024.
        if self.limbs.len() > 32 {
            return if self.sign < 0 {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };
        }
        let bits = (self.limbs.len() - 1) * 32
            + (32 - self.limbs.last().copied().unwrap_or(0).leading_zeros()) as usize;
        let mut dropped = bits.saturating_sub(53);
        let mut top = 0_u64;
        for bit in (dropped..bits).rev() {
            top = (top << 1) | u64::from(self.bit(bit));
        }
        if dropped != 0
            && self.bit(dropped - 1)
            && (top & 1 != 0 || self.any_bits_below(dropped - 1))
        {
            top += 1;
            if top == 1_u64 << 53 {
                top >>= 1;
                dropped += 1;
            }
        }
        let magnitude = if bits <= 53 {
            top as f64
        } else {
            let exponent = dropped + 52;
            if exponent >= 1024 {
                f64::INFINITY
            } else {
                f64::from_bits(((exponent as u64 + 1023) << 52) | (top & ((1_u64 << 52) - 1)))
            }
        };
        if self.sign < 0 {
            -magnitude
        } else {
            magnitude
        }
    }

    pub(super) fn bit(&self, bit: usize) -> bool {
        self.limbs
            .get(bit / 32)
            .is_some_and(|word| word & (1_u32 << (bit % 32)) != 0)
    }

    pub(super) fn any_bits_below(&self, bits: usize) -> bool {
        let full_words = (bits / 32).min(self.limbs.len());
        for (i, &word) in self.limbs[..full_words].iter().enumerate() {
            checkpoint(i);
            if word != 0 {
                return true;
            }
        }
        let extra = bits % 32;
        extra != 0
            && bits / 32 < self.limbs.len()
            && self.limbs[bits / 32] & ((1_u32 << extra) - 1) != 0
    }

    fn normalized(sign: i8, mut limbs: Vec<u32>) -> Self {
        let mut removed = 0;
        while limbs.last() == Some(&0) {
            checkpoint(removed);
            limbs.pop();
            removed += 1;
        }
        Self {
            sign: if limbs.is_empty() { 0 } else { sign },
            limbs,
        }
    }

    /// Knuth's normalized long division in base 2^32. Each quotient digit
    /// uses a two-limb estimate, a three-limb correction and one add-back.
    fn divide_magnitudes(dividend: &Self, divisor: &Self) -> Result<(Self, Self)> {
        let n = divisor.limbs.len();
        if n == 0 {
            return Err(Error::Arithmetic);
        }
        match dividend.cmp_abs(divisor) {
            Ordering::Less => return Ok((Self::zero(), dividend.abs()?)),
            Ordering::Equal => return Ok((Self::from_u64(1)?, Self::zero())),
            Ordering::Greater => {}
        }
        if n == 1 {
            let divisor = u64::from(divisor.limbs[0]);
            let mut limbs = zeroed(dividend.limbs.len())?;
            let mut remainder = 0_u64;
            for (i, &word) in dividend.limbs.iter().enumerate().rev() {
                checkpoint(i);
                let value = (remainder << 32) | u64::from(word);
                limbs[i] = (value / divisor) as u32;
                remainder = value % divisor;
            }
            return Ok((Self::normalized(1, limbs), Self::from_u64(remainder)?));
        }
        let shift = divisor.limbs[n - 1].leading_zeros();
        let mut v = zeroed(n)?;
        let dividend_len = dividend.limbs.len();
        let mut u = zeroed(dividend_len.checked_add(1).ok_or(Error::Resource)?)?;
        let mut carry = 0_u64;
        for (i, &word) in divisor.limbs.iter().enumerate() {
            checkpoint(i);
            let value = (u64::from(word) << shift) | carry;
            v[i] = value as u32;
            carry = value >> 32;
        }
        // Normalizing the highest divisor limb makes its high bit one,
        // without adding a limb, by the definition of leading_zeros().
        debug_assert_eq!(carry, 0);
        carry = 0;
        for (i, &word) in dividend.limbs.iter().enumerate() {
            checkpoint(i);
            let value = (u64::from(word) << shift) | carry;
            u[i] = value as u32;
            carry = value >> 32;
        }
        u[dividend_len] = carry as u32;
        let quotient_len = (dividend_len - n).checked_add(1).ok_or(Error::Resource)?;
        let mut quotient = zeroed(quotient_len)?;
        let top = u64::from(v[n - 1]);
        for j in (0..quotient_len).rev() {
            crate::work::checkpoint();
            let high = u64::from(u[j + n]);
            let next = u64::from(u[j + n - 1]);
            if high > top {
                return Err(Error::Arithmetic);
            }
            let (mut estimate, mut residual) = if high == top {
                (BASE - 1, next + top)
            } else {
                let pair = (high << 32) | next;
                (pair / top, pair % top)
            };
            // residual >= B already proves the correction inequality false.
            // Otherwise both products and their sum fit exactly in u64.
            while residual < BASE
                && estimate * u64::from(v[n - 2]) > (residual << 32) + u64::from(u[j + n - 2])
            {
                crate::work::checkpoint();
                estimate -= 1;
                residual += top;
            }
            let mut borrow = 0_u64;
            for (i, &word) in v.iter().enumerate() {
                checkpoint(i);
                let product = estimate * u64::from(word) + borrow;
                let (difference, underflow) = u[j + i].overflowing_sub(product as u32);
                u[j + i] = difference;
                borrow = (product >> 32) + u64::from(underflow);
            }
            let (difference, overestimated) = u[j + n].overflowing_sub(borrow as u32);
            u[j + n] = difference;
            if overestimated {
                estimate = estimate.checked_sub(1).ok_or(Error::Arithmetic)?;
                let mut carry = 0_u64;
                for (i, &word) in v.iter().enumerate() {
                    checkpoint(i);
                    let sum = u64::from(u[j + i]) + u64::from(word) + carry;
                    u[j + i] = sum as u32;
                    carry = sum >> 32;
                }
                // Discard the carry that cancels D4's borrowed high digit.
                u[j + n] = u[j + n].wrapping_add(carry as u32);
            }
            quotient[j] = estimate as u32;
        }
        let mut remainder = buffer(n)?;
        for i in 0..n {
            checkpoint(i);
            remainder.push(if shift == 0 {
                u[i]
            } else {
                (u[i] >> shift) | (u[i + 1] << (32 - shift))
            });
        }
        Ok((
            Self::normalized(1, quotient),
            Self::normalized(1, remainder),
        ))
    }
}

fn checkpoint(index: usize) {
    if index % CHUNK == 0 {
        crate::work::checkpoint();
    }
}

fn buffer(len: usize) -> Result<Vec<u32>> {
    len.checked_mul(std::mem::size_of::<u32>())
        .filter(|&bytes| bytes <= isize::MAX as usize)
        .ok_or(Error::Resource)?;
    let mut result = Vec::new();
    result.try_reserve_exact(len).map_err(|_| Error::Resource)?;
    Ok(result)
}

fn zeroed(len: usize) -> Result<Vec<u32>> {
    let mut result = buffer(len)?;
    while result.len() < len {
        crate::work::checkpoint();
        let next = result.len() + (len - result.len()).min(CHUNK);
        result.resize(next, 0);
    }
    Ok(result)
}

fn copy(source: &[u32]) -> Result<Vec<u32>> {
    let mut result = buffer(source.len())?;
    for chunk in source.chunks(CHUNK) {
        crate::work::checkpoint();
        result.extend_from_slice(chunk);
    }
    Ok(result)
}

/// Exact arbitrary-precision decimal rational `(num, den)` (`den > 0`) for any
/// finite `f64`, using Rust's shortest round-trip decimal representation so
/// literals past `i128` (`1e39`, `1e-39`, `1e300`) retain exact decimal meaning.
pub(super) fn decimal_ratio(value: f64) -> Result<Option<(Int, Int)>> {
    if !value.is_finite() {
        return Ok(None);
    }
    if value == 0.0 {
        return Ok(Some((Int::zero(), Int::from_u64(1)?)));
    }
    let formatted = format!("{value:e}");
    let (mantissa, exp_str) = formatted.split_once('e').ok_or(Error::Arithmetic)?;
    let exp10: i32 = exp_str.parse().map_err(|_| Error::Arithmetic)?;
    let (neg, unsigned) = match mantissa.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, mantissa),
    };
    let mut digits = 0_u64;
    let mut frac_digits = 0_i32;
    let mut after_dot = false;
    for byte in unsigned.bytes() {
        if byte == b'.' {
            after_dot = true;
        } else if byte.is_ascii_digit() {
            digits = digits
                .checked_mul(10)
                .and_then(|v| v.checked_add(u64::from(byte - b'0')))
                .ok_or(Error::Arithmetic)?;
            if after_dot {
                frac_digits += 1;
            }
        } else {
            return Ok(None);
        }
    }
    let mut total_exp = exp10 - frac_digits;
    while total_exp < 0 && digits % 10 == 0 {
        digits /= 10;
        total_exp += 1;
    }
    let mut num = Int::from_u64(digits)?;
    if neg {
        num.negate();
    }
    let den = if total_exp >= 0 {
        let p = pow10_int(total_exp as u32)?;
        num = num.mul(&p)?;
        Int::from_u64(1)?
    } else {
        pow10_int((-total_exp) as u32)?
    };
    Ok(Some((num, den)))
}

/// Exact arbitrary-precision decimal rational `(num, den)` (`den > 0`) for
/// canonical positive decimal digits `digits * 10^exp10`.
pub(super) fn decimal_digits_ratio(digits: &str, exp10: i32) -> Result<Option<(Int, Int)>> {
    if digits.is_empty() || digits.len() > 256 || exp10.unsigned_abs() > 10_000 {
        return Ok(None);
    }
    let mut num = Int::zero();
    let ten_pow = Int::from_u64(1_000_000_000_000_000_000)?;
    let mut i = 0;
    while i < digits.len() {
        crate::work::checkpoint();
        let end = (i + 18).min(digits.len());
        let chunk_len = end - i;
        let Ok(chunk) = digits[i..end].parse::<u64>() else {
            return Ok(None);
        };
        if i > 0 {
            let scale = if chunk_len == 18 {
                ten_pow.try_clone()?
            } else {
                pow10_int(chunk_len as u32)?
            };
            num = num.mul(&scale)?;
        }
        if chunk != 0 {
            num = num.add(&Int::from_u64(chunk)?)?;
        }
        i = end;
    }
    let den = if exp10 >= 0 {
        if exp10 > 0 {
            let p = pow10_int(exp10 as u32)?;
            num = num.mul(&p)?;
        }
        Int::from_u64(1)?
    } else {
        pow10_int(exp10.unsigned_abs())?
    };
    Ok(Some((num, den)))
}

fn pow10_int(mut exp: u32) -> Result<Int> {
    let mut acc = Int::from_u64(1)?;
    let mut base = Int::from_u64(10)?;
    while exp > 0 {
        crate::work::checkpoint();
        if exp & 1 == 1 {
            acc = acc.mul(&base)?;
        }
        exp >>= 1;
        if exp > 0 {
            base = base.mul(&base)?;
        }
    }
    Ok(acc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::assert_cancelled;

    fn pow2(shift: usize) -> Int {
        unsigned(1).shl(shift).unwrap()
    }

    fn sum_powers(shifts: &[usize], extra: u128) -> Int {
        shifts
            .iter()
            .fold(unsigned(extra), |acc, &s| acc.add(&pow2(s)).unwrap())
    }

    // Construct oracle inputs directly, without the arithmetic being tested.
    fn unsigned(mut value: u128) -> Int {
        let mut limbs = Vec::new();
        while value != 0 {
            limbs.push(value as u32);
            value >>= 32;
        }
        Int {
            sign: i8::from(!limbs.is_empty()),
            limbs,
        }
    }
    fn signed(value: i128) -> Int {
        let mut result = unsigned(value.unsigned_abs());
        if value < 0 {
            result.sign = -1;
        }
        result
    }
    fn as_unsigned(value: &Int) -> u128 {
        assert!(value.limbs.len() <= 4);
        value
            .limbs
            .iter()
            .rev()
            .fold(0, |result, &word| (result << 32) | u128::from(word))
    }
    fn as_signed(value: &Int) -> i128 {
        let magnitude = i128::try_from(as_unsigned(value)).unwrap();
        magnitude * i128::from(value.sign)
    }
    fn next(state: &mut u128) -> u128 {
        *state ^= *state << 13;
        *state ^= *state >> 17;
        *state ^= *state << 43;
        *state
    }
    fn identity(dividend: &Int, divisor: &Int) -> (Int, Int) {
        let (quotient, remainder) = dividend.div_rem(divisor).unwrap();
        assert_eq!(
            quotient.mul(divisor).unwrap().add(&remainder).unwrap(),
            *dividend
        );
        assert_eq!(remainder.cmp_abs(divisor), Ordering::Less);
        assert!(remainder.is_zero() || remainder.sign() == dividend.sign());
        (quotient, remainder)
    }

    #[test]
    fn signs_zero_and_signed_constructors_are_normalized() {
        assert_eq!(
            Int::from_i64(i64::MIN).unwrap(),
            signed(i128::from(i64::MIN))
        );
        assert_eq!(
            Int::from_u64(u64::MAX).unwrap(),
            unsigned(u128::from(u64::MAX))
        );
        assert_eq!(Int::zero().negated().unwrap(), Int::zero());
        assert_eq!(Int::zero().bit_len(), Ok(0));
        assert!(Int::from_i64(1).unwrap().is_one());
        assert!(!Int::from_i64(-1).unwrap().is_one());
        for left in [-193_i128, -1, 0, 1, 193] {
            for right in [-211_i128, -1, 0, 1, 211] {
                let a = signed(left);
                let b = signed(right);
                assert_eq!(a.cmp(&b), left.cmp(&right));
                assert_eq!(a.cmp_abs(&b), left.abs().cmp(&right.abs()));
                assert_eq!(as_signed(&a.add(&b).unwrap()), left + right);
                assert_eq!(as_signed(&a.sub(&b).unwrap()), left - right);
                assert_eq!(as_signed(&a.mul(&b).unwrap()), left * right);
                if right != 0 {
                    let (q, r) = identity(&a, &b);
                    assert_eq!(as_signed(&q), left / right);
                    assert_eq!(as_signed(&r), left % right);
                }
            }
        }
        assert_eq!(signed(7).div_rem(&Int::zero()), Err(Error::Arithmetic));
        assert_eq!(signed(7).exact_div(&signed(3)), Err(Error::Arithmetic));
        assert_eq!(signed(-21).exact_div(&signed(3)).unwrap(), signed(-7));
    }

    #[test]
    fn scalar_arithmetic_matches_independent_u128_oracle() {
        let mut state = 0x5ec6_4ff9_2331_67da_21f3_b9e5_087c_135d_u128;
        for _ in 0..768 {
            let left = next(&mut state) & ((1_u128 << 120) - 1);
            let right = next(&mut state) & ((1_u128 << 120) - 1);
            let a = unsigned(left);
            let b = unsigned(right);
            assert_eq!(as_unsigned(&a.add(&b).unwrap()), left + right);
            let difference = a.sub(&b).unwrap();
            assert_eq!(as_unsigned(&difference), left.abs_diff(right));
            assert_eq!(
                difference.sign(),
                match left.cmp(&right) {
                    Ordering::Less => -1,
                    Ordering::Equal => 0,
                    Ordering::Greater => 1,
                }
            );
            let left_small = left as u64;
            let right_small = right as u64;
            assert_eq!(
                as_unsigned(
                    &unsigned(u128::from(left_small))
                        .mul(&unsigned(u128::from(right_small)))
                        .unwrap()
                ),
                u128::from(left_small) * u128::from(right_small)
            );
            let shift = (right % 64) as usize;
            let shifted = unsigned(u128::from(left_small)).shl(shift).unwrap();
            assert_eq!(as_unsigned(&shifted), u128::from(left_small) << shift);
            assert_eq!(
                as_unsigned(&shifted.shr(shift).unwrap()),
                u128::from(left_small)
            );
            assert_eq!(as_unsigned(&a.shr(shift).unwrap()), left >> shift);
            assert_eq!(a.bit_len().unwrap(), (128 - left.leading_zeros()) as usize);
        }
    }

    #[test]
    fn normalized_division_matches_independent_u128_oracle() {
        let mut state = 0x1b88_43d9_8bfa_24e0_45e2_f03c_9f4d_1027_u128;
        for _ in 0..1024 {
            let left = next(&mut state);
            let right = (next(&mut state) >> (next(&mut state) % 96)) | 1;
            let (quotient, remainder) = identity(&unsigned(left), &unsigned(right));
            assert_eq!(as_unsigned(&quotient), left / right);
            assert_eq!(as_unsigned(&remainder), left % right);
        }
    }

    #[test]
    fn normalized_estimates_correct_once_twice_saturate_and_add_back() {
        let b = 1_u128 << 32;
        let divisor = b * (b / 2) + b - 1;
        // These exercise one estimate decrement, two decrements, and the
        // saturated estimate when the high dividend digit equals v[n-1].
        for dividend in [b * b + b - 3, (b - 2) * divisor - 1, b * divisor - 1] {
            let (quotient, remainder) = identity(&unsigned(dividend), &unsigned(divisor));
            assert_eq!(as_unsigned(&quotient), dividend / divisor);
            assert_eq!(as_unsigned(&remainder), dividend % divisor);
        }
        // Top three digits suggest quotient 2; the low digit requires D6's
        // add-back. Three divisor limbs are necessary for this case.
        let divisor = b * b * (b / 2) + 1;
        let dividend = 2 * divisor - 1;
        let (quotient, remainder) = identity(&unsigned(dividend), &unsigned(divisor));
        assert_eq!(quotient, unsigned(1));
        assert_eq!(remainder, unsigned(divisor - 1));
    }

    #[test]
    fn multiword_division_and_gcd_extend_beyond_u128() {
        let one = unsigned(1);
        let divisor = pow2(256).sub(&one).unwrap();
        let dividend = pow2(1024).sub(&one).unwrap();
        let quotient = sum_powers(&[768, 512, 256], 1);
        let (actual, remainder) = identity(&dividend, &divisor);
        assert_eq!(actual, quotient);
        assert!(remainder.is_zero());
        assert_eq!(dividend.exact_div(&divisor).unwrap(), quotient);
        let divisor = sum_powers(&[257, 128], 129);
        let quotient = sum_powers(&[193, 65], 7);
        let remainder = divisor.sub(&one).unwrap();
        let dividend = divisor.mul(&quotient).unwrap().add(&remainder).unwrap();
        for (a_negative, b_negative) in [(false, false), (true, false), (false, true), (true, true)]
        {
            let mut a = dividend.try_clone().unwrap();
            let mut b = divisor.try_clone().unwrap();
            if a_negative {
                a.negate();
            }
            if b_negative {
                b.negate();
            }
            let (q, r) = identity(&a, &b);
            assert_eq!(q.abs().unwrap(), quotient);
            assert_eq!(r.abs().unwrap(), remainder);
        }
        let factor = sum_powers(&[281], 17);
        let a = factor.mul(&unsigned(15)).unwrap().negated().unwrap();
        let b = factor.mul(&unsigned(28)).unwrap();
        assert_eq!(a.gcd(&b).unwrap(), factor);
        assert_eq!(a.gcd(&Int::zero()).unwrap(), a.abs().unwrap());
        assert_eq!(Int::zero().gcd(&Int::zero()).unwrap(), Int::zero());
    }

    #[test]
    fn float_conversion_rounds_ties_even_and_handles_exponent_carry() {
        for value in [
            0,
            1,
            (1_u128 << 53) - 1,
            1_u128 << 53,
            (1_u128 << 53) + 1,
            (1_u128 << 53) + 2,
            (1_u128 << 53) + 3,
            u128::MAX,
        ] {
            assert_eq!(unsigned(value).to_f64(), value as f64);
        }
        let one = unsigned(1);
        let maximum = pow2(1024).sub(&pow2(971)).unwrap();
        assert_eq!(maximum.to_f64(), f64::MAX);
        let below_half = maximum.add(&pow2(970)).unwrap().sub(&one).unwrap();
        assert_eq!(below_half.to_f64(), f64::MAX);
        let at_half = below_half.add(&one).unwrap();
        assert_eq!(at_half.to_f64(), f64::INFINITY);
        assert_eq!(at_half.negated().unwrap().to_f64(), f64::NEG_INFINITY);
        assert_eq!(pow2(1024).to_f64(), f64::INFINITY);
    }

    #[test]
    fn buffers_reject_address_overflow_and_limb_walks_are_cancellable() {
        assert_eq!(buffer(usize::MAX), Err(Error::Resource));
        let large = pow2(32 * 1024).sub(&unsigned(1)).unwrap();
        let equal = large.try_clone().unwrap();
        assert_cancelled(4, || large.cmp_abs(&equal));
        assert_cancelled(4, || large.try_clone());
    }
}
