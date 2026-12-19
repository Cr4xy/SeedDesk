//! Arbitrary-precision ball arithmetic representing [(mid - rad) * 2^exp, (mid + rad) * 2^exp] with
//! rad >= 0.
//! Operations round errors outward into rad for sound refutation (0 outside L - R) and 128 -> 256
//! -> 512-bit confirmation.

use std::cmp::Ordering;
use std::sync::OnceLock;

use super::integer::{Error, Int, Result};
use crate::eval::Angle;
use crate::expr::{BinaryOp, Constant, Expr, Function, Var};

pub(crate) const PREC_FAST: usize = 128;
pub(crate) const PREC_HIGH: usize = 256;
pub(crate) const PREC_EXTRA: usize = 512;

/// Extra bits used when precomputing shared transcendental constants.
const CONST_PREC: usize = 576;

/// Cap exponent shift before absorbing smaller ball into radius (prevents giant shifts on 1e300 +
/// 1e-300).
const MAX_ALIGN_EXTRA: usize = 64;

/// A closed real ball `[(mid - rad) * 2^exp, (mid + rad) * 2^exp]`, `rad >= 0`.
#[derive(Debug)]
pub(crate) struct Ball {
    mid: Int,
    rad: Int,
    exp: i32,
}

#[derive(Debug)]
pub(crate) enum BallEval {
    Defined(Ball),
    Undefined,
    Unknown,
}

#[derive(Debug)]
pub(crate) enum ComplexBallEval {
    Defined(ComplexBall),
    Undefined,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BallComparison {
    /// `0` lies strictly outside `L - R`: mathematically proven unequal.
    Disjoint,
    /// `0` lies inside `L - R` at high precision with tiny relative radius.
    AgreesTight,
    Undefined,
    Inconclusive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SampledVerdict {
    Refuted,
    /// Every defined sample agreed within tight 256-bit balls (and no non-analytic ops).
    Confirmed,
    Inconclusive,
}

#[derive(Debug)]
pub(crate) struct ComplexBall {
    pub(crate) re: Ball,
    pub(crate) im: Ball,
}

fn int_one() -> Result<Int> {
    Int::from_u64(1)
}

/// Shift `value >= 0` right by `shift` bits, rounding UP toward `+inf`.
fn shr_ceil(value: &Int, shift: usize) -> Result<Int> {
    if value.is_zero() || shift == 0 {
        return value.abs();
    }
    let abs = value.abs()?;
    let q = abs.shr(shift)?;
    if abs.any_bits_below(shift) {
        q.add(&int_one()?)
    } else {
        Ok(q)
    }
}

fn isqrt(n: &Int) -> Result<Int> {
    if n.is_zero() {
        return Ok(Int::zero());
    }
    if n.sign() < 0 {
        return Err(Error::Arithmetic);
    }
    let bits = n.bit_len()?;
    let mut x = int_one()?.shl(bits.div_ceil(2))?;
    loop {
        crate::work::checkpoint();
        let (q, _) = n.div_rem(&x)?;
        let next = x.add(&q)?.shr(1)?;
        if next.cmp(&x) != Ordering::Less {
            return Ok(x);
        }
        x = next;
    }
}

fn ceil_log2(n: &Int) -> Result<usize> {
    let bits = n.bit_len()?;
    if bits == 0 {
        return Ok(0);
    }
    if n.any_bits_below(bits - 1) {
        Ok(bits)
    } else {
        Ok(bits - 1)
    }
}

fn div_ceil(a: &Int, b: &Int) -> Result<Int> {
    if a.is_zero() {
        return Ok(Int::zero());
    }
    let (q, r) = a.div_rem(b)?;
    if r.is_zero() {
        Ok(q)
    } else {
        q.add(&int_one()?)
    }
}

impl Ball {
    pub(crate) fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            mid: self.mid.try_clone()?,
            rad: self.rad.try_clone()?,
            exp: self.exp,
        })
    }

    pub(crate) fn zero() -> Self {
        Self {
            mid: Int::zero(),
            rad: Int::zero(),
            exp: 0,
        }
    }

    pub(crate) fn from_i64(value: i64) -> Result<Self> {
        Ok(Self {
            mid: Int::from_i64(value)?,
            rad: Int::zero(),
            exp: 0,
        })
    }

    /// Convert a finite `f64` literal using its exact shortest decimal reading
    /// (arbitrary precision, avoiding any `i128` cliff on `1e39`/`1e-39`).
    pub(crate) fn from_decimal_or_f64(value: f64, prec: usize) -> Result<Self> {
        if !value.is_finite() {
            return Err(Error::Arithmetic);
        }
        if value == 0.0 {
            return Ok(Self::zero());
        }
        if let Some((num, den)) = super::integer::decimal_ratio(value)? {
            if den.is_one() {
                return Ok(Self {
                    mid: num,
                    rad: Int::zero(),
                    exp: 0,
                });
            }
            let num_ball = Self {
                mid: num,
                rad: Int::zero(),
                exp: 0,
            };
            let den_ball = Self {
                mid: den,
                rad: Int::zero(),
                exp: 0,
            };
            if let BallEval::Defined(ball) = num_ball.div(&den_ball, prec + 16)? {
                return ball.round_to(prec);
            }
        }
        Self::from_f64(value)
    }

    /// Exact conversion of canonical positive decimal digits (`digits * 10^exp10`)
    /// rounded to `prec` bits.
    pub(crate) fn from_decimal_digits(digits: &str, exp10: i32, prec: usize) -> Result<Self> {
        let Some((num, den)) = super::integer::decimal_digits_ratio(digits, exp10)? else {
            return Err(Error::Arithmetic);
        };
        if den.is_one() {
            return Self {
                mid: num,
                rad: Int::zero(),
                exp: 0,
            }
            .round_to(prec);
        }
        let num_ball = Self {
            mid: num,
            rad: Int::zero(),
            exp: 0,
        };
        let den_ball = Self {
            mid: den,
            rad: Int::zero(),
            exp: 0,
        };
        match num_ball.div(&den_ball, prec + 16)? {
            BallEval::Defined(ball) => ball.round_to(prec),
            _ => Err(Error::Arithmetic),
        }
    }

    /// Exact conversion of a finite `f64` with zero radius.
    pub(crate) fn from_f64(value: f64) -> Result<Self> {
        if !value.is_finite() {
            return Err(Error::Arithmetic);
        }
        if value == 0.0 {
            return Ok(Self::zero());
        }
        let bits = value.to_bits();
        let field = ((bits >> 52) & 0x7ff) as i32;
        let mut mantissa = bits & ((1_u64 << 52) - 1);
        let mut exp = if field == 0 {
            -1074
        } else {
            mantissa |= 1_u64 << 52;
            field - 1075
        };
        let tz = mantissa.trailing_zeros();
        mantissa >>= tz;
        exp += tz as i32;
        let mut mid = Int::from_u64(mantissa)?;
        if bits >> 63 != 0 {
            mid.negate();
        }
        Ok(Self {
            mid,
            rad: Int::zero(),
            exp,
        })
    }

    /// Round midpoint to at most `prec` significant bits, folding truncation
    /// error strictly upward into `rad`.
    pub(crate) fn round_to(&self, prec: usize) -> Result<Self> {
        let mid_bits = self.mid.bit_len()?;
        let rad_bits = self.rad.bit_len()?;
        let max_bits = mid_bits.max(rad_bits);
        if max_bits <= prec {
            return self.try_clone();
        }
        let shift = max_bits - prec;
        let new_exp = self
            .exp
            .checked_add(i32::try_from(shift).map_err(|_| Error::Resource)?)
            .ok_or(Error::Resource)?;
        let new_mid = self.mid.shr(shift)?;
        let truncated = self.mid.any_bits_below(shift);
        // Exact error bound: |mid - new_mid*2^shift| + rad < (truncated ? 2^shift : 0) + rad.
        // Dividing by 2^shift and rounding up yields `shr_ceil(rad, shift) + u(truncated)`.
        let mut new_rad = shr_ceil(&self.rad, shift)?;
        if truncated {
            new_rad = new_rad.add(&int_one()?)?;
        }
        Ok(Self {
            mid: new_mid,
            rad: new_rad,
            exp: new_exp,
        })
    }

    pub(crate) fn is_exact_zero(&self) -> bool {
        self.mid.is_zero() && self.rad.is_zero()
    }

    pub(crate) fn contains_zero(&self) -> bool {
        self.mid.cmp_abs(&self.rad) != Ordering::Greater
    }

    pub(crate) fn strictly_positive(&self) -> bool {
        self.mid.sign() > 0 && self.mid.cmp_abs(&self.rad) == Ordering::Greater
    }

    pub(crate) fn strictly_negative(&self) -> bool {
        self.mid.sign() < 0 && self.mid.cmp_abs(&self.rad) == Ordering::Greater
    }

    /// Upper bound on `log2(|x|)` for every `x` in the ball, or `None` if exact zero.
    pub(crate) fn mag_log2_upper(&self) -> Result<Option<i32>> {
        let upper = self.mid.abs()?.add(&self.rad)?;
        if upper.is_zero() {
            return Ok(None);
        }
        let bits = ceil_log2(&upper)?;
        let log2 = self
            .exp
            .checked_add(i32::try_from(bits).map_err(|_| Error::Resource)?)
            .ok_or(Error::Resource)?;
        Ok(Some(log2))
    }

    pub(crate) fn rad_log2_upper(&self) -> Result<Option<i32>> {
        if self.rad.is_zero() {
            return Ok(None);
        }
        let bits = ceil_log2(&self.rad)?;
        let log2 = self
            .exp
            .checked_add(i32::try_from(bits).map_err(|_| Error::Resource)?)
            .ok_or(Error::Resource)?;
        Ok(Some(log2))
    }

    pub(crate) fn neg(&self) -> Result<Self> {
        Ok(Self {
            mid: self.mid.negated()?,
            rad: self.rad.try_clone()?,
            exp: self.exp,
        })
    }

    pub(crate) fn scale_pow2(&self, delta: i32) -> Result<Self> {
        if self.is_exact_zero() {
            return Ok(Self::zero());
        }
        let exp = self.exp.checked_add(delta).ok_or(Error::Resource)?;
        Ok(Self {
            mid: self.mid.try_clone()?,
            rad: self.rad.try_clone()?,
            exp,
        })
    }

    pub(crate) fn add(&self, other: &Self, prec: usize) -> Result<Self> {
        if self.is_exact_zero() {
            return other.round_to(prec);
        }
        if other.is_exact_zero() {
            return self.round_to(prec);
        }
        let max_gap = prec + MAX_ALIGN_EXTRA;
        let diff = i64::from(self.exp) - i64::from(other.exp);
        if diff == 0 {
            let mid = self.mid.add(&other.mid)?;
            let rad = self.rad.add(&other.rad)?;
            return Self {
                mid,
                rad,
                exp: self.exp,
            }
            .round_to(prec);
        }
        if diff > 0 {
            let gap = usize::try_from(diff).map_err(|_| Error::Resource)?;
            if gap <= max_gap {
                let mid = self.mid.shl(gap)?.add(&other.mid)?;
                let rad = self.rad.shl(gap)?.add(&other.rad)?;
                return Self {
                    mid,
                    rad,
                    exp: other.exp,
                }
                .round_to(prec);
            }
            // Boost short midpoints to prec + 16 bits before absorbing small operands (prevents 1 +
            // 1e-20 -> [0, 2]).
            let self_bits = self.mid.bit_len()?.max(self.rad.bit_len()?);
            let boost = (prec + 16).saturating_sub(self_bits).min(gap);
            let new_gap = gap - boost;
            let boost_i32 = i32::try_from(boost).map_err(|_| Error::Resource)?;
            let new_exp = self.exp.checked_sub(boost_i32).ok_or(Error::Resource)?;
            let s_mid = self.mid.shl(boost)?;
            let s_rad = self.rad.shl(boost)?;
            if new_gap <= max_gap {
                let mid = s_mid.shl(new_gap)?.add(&other.mid)?;
                let rad = s_rad.shl(new_gap)?.add(&other.rad)?;
                return Self {
                    mid,
                    rad,
                    exp: other.exp,
                }
                .round_to(prec);
            }
            // `other` is genuinely far below `prec` bits of `self`: absorb into `s_rad`.
            let other_mag = other.mid.abs()?.add(&other.rad)?;
            let extra = shr_ceil(&other_mag, new_gap)?;
            return Self {
                mid: s_mid,
                rad: s_rad.add(&extra)?,
                exp: new_exp,
            }
            .round_to(prec);
        }
        other.add(self, prec)
    }

    pub(crate) fn sub(&self, other: &Self, prec: usize) -> Result<Self> {
        self.add(&other.neg()?, prec)
    }

    pub(crate) fn mul(&self, other: &Self, prec: usize) -> Result<Self> {
        if self.is_exact_zero() || other.is_exact_zero() {
            return Ok(Self::zero());
        }
        let exp = self.exp.checked_add(other.exp).ok_or(Error::Resource)?;
        let mid = self.mid.mul(&other.mid)?;
        let rad = if self.rad.is_zero() && other.rad.is_zero() {
            Int::zero()
        } else {
            let t1 = self.mid.abs()?.mul(&other.rad)?;
            let t2 = other.mid.abs()?.mul(&self.rad)?;
            let t3 = self.rad.mul(&other.rad)?;
            t1.add(&t2)?.add(&t3)?
        };
        Self { mid, rad, exp }.round_to(prec)
    }

    pub(crate) fn div(&self, other: &Self, prec: usize) -> Result<BallEval> {
        if other.is_exact_zero() {
            return Ok(BallEval::Undefined);
        }
        if other.contains_zero() {
            return Ok(BallEval::Unknown);
        }
        if self.is_exact_zero() {
            return Ok(BallEval::Defined(Self::zero()));
        }
        let a_bits = self.mid.bit_len()?;
        let b_bits = other.mid.bit_len()?;
        // Ensure shifted numerator has at least `prec + 4` quotient bits.
        let shift = prec + 4 + b_bits.saturating_sub(a_bits);
        let shift_i32 = i32::try_from(shift).map_err(|_| Error::Resource)?;
        let exp = self
            .exp
            .checked_sub(other.exp)
            .and_then(|e| e.checked_sub(shift_i32))
            .ok_or(Error::Resource)?;
        let num_shifted = self.mid.shl(shift)?;
        let (q_mid, rem) = num_shifted.div_rem(&other.mid)?;
        let mut q_rad = if rem.is_zero() {
            Int::zero()
        } else {
            int_one()?
        };
        if !self.rad.is_zero() || !other.rad.is_zero() {
            let abs_b = other.mid.abs()?;
            let b_min = abs_b.sub(&other.rad)?;
            debug_assert!(b_min.sign() > 0);
            let err_num = self
                .rad
                .mul(&abs_b)?
                .add(&self.mid.abs()?.mul(&other.rad)?)?
                .shl(shift)?;
            let err_den = b_min.mul(&abs_b)?;
            q_rad = q_rad.add(&div_ceil(&err_num, &err_den)?)?;
        }
        Ok(BallEval::Defined(
            Self {
                mid: q_mid,
                rad: q_rad,
                exp,
            }
            .round_to(prec)?,
        ))
    }

    pub(crate) fn abs(&self) -> Result<Self> {
        if self.mid.sign() >= 0 && !self.contains_zero() {
            return self.try_clone();
        }
        if self.mid.sign() < 0 && !self.contains_zero() {
            return self.neg();
        }
        // Straddles zero: `|x| in [0, |mid| + rad]`, represented as `mid = rad = ceil((|mid|+rad)/2)`!
        let upper = self.mid.abs()?.add(&self.rad)?;
        let half = shr_ceil(&upper, 1)?;
        Ok(Self {
            mid: half.try_clone()?,
            rad: half,
            exp: self.exp,
        })
    }

    pub(crate) fn sqrt(&self, prec: usize) -> Result<BallEval> {
        if self.strictly_negative() {
            return Ok(BallEval::Undefined);
        }
        if self.is_exact_zero() {
            return Ok(BallEval::Defined(Self::zero()));
        }
        if !self.strictly_positive() {
            let lo_sign = self.mid.sub(&self.rad)?.sign();
            if lo_sign < 0 {
                return Ok(BallEval::Unknown);
            }
            let hi_val = self.mid.add(&self.rad)?;
            let hi_ball = Self {
                mid: hi_val,
                rad: Int::zero(),
                exp: self.exp,
            };
            let BallEval::Defined(root_hi) = hi_ball.sqrt(prec)? else {
                return Ok(BallEval::Unknown);
            };
            let upper = root_hi.mid.abs()?.add(&root_hi.rad)?;
            let half = shr_ceil(&upper, 1)?;
            return Ok(BallEval::Defined(
                Self {
                    mid: half.try_clone()?,
                    rad: half,
                    exp: root_hi.exp,
                }
                .round_to(prec)?,
            ));
        }
        // Strictly positive: shift `mid` so total bit length >= 2*prec + 8 and exponent is even.
        let bits = self.mid.bit_len()?;
        let target_bits = 2 * prec + 8;
        let mut shift = target_bits.saturating_sub(bits);
        if (i64::from(self.exp) - i64::try_from(shift).map_err(|_| Error::Resource)?) % 2 != 0 {
            shift += 1;
        }
        let shift_i32 = i32::try_from(shift).map_err(|_| Error::Resource)?;
        let shifted_exp = self.exp.checked_sub(shift_i32).ok_or(Error::Resource)?;
        let out_exp = shifted_exp / 2;
        let mid_s = self.mid.shl(shift)?;
        let root = isqrt(&mid_s)?;
        let mut rad = if root.mul(&root)? == mid_s {
            Int::zero()
        } else {
            int_one()?
        };
        if !self.rad.is_zero() {
            let rad_s = self.rad.shl(shift)?;
            let lo_s = mid_s.sub(&rad_s)?;
            let root_lo = isqrt(&lo_s)?;
            // `|sqrt(mid ± rad) - sqrt(mid)| <= rad / (sqrt(lo) + sqrt(mid)) <= rad / max(1, root_lo + root)`.
            let denom = root_lo.add(&root)?;
            let denom = if denom.is_zero() { int_one()? } else { denom };
            rad = rad.add(&div_ceil(&rad_s, &denom)?)?;
        }
        Ok(BallEval::Defined(
            Self {
                mid: root,
                rad,
                exp: out_exp,
            }
            .round_to(prec)?,
        ))
    }

    fn nearest_i64(&self) -> Result<Option<i64>> {
        if let Some(m) = self.mag_log2_upper()? {
            if m > 40 {
                return Ok(None);
            }
        }
        let rounded = if self.exp >= 0 {
            let shift = usize::try_from(self.exp).map_err(|_| Error::Resource)?;
            self.mid.shl(shift)?
        } else {
            let neg_exp = self.exp.checked_neg().ok_or(Error::Resource)?;
            let shift = usize::try_from(neg_exp).map_err(|_| Error::Resource)?;
            let abs = self.mid.abs()?;
            let mut q = abs.shr(shift)?;
            if shift > 0 && abs.bit(shift - 1) {
                q = q.add(&int_one()?)?;
            }
            if self.mid.sign() < 0 {
                q.negate();
            }
            q
        };
        let approx = rounded.to_f64();
        if !approx.is_finite() || approx.abs() > 1e12 {
            return Ok(None);
        }
        Ok(Some(approx as i64))
    }

    fn exact_i64(&self) -> Result<Option<i64>> {
        if !self.rad.is_zero() {
            return Ok(None);
        }
        if self.mid.is_zero() {
            return Ok(Some(0));
        }
        if self.exp < 0 {
            let neg_exp = self.exp.checked_neg().ok_or(Error::Resource)?;
            let shift = usize::try_from(neg_exp).map_err(|_| Error::Resource)?;
            if self.mid.any_bits_below(shift) {
                return Ok(None);
            }
        }
        self.nearest_i64()
    }

    pub(crate) fn powi(&self, exp: i32, prec: usize) -> Result<BallEval> {
        if exp == 0 {
            return Ok(BallEval::Defined(Self::from_i64(1)?));
        }
        if exp < 0 {
            let Some(pos) = exp.checked_neg() else {
                return Ok(BallEval::Unknown);
            };
            let BallEval::Defined(p) = self.powi(pos, prec + 16)? else {
                return Ok(BallEval::Unknown);
            };
            return Self::from_i64(1)?.div(&p, prec);
        }
        let work = prec + 16;
        let mut acc = Self::from_i64(1)?;
        let mut base = self.try_clone()?;
        let mut rem = exp as u32;
        while rem > 0 {
            crate::work::checkpoint();
            if rem & 1 == 1 {
                acc = acc.mul(&base, work)?;
            }
            rem >>= 1;
            if rem > 0 {
                base = base.mul(&base, work)?;
            }
        }
        Ok(BallEval::Defined(acc.round_to(prec)?))
    }

    pub(crate) fn exp(&self, prec: usize) -> Result<BallEval> {
        if self.is_exact_zero() {
            return Ok(BallEval::Defined(Self::from_i64(1)?));
        }
        if let Some(m) = self.mag_log2_upper()? {
            if m > 16 {
                return Ok(BallEval::Unknown);
            }
        }
        let work = prec + 32;
        let ln2 = const_ln2(work)?;
        let mid_only = Self {
            mid: self.mid.try_clone()?,
            rad: Int::zero(),
            exp: self.exp,
        };
        let BallEval::Defined(ratio) = mid_only.div(&ln2, 64)? else {
            return Ok(BallEval::Unknown);
        };
        let Some(k) = ratio.nearest_i64()? else {
            return Ok(BallEval::Unknown);
        };
        if k.abs() > 100_000 {
            return Ok(BallEval::Unknown);
        }
        let k_ln2 = Self::from_i64(k)?.mul(&ln2, work)?;
        let r = mid_only.sub(&k_ln2, work)?;
        if r.mag_log2_upper()?.is_some_and(|m| m >= 0) {
            return Ok(BallEval::Unknown);
        }
        // Halve 6 times: |r'| <= ln(2)/128 < 0.006.
        const HALVINGS: i32 = 6;
        let rp = r.scale_pow2(-HALVINGS)?;
        let mut sum = Self::from_i64(1)?;
        let mut term = Self::from_i64(1)?;
        let n_terms = (work / 7) + 12;
        for n in 1..=n_terms {
            crate::work::checkpoint();
            term = term.mul(&rp, work)?;
            let BallEval::Defined(next) = term.div(&Self::from_i64(n as i64)?, work)? else {
                return Ok(BallEval::Unknown);
            };
            term = next;
            sum = sum.add(&term, work)?;
            if let Some(m) = term.mag_log2_upper()? {
                if m < -(work as i32) {
                    break;
                }
            } else {
                break;
            }
        }
        // Conservative remainder: 2 * |last_term| (valid since |rp| < 0.5).
        let rem_bound = term.abs()?.scale_pow2(1)?;
        sum = sum.add_error(&rem_bound, work)?;
        for _ in 0..HALVINGS {
            sum = sum.mul(&sum, work)?;
        }
        let mut res = sum.scale_pow2(k as i32)?;
        // Propagate input radius: |exp(mid ± rad) - exp(mid)| <= exp(mid) * (exp(rad) - 1).
        if !self.rad.is_zero() {
            let rad_ball = Self {
                mid: self.rad.try_clone()?,
                rad: Int::zero(),
                exp: self.exp,
            };
            let Some(rl) = rad_ball.mag_log2_upper()? else {
                return Ok(BallEval::Defined(res.round_to(prec)?));
            };
            if rl >= 0 {
                return Ok(BallEval::Unknown);
            }
            // For 0 <= rad < 1, exp(rad) - 1 <= 2 * rad.
            let prop = res.abs()?.mul(&rad_ball.scale_pow2(1)?, work)?;
            res = res.add_error(&prop, work)?;
        }
        Ok(BallEval::Defined(res.round_to(prec)?))
    }

    pub(crate) fn sin_cos(&self, prec: usize) -> Result<Option<(Self, Self)>> {
        if let Some(m) = self.mag_log2_upper()? {
            if m > 36 {
                return Ok(None);
            }
        }
        let work = prec + 32;
        let half_pi = const_pi(work + 32)?.scale_pow2(-1)?;
        let mid_only = Self {
            mid: self.mid.try_clone()?,
            rad: Int::zero(),
            exp: self.exp,
        };
        let BallEval::Defined(ratio) = mid_only.div(&half_pi, 64)? else {
            return Ok(None);
        };
        let Some(k) = ratio.nearest_i64()? else {
            return Ok(None);
        };
        let k_half_pi = Self::from_i64(k)?.mul(&half_pi, work + 16)?;
        let r = mid_only.sub(&k_half_pi, work)?;
        if r.mag_log2_upper()?.is_some_and(|m| m > 0) {
            return Ok(None);
        }
        // Halve 6 times: |r'| <= pi/256 < 0.0125.
        const HALVINGS: i32 = 6;
        let rp = r.scale_pow2(-HALVINGS)?;
        let rp2 = rp.mul(&rp, work)?;
        let mut s_sum = rp.try_clone()?;
        let mut s_term = rp.try_clone()?;
        let mut c_sum = Self::from_i64(1)?;
        let mut c_term = Self::from_i64(1)?;
        let max_k = (work / 12) + 10;
        for step in 1..=max_k {
            crate::work::checkpoint();
            let d1 = (2 * step) as i64;
            let d2 = (2 * step + 1) as i64;
            let s_den = Self::from_i64(d1 * d2)?;
            let BallEval::Defined(next_s) = s_term.mul(&rp2, work)?.neg()?.div(&s_den, work)?
            else {
                return Ok(None);
            };
            s_term = next_s;
            s_sum = s_sum.add(&s_term, work)?;

            let c_den = Self::from_i64((2 * step - 1) as i64 * d1)?;
            let BallEval::Defined(next_c) = c_term.mul(&rp2, work)?.neg()?.div(&c_den, work)?
            else {
                return Ok(None);
            };
            c_term = next_c;
            c_sum = c_sum.add(&c_term, work)?;

            let s_small = s_term.mag_log2_upper()?.is_none_or(|m| m < -(work as i32));
            let c_small = c_term.mag_log2_upper()?.is_none_or(|m| m < -(work as i32));
            if s_small && c_small {
                break;
            }
        }
        // Alternating series remainder is bounded by 2 * |last term|.
        s_sum = s_sum.add_error(&s_term.abs()?.scale_pow2(1)?, work)?;
        c_sum = c_sum.add_error(&c_term.abs()?.scale_pow2(1)?, work)?;
        let one = Self::from_i64(1)?;
        for _ in 0..HALVINGS {
            let next_s = s_sum.mul(&c_sum, work)?.scale_pow2(1)?;
            let next_c = c_sum.mul(&c_sum, work)?.scale_pow2(1)?.sub(&one, work)?;
            s_sum = next_s;
            c_sum = next_c;
        }
        let (mut s_out, mut c_out) = match k.rem_euclid(4) {
            0 => (s_sum, c_sum),
            1 => (c_sum, s_sum.neg()?),
            2 => (s_sum.neg()?, c_sum.neg()?),
            _ => (c_sum.neg()?, s_sum),
        };
        // Propagate input radius: |sin'| <= 1 and |cos'| <= 1, so output error += self.rad.
        if !self.rad.is_zero() {
            let rad_ball = Self {
                mid: self.rad.try_clone()?,
                rad: Int::zero(),
                exp: self.exp,
            };
            s_out = s_out.add_error(&rad_ball, work)?;
            c_out = c_out.add_error(&rad_ball, work)?;
        }
        Ok(Some((s_out.round_to(prec)?, c_out.round_to(prec)?)))
    }

    pub(crate) fn ln(&self, prec: usize) -> Result<BallEval> {
        if self.strictly_negative() || self.is_exact_zero() {
            return Ok(BallEval::Undefined);
        }
        if !self.strictly_positive() {
            return Ok(BallEval::Unknown);
        }
        let work = prec + 32;
        let bits = self.mid.bit_len()?;
        let bits_i32 = i32::try_from(bits).map_err(|_| Error::Resource)?;
        let k = self.exp.checked_add(bits_i32).ok_or(Error::Resource)?;
        let mut m = Self {
            mid: self.mid.try_clone()?,
            rad: Int::zero(),
            exp: -bits_i32,
        };
        const ROOTS: usize = 5;
        for _ in 0..ROOTS {
            let BallEval::Defined(r) = m.sqrt(work)? else {
                return Ok(BallEval::Unknown);
            };
            m = r;
        }
        let one = Self::from_i64(1)?;
        let num = m.sub(&one, work)?;
        let den = m.add(&one, work)?;
        let BallEval::Defined(u) = num.div(&den, work)? else {
            return Ok(BallEval::Unknown);
        };
        let u2 = u.mul(&u, work)?;
        let mut sum = u.try_clone()?;
        let mut power = u.try_clone()?;
        let max_n = (work / 10) + 12;
        for n in 1..=max_n {
            crate::work::checkpoint();
            power = power.mul(&u2, work)?;
            let BallEval::Defined(term) = power.div(&Self::from_i64((2 * n + 1) as i64)?, work)?
            else {
                return Ok(BallEval::Unknown);
            };
            sum = sum.add(&term, work)?;
            if term.mag_log2_upper()?.is_none_or(|e| e < -(work as i32)) {
                break;
            }
        }
        // Remainder <= 2 * |last power| (since |u| < 0.02 -> 1/(1-u^2) < 1.001).
        sum = sum.add_error(&power.abs()?.scale_pow2(1)?, work)?;
        let mut res = sum.scale_pow2(1 + ROOTS as i32)?;
        if k != 0 {
            let ln2 = const_ln2(work)?;
            res = res.add(&Self::from_i64(i64::from(k))?.mul(&ln2, work)?, work)?;
        }
        // Propagate input radius: |ln(mid ± rad) - ln(mid)| <= rad / (mid - rad).
        if !self.rad.is_zero() {
            let rad_ball = Self {
                mid: self.rad.try_clone()?,
                rad: Int::zero(),
                exp: self.exp,
            };
            let lo_ball = Self {
                mid: self.mid.sub(&self.rad)?,
                rad: Int::zero(),
                exp: self.exp,
            };
            let BallEval::Defined(prop) = rad_ball.div(&lo_ball, work)? else {
                return Ok(BallEval::Unknown);
            };
            res = res.add_error(&prop, work)?;
        }
        Ok(BallEval::Defined(res.round_to(prec)?))
    }

    pub(crate) fn atan(&self, prec: usize) -> Result<BallEval> {
        let work = prec + 32;
        let mid_only = Self {
            mid: self.mid.try_clone()?,
            rad: Int::zero(),
            exp: self.exp,
        };
        let one = Self::from_i64(1)?;
        let inverted = mid_only.abs()?.sub(&one, work)?.strictly_positive();
        let mut t = if inverted {
            let BallEval::Defined(inv) = one.div(&mid_only, work)? else {
                return Ok(BallEval::Unknown);
            };
            inv
        } else {
            mid_only.try_clone()?
        };
        // Half-angle reduction 6 times: atan(t) = 2 * atan(t / (1 + sqrt(1 + t^2))).
        const HALVINGS: i32 = 6;
        for _ in 0..HALVINGS {
            let t2 = t.mul(&t, work)?;
            let BallEval::Defined(root) = one.add(&t2, work)?.sqrt(work)? else {
                return Ok(BallEval::Unknown);
            };
            let BallEval::Defined(next) = t.div(&one.add(&root, work)?, work)? else {
                return Ok(BallEval::Unknown);
            };
            t = next;
        }
        let t2 = t.mul(&t, work)?;
        let mut sum = t.try_clone()?;
        let mut power = t.try_clone()?;
        let max_n = (work / 10) + 12;
        for n in 1..=max_n {
            crate::work::checkpoint();
            power = power.mul(&t2, work)?.neg()?;
            let BallEval::Defined(term) = power.div(&Self::from_i64((2 * n + 1) as i64)?, work)?
            else {
                return Ok(BallEval::Unknown);
            };
            sum = sum.add(&term, work)?;
            if term.mag_log2_upper()?.is_none_or(|e| e < -(work as i32)) {
                break;
            }
        }
        sum = sum.add_error(&power.abs()?.scale_pow2(1)?, work)?;
        let mut res = sum.scale_pow2(HALVINGS)?;
        if inverted {
            let half_pi = const_pi(work)?.scale_pow2(-1)?;
            res = if mid_only.mid.sign() >= 0 {
                half_pi.sub(&res, work)?
            } else {
                half_pi.neg()?.sub(&res, work)?
            };
        }
        // |atan'(x)| = 1/(1+x^2), so when |x| >= m > 0 on the whole ball,
        // output error <= self.rad / (1 + m^2) < self.rad * 2^(-2 * floor(log2(m))).
        if !self.rad.is_zero() {
            let mut rad_ball = Self {
                mid: self.rad.try_clone()?,
                rad: Int::zero(),
                exp: self.exp,
            };
            let lo_mag = self.mid.abs()?.sub(&self.rad)?;
            if lo_mag.sign() > 0 {
                let lo_bits = i32::try_from(lo_mag.bit_len()?).map_err(|_| Error::Arithmetic)?;
                let lo_log2 = (lo_bits - 1)
                    .checked_add(self.exp)
                    .ok_or(Error::Arithmetic)?;
                if lo_log2 >= 1 {
                    if let Some(shift) = lo_log2.checked_mul(-2) {
                        rad_ball = rad_ball.scale_pow2(shift)?;
                    }
                }
            }
            res = res.add_error(&rad_ball, work)?;
        }
        Ok(BallEval::Defined(res.round_to(prec)?))
    }

    pub(crate) fn asin(&self, prec: usize) -> Result<BallEval> {
        let one = Self::from_i64(1)?;
        let minus_one = Self::from_i64(-1)?;
        if self.sub(&one, prec)?.strictly_positive()
            || minus_one.sub(self, prec)?.strictly_positive()
        {
            return Ok(BallEval::Undefined);
        }
        if self.rad.is_zero() {
            if self.sub(&one, prec)?.is_exact_zero() {
                return Ok(BallEval::Defined(
                    const_pi(prec + 16)?.scale_pow2(-1)?.round_to(prec)?,
                ));
            }
            if self.add(&one, prec)?.is_exact_zero() {
                return Ok(BallEval::Defined(
                    const_pi(prec + 16)?.scale_pow2(-1)?.neg()?.round_to(prec)?,
                ));
            }
        }
        let work = prec + 24;
        let under = one.sub(&self.mul(self, work)?, work)?;
        let BallEval::Defined(root) = under.sqrt(work)? else {
            return Ok(BallEval::Unknown);
        };
        let BallEval::Defined(q) = self.div(&root, work)? else {
            return Ok(BallEval::Unknown);
        };
        q.atan(prec)
    }

    pub(crate) fn acos(&self, prec: usize) -> Result<BallEval> {
        let work = prec + 16;
        let BallEval::Defined(a) = self.asin(work)? else {
            let one = Self::from_i64(1)?;
            let minus_one = Self::from_i64(-1)?;
            if self.sub(&one, prec)?.strictly_positive()
                || minus_one.sub(self, prec)?.strictly_positive()
            {
                return Ok(BallEval::Undefined);
            }
            return Ok(BallEval::Unknown);
        };
        let half_pi = const_pi(work)?.scale_pow2(-1)?;
        Ok(BallEval::Defined(half_pi.sub(&a, prec)?))
    }

    fn add_error(&self, err: &Self, prec: usize) -> Result<Self> {
        if err.is_exact_zero() {
            return self.try_clone();
        }
        let err_mag = err.mid.abs()?.add(&err.rad)?;
        let err_ball = Self {
            mid: Int::zero(),
            rad: err_mag,
            exp: err.exp,
        };
        self.add(&err_ball, prec)
    }
}

fn atan_reciprocal(q: i64, prec: usize) -> Result<Ball> {
    let work = prec + 24;
    let one = Ball::from_i64(1)?;
    let q_ball = Ball::from_i64(q)?;
    let q2 = Ball::from_i64(q * q)?;
    let BallEval::Defined(mut power) = one.div(&q_ball, work)? else {
        return Err(Error::Arithmetic);
    };
    let mut sum = power.try_clone()?;
    let max_n = work + 16;
    for n in 1..=max_n {
        crate::work::checkpoint();
        let BallEval::Defined(next_pow) = power.neg()?.div(&q2, work)? else {
            return Err(Error::Arithmetic);
        };
        power = next_pow;
        let BallEval::Defined(term) = power.div(&Ball::from_i64((2 * n + 1) as i64)?, work)? else {
            return Err(Error::Arithmetic);
        };
        sum = sum.add(&term, work)?;
        if term.mag_log2_upper()?.is_none_or(|e| e < -(work as i32)) {
            break;
        }
    }
    sum = sum.add_error(&power.abs()?.scale_pow2(1)?, work)?;
    sum.round_to(prec)
}

fn cached_pi() -> &'static Ball {
    static PI: OnceLock<Ball> = OnceLock::new();
    PI.get_or_init(|| {
        let a = atan_reciprocal(5, CONST_PREC)
            .expect("pi constant")
            .scale_pow2(4)
            .expect("pi scale");
        let b = atan_reciprocal(239, CONST_PREC)
            .expect("pi constant")
            .scale_pow2(2)
            .expect("pi scale");
        a.sub(&b, CONST_PREC).expect("pi sub")
    })
}

fn cached_ln2() -> &'static Ball {
    static LN2: OnceLock<Ball> = OnceLock::new();
    LN2.get_or_init(|| {
        // ln(2) = 2 * sum_{n>=0} (1/3)^(2n+1) / (2n+1).
        let work = CONST_PREC + 24;
        let one = Ball::from_i64(1).expect("one");
        let three = Ball::from_i64(3).expect("three");
        let nine = Ball::from_i64(9).expect("nine");
        let BallEval::Defined(mut power) = one.div(&three, work).expect("1/3") else {
            unreachable!("1/3 defined");
        };
        let mut sum = power.try_clone().expect("clone");
        for n in 1..=(work + 16) {
            let BallEval::Defined(next_pow) = power.div(&nine, work).expect("div 9") else {
                unreachable!("div 9 defined");
            };
            power = next_pow;
            let BallEval::Defined(term) = power
                .div(&Ball::from_i64((2 * n + 1) as i64).expect("den"), work)
                .expect("term")
            else {
                unreachable!("term defined");
            };
            sum = sum.add(&term, work).expect("add");
            if term
                .mag_log2_upper()
                .expect("log2")
                .is_none_or(|e| e < -(work as i32))
            {
                break;
            }
        }
        sum = sum
            .add_error(&power.abs().expect("abs").scale_pow2(1).expect("x2"), work)
            .expect("err");
        sum.scale_pow2(1)
            .expect("x2")
            .round_to(CONST_PREC)
            .expect("round")
    })
}

fn cached_e() -> &'static Ball {
    static E: OnceLock<Ball> = OnceLock::new();
    E.get_or_init(|| {
        let work = CONST_PREC + 24;
        let mut sum = Ball::from_i64(1).expect("1");
        let mut term = Ball::from_i64(1).expect("1");
        for n in 1..=200 {
            let BallEval::Defined(next) =
                term.div(&Ball::from_i64(n).expect("n"), work).expect("div")
            else {
                unreachable!("div defined");
            };
            term = next;
            sum = sum.add(&term, work).expect("add");
            if term
                .mag_log2_upper()
                .expect("log2")
                .is_none_or(|e| e < -(work as i32))
            {
                break;
            }
        }
        sum = sum
            .add_error(&term.abs().expect("abs").scale_pow2(1).expect("x2"), work)
            .expect("err");
        sum.round_to(CONST_PREC).expect("round")
    })
}

fn cached_phi() -> &'static Ball {
    static PHI: OnceLock<Ball> = OnceLock::new();
    PHI.get_or_init(|| {
        let work = CONST_PREC + 16;
        let five = Ball::from_i64(5).expect("5");
        let BallEval::Defined(root5) = five.sqrt(work).expect("sqrt5") else {
            unreachable!("sqrt(5) defined");
        };
        Ball::from_i64(1)
            .expect("1")
            .add(&root5, work)
            .expect("1+sqrt5")
            .scale_pow2(-1)
            .expect("/2")
            .round_to(CONST_PREC)
            .expect("round")
    })
}

fn const_pi(prec: usize) -> Result<Ball> {
    cached_pi().round_to(prec.min(CONST_PREC))
}

fn const_ln2(prec: usize) -> Result<Ball> {
    cached_ln2().round_to(prec.min(CONST_PREC))
}

fn const_e(prec: usize) -> Result<Ball> {
    cached_e().round_to(prec.min(CONST_PREC))
}

fn const_phi(prec: usize) -> Result<Ball> {
    cached_phi().round_to(prec.min(CONST_PREC))
}

fn const_ball(constant: Constant, prec: usize) -> Result<Ball> {
    match constant {
        Constant::Pi => const_pi(prec),
        Constant::Tau => const_pi(prec + 4)?.scale_pow2(1)?.round_to(prec),
        Constant::E => const_e(prec),
        Constant::Phi => const_phi(prec),
    }
}

fn angle_to_rad(value: &Ball, angle: Angle, prec: usize) -> Result<BallEval> {
    match angle {
        Angle::Radians => Ok(BallEval::Defined(value.try_clone()?)),
        Angle::Degrees => {
            let work = prec + 16;
            let pi = const_pi(work)?;
            let BallEval::Defined(scale) = pi.div(&Ball::from_i64(180)?, work)? else {
                return Ok(BallEval::Unknown);
            };
            Ok(BallEval::Defined(value.mul(&scale, prec)?))
        }
    }
}

fn rad_to_angle(value: &Ball, angle: Angle, prec: usize) -> Result<BallEval> {
    match angle {
        Angle::Radians => Ok(BallEval::Defined(value.try_clone()?)),
        Angle::Degrees => {
            let work = prec + 16;
            let pi = const_pi(work)?;
            let BallEval::Defined(scale) = Ball::from_i64(180)?.div(&pi, work)? else {
                return Ok(BallEval::Unknown);
            };
            Ok(BallEval::Defined(value.mul(&scale, prec)?))
        }
    }
}

pub(crate) fn evaluate_real(
    expr: &Expr,
    x: &Ball,
    y: &Ball,
    angle: Angle,
    prec: usize,
) -> Result<BallEval> {
    crate::work::grow(|| {
        crate::work::checkpoint();
        match expr {
            Expr::Number(value) => {
                if value.is_nan() {
                    Ok(BallEval::Undefined)
                } else if value.is_finite() {
                    Ok(BallEval::Defined(Ball::from_decimal_or_f64(*value, prec)?))
                } else {
                    Ok(BallEval::Unknown)
                }
            }
            Expr::Decimal { digits, exp10, .. } => {
                match Ball::from_decimal_digits(digits, *exp10, prec) {
                    Ok(ball) => Ok(BallEval::Defined(ball)),
                    Err(_) => Ok(BallEval::Unknown),
                }
            }
            Expr::Constant(constant) => Ok(BallEval::Defined(const_ball(*constant, prec)?)),
            Expr::Variable(Var::X) => Ok(BallEval::Defined(x.try_clone()?)),
            Expr::Variable(Var::Y) => Ok(BallEval::Defined(y.try_clone()?)),
            Expr::AngleUnit => match angle {
                Angle::Radians => Ok(BallEval::Defined(Ball::from_i64(1)?)),
                Angle::Degrees => const_pi(prec + 16)?.div(&Ball::from_i64(180)?, prec),
            },
            Expr::Imaginary | Expr::Index(_) | Expr::Series { .. } | Expr::Flow(_) => {
                Ok(BallEval::Unknown)
            }
            Expr::Negate(inner) => match evaluate_real(inner, x, y, angle, prec)? {
                BallEval::Defined(v) => Ok(BallEval::Defined(v.neg()?)),
                other => Ok(other),
            },
            Expr::Factorial(_) => Ok(BallEval::Unknown),
            Expr::Binary { op, left, right } => {
                let l = evaluate_real(left, x, y, angle, prec)?;
                let r = evaluate_real(right, x, y, angle, prec)?;
                if matches!(op, BinaryOp::Power | BinaryOp::OddRootPower { .. }) {
                    if matches!(&r, BallEval::Defined(b) if b.is_exact_zero()) {
                        return Ok(BallEval::Defined(Ball::from_i64(1)?));
                    }
                    if matches!(&l, BallEval::Defined(a) if a.exact_i64().ok().flatten() == Some(1))
                    {
                        return Ok(BallEval::Defined(Ball::from_i64(1)?));
                    }
                }
                match (l, r) {
                    (BallEval::Undefined, _) | (_, BallEval::Undefined) => Ok(BallEval::Undefined),
                    (BallEval::Defined(a), BallEval::Defined(b)) => match *op {
                        BinaryOp::Add => Ok(BallEval::Defined(a.add(&b, prec)?)),
                        BinaryOp::Subtract => Ok(BallEval::Defined(a.sub(&b, prec)?)),
                        BinaryOp::Multiply => Ok(BallEval::Defined(a.mul(&b, prec)?)),
                        BinaryOp::Divide => a.div(&b, prec),
                        BinaryOp::Power => eval_pow(&a, &b, None, prec),
                        BinaryOp::OddRootPower { odd_numerator } => {
                            eval_pow(&a, &b, Some(odd_numerator), prec)
                        }
                        BinaryOp::Remainder => {
                            if b.is_exact_zero() {
                                Ok(BallEval::Undefined)
                            } else {
                                Ok(BallEval::Unknown)
                            }
                        }
                    },
                    _ => Ok(BallEval::Unknown),
                }
            }
            Expr::Call {
                function,
                arguments,
            } => evaluate_real_call(*function, arguments, x, y, angle, prec),
        }
    })
}

fn eval_pow(a: &Ball, b: &Ball, odd_root: Option<bool>, prec: usize) -> Result<BallEval> {
    if let Some(k) = b.exact_i64()? {
        if k.abs() <= 256 {
            return a.powi(k as i32, prec);
        }
    }
    if a.is_exact_zero() {
        if b.is_exact_zero() {
            return Ok(BallEval::Defined(Ball::from_i64(1)?));
        }
        if b.strictly_positive() {
            return Ok(BallEval::Defined(Ball::zero()));
        }
        if b.strictly_negative() {
            return Ok(BallEval::Undefined);
        }
        return Ok(BallEval::Unknown);
    }
    if a.strictly_positive() {
        let work = prec + 24;
        let BallEval::Defined(ln_a) = a.ln(work)? else {
            return Ok(BallEval::Unknown);
        };
        let prod = b.mul(&ln_a, work)?;
        return prod.exp(prec);
    }
    if a.strictly_negative() {
        if let Some(odd_numerator) = odd_root {
            let BallEval::Defined(mag) = eval_pow(&a.neg()?, b, None, prec)? else {
                return Ok(BallEval::Unknown);
            };
            return Ok(BallEval::Defined(if odd_numerator {
                mag.neg()?
            } else {
                mag
            }));
        }
        return Ok(BallEval::Unknown);
    }
    Ok(BallEval::Unknown)
}

fn evaluate_real_call(
    function: Function,
    arguments: &[Expr],
    x: &Ball,
    y: &Ball,
    angle: Angle,
    prec: usize,
) -> Result<BallEval> {
    let non_strict_min_max = matches!(function, Function::Min | Function::Max);
    let mut vals = Vec::with_capacity(arguments.len());
    let mut any_unknown = false;
    for arg in arguments {
        match evaluate_real(arg, x, y, angle, prec)? {
            BallEval::Undefined => {
                // BallEval::Undefined conflates NaN (ignored by f64::min/max) with +/-inf, so stay
                // Unknown.
                if non_strict_min_max {
                    return Ok(BallEval::Unknown);
                }
                return Ok(BallEval::Undefined);
            }
            BallEval::Unknown => any_unknown = true,
            BallEval::Defined(v) => vals.push(v),
        }
    }
    if any_unknown {
        return Ok(BallEval::Unknown);
    }
    match (function, vals.as_slice()) {
        (Function::Sin, [a]) => {
            let BallEval::Defined(r) = angle_to_rad(a, angle, prec + 16)? else {
                return Ok(BallEval::Unknown);
            };
            Ok(match r.sin_cos(prec)? {
                Some((s, _)) => BallEval::Defined(s),
                None => BallEval::Unknown,
            })
        }
        (Function::Cos, [a]) => {
            let BallEval::Defined(r) = angle_to_rad(a, angle, prec + 16)? else {
                return Ok(BallEval::Unknown);
            };
            Ok(match r.sin_cos(prec)? {
                Some((_, c)) => BallEval::Defined(c),
                None => BallEval::Unknown,
            })
        }
        (Function::Tan, [a]) => {
            let work = prec + 16;
            let BallEval::Defined(r) = angle_to_rad(a, angle, work)? else {
                return Ok(BallEval::Unknown);
            };
            let Some((s, c)) = r.sin_cos(work)? else {
                return Ok(BallEval::Unknown);
            };
            s.div(&c, prec)
        }
        (Function::Asin, [a]) => match a.asin(prec + 16)? {
            BallEval::Defined(r) => rad_to_angle(&r, angle, prec),
            other => Ok(other),
        },
        (Function::Acos, [a]) => match a.acos(prec + 16)? {
            BallEval::Defined(r) => rad_to_angle(&r, angle, prec),
            other => Ok(other),
        },
        (Function::Atan, [a]) => match a.atan(prec + 16)? {
            BallEval::Defined(r) => rad_to_angle(&r, angle, prec),
            other => Ok(other),
        },
        (Function::Sinh, [a]) => {
            let work = prec + 24;
            let BallEval::Defined(ep) = a.exp(work)? else {
                return Ok(BallEval::Unknown);
            };
            let BallEval::Defined(em) = a.neg()?.exp(work)? else {
                return Ok(BallEval::Unknown);
            };
            Ok(BallEval::Defined(
                ep.sub(&em, work)?.scale_pow2(-1)?.round_to(prec)?,
            ))
        }
        (Function::Cosh, [a]) => {
            let work = prec + 24;
            let BallEval::Defined(ep) = a.exp(work)? else {
                return Ok(BallEval::Unknown);
            };
            let BallEval::Defined(em) = a.neg()?.exp(work)? else {
                return Ok(BallEval::Unknown);
            };
            Ok(BallEval::Defined(
                ep.add(&em, work)?.scale_pow2(-1)?.round_to(prec)?,
            ))
        }
        (Function::Tanh, [a]) => {
            let work = prec + 24;
            let BallEval::Defined(ep) = a.exp(work)? else {
                return Ok(BallEval::Unknown);
            };
            let BallEval::Defined(em) = a.neg()?.exp(work)? else {
                return Ok(BallEval::Unknown);
            };
            ep.sub(&em, work)?.div(&ep.add(&em, work)?, prec)
        }
        (Function::Exp, [a]) => a.exp(prec),
        (Function::Ln, [a]) => a.ln(prec),
        (Function::Log, [a]) => {
            let work = prec + 16;
            let BallEval::Defined(ln_a) = a.ln(work)? else {
                return Ok(if a.strictly_negative() || a.is_exact_zero() {
                    BallEval::Undefined
                } else {
                    BallEval::Unknown
                });
            };
            let BallEval::Defined(ln_10) = Ball::from_i64(10)?.ln(work)? else {
                return Ok(BallEval::Unknown);
            };
            ln_a.div(&ln_10, prec)
        }
        (Function::Log, [base, a]) => {
            let work = prec + 16;
            if base.strictly_negative()
                || base.is_exact_zero()
                || a.strictly_negative()
                || a.is_exact_zero()
            {
                return Ok(BallEval::Undefined);
            }
            let BallEval::Defined(ln_a) = a.ln(work)? else {
                return Ok(BallEval::Unknown);
            };
            let BallEval::Defined(ln_b) = base.ln(work)? else {
                return Ok(BallEval::Unknown);
            };
            ln_a.div(&ln_b, prec)
        }
        (Function::Log2, [a]) => {
            let work = prec + 16;
            let BallEval::Defined(ln_a) = a.ln(work)? else {
                return Ok(if a.strictly_negative() || a.is_exact_zero() {
                    BallEval::Undefined
                } else {
                    BallEval::Unknown
                });
            };
            ln_a.div(&const_ln2(work)?, prec)
        }
        (Function::Sqrt, [a]) => a.sqrt(prec),
        (Function::Cbrt, [a]) => {
            if a.is_exact_zero() {
                return Ok(BallEval::Defined(Ball::zero()));
            }
            let work = prec + 24;
            let BallEval::Defined(third) = Ball::from_i64(1)?.div(&Ball::from_i64(3)?, work)?
            else {
                return Ok(BallEval::Unknown);
            };
            eval_pow(a, &third, Some(true), prec)
        }
        (Function::Abs, [a]) => Ok(BallEval::Defined(a.abs()?)),
        (Function::Re | Function::Conj, [a]) => Ok(BallEval::Defined(a.try_clone()?)),
        (Function::Im, [_]) => Ok(BallEval::Defined(Ball::zero())),
        (Function::Sign, [a]) => {
            if a.strictly_positive() {
                Ok(BallEval::Defined(Ball::from_i64(1)?))
            } else if a.strictly_negative() {
                Ok(BallEval::Defined(Ball::from_i64(-1)?))
            } else if a.is_exact_zero() {
                Ok(BallEval::Defined(Ball::zero()))
            } else {
                Ok(BallEval::Unknown)
            }
        }
        (Function::Arg, [a]) => {
            if a.strictly_positive() {
                Ok(BallEval::Defined(Ball::zero()))
            } else if a.strictly_negative() {
                match angle {
                    Angle::Radians => Ok(BallEval::Defined(const_pi(prec + 16)?.round_to(prec)?)),
                    Angle::Degrees => Ok(BallEval::Defined(Ball::from_i64(180)?)),
                }
            } else if a.is_exact_zero() {
                Ok(BallEval::Undefined)
            } else {
                Ok(BallEval::Unknown)
            }
        }
        (Function::Hypot, [a, b]) => {
            let work = prec + 16;
            let sum = a.mul(a, work)?.add(&b.mul(b, work)?, work)?;
            sum.sqrt(prec)
        }
        (Function::Min, [first, rest @ ..]) => {
            let mut best = first.try_clone()?;
            for item in rest {
                let Some(next) = ball_min_max(&best, item, false, prec)? else {
                    return Ok(BallEval::Unknown);
                };
                best = next;
            }
            Ok(BallEval::Defined(best))
        }
        (Function::Max, [first, rest @ ..]) => {
            let mut best = first.try_clone()?;
            for item in rest {
                let Some(next) = ball_min_max(&best, item, true, prec)? else {
                    return Ok(BallEval::Unknown);
                };
                best = next;
            }
            Ok(BallEval::Defined(best))
        }
        _ => Ok(BallEval::Unknown),
    }
}

/// Sound enclosing ball for `min(a, b)` (`is_max == false`) or `max(a, b)` (`is_max == true`),
/// handling exact ties (`a == b`) and overlapping intervals without false `Unknown`.
fn ball_min_max(a: &Ball, b: &Ball, is_max: bool, prec: usize) -> Result<Option<Ball>> {
    let diff = b.sub(a, prec)?;
    if diff.is_exact_zero() {
        return Ok(Some(a.try_clone()?));
    }
    if is_max {
        if diff.strictly_positive() {
            return Ok(Some(b.try_clone()?));
        }
        if diff.strictly_negative() {
            return Ok(Some(a.try_clone()?));
        }
    } else {
        if diff.strictly_negative() {
            return Ok(Some(b.try_clone()?));
        }
        if diff.strictly_positive() {
            return Ok(Some(a.try_clone()?));
        }
    }
    // Balls overlap: enclose `[op(a_lo, b_lo), op(a_hi, b_hi)]`.
    let target_exp = a.exp.min(b.exp);
    let shift_a = i64::from(a.exp) - i64::from(target_exp);
    let shift_b = i64::from(b.exp) - i64::from(target_exp);
    let max_shift = i64::try_from(prec + MAX_ALIGN_EXTRA).unwrap_or(i64::MAX);
    if shift_a > max_shift || shift_b > max_shift {
        return Ok(None);
    }
    let sa = usize::try_from(shift_a).map_err(|_| Error::Resource)?;
    let sb = usize::try_from(shift_b).map_err(|_| Error::Resource)?;
    let am = a.mid.shl(sa)?;
    let ar = a.rad.shl(sa)?;
    let bm = b.mid.shl(sb)?;
    let br = b.rad.shl(sb)?;
    let (a_lo, a_hi) = (am.sub(&ar)?, am.add(&ar)?);
    let (b_lo, b_hi) = (bm.sub(&br)?, bm.add(&br)?);
    let (lo, hi) = if is_max {
        (
            if a_lo.cmp(&b_lo) == Ordering::Greater {
                a_lo
            } else {
                b_lo
            },
            if a_hi.cmp(&b_hi) == Ordering::Greater {
                a_hi
            } else {
                b_hi
            },
        )
    } else {
        (
            if a_lo.cmp(&b_lo) == Ordering::Less {
                a_lo
            } else {
                b_lo
            },
            if a_hi.cmp(&b_hi) == Ordering::Less {
                a_hi
            } else {
                b_hi
            },
        )
    };
    let mid = lo.add(&hi)?.shr(1)?;
    let rad = hi.sub(&lo)?.add(&int_one()?)?.shr(1)?;
    Ok(Some(
        Ball {
            mid,
            rad,
            exp: target_exp,
        }
        .round_to(prec)?,
    ))
}

impl ComplexBall {
    pub(crate) fn real(re: Ball) -> Self {
        Self {
            re,
            im: Ball::zero(),
        }
    }

    pub(crate) fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            re: self.re.try_clone()?,
            im: self.im.try_clone()?,
        })
    }

    pub(crate) fn contains_zero(&self) -> bool {
        self.re.contains_zero() && self.im.contains_zero()
    }

    pub(crate) fn add(&self, other: &Self, prec: usize) -> Result<Self> {
        Ok(Self {
            re: self.re.add(&other.re, prec)?,
            im: self.im.add(&other.im, prec)?,
        })
    }

    pub(crate) fn sub(&self, other: &Self, prec: usize) -> Result<Self> {
        Ok(Self {
            re: self.re.sub(&other.re, prec)?,
            im: self.im.sub(&other.im, prec)?,
        })
    }

    pub(crate) fn neg(&self) -> Result<Self> {
        Ok(Self {
            re: self.re.neg()?,
            im: self.im.neg()?,
        })
    }

    pub(crate) fn mul(&self, other: &Self, prec: usize) -> Result<Self> {
        let work = prec + 16;
        let re = self
            .re
            .mul(&other.re, work)?
            .sub(&self.im.mul(&other.im, work)?, prec)?;
        let im = self
            .re
            .mul(&other.im, work)?
            .add(&self.im.mul(&other.re, work)?, prec)?;
        Ok(Self { re, im })
    }

    pub(crate) fn div(&self, other: &Self, prec: usize) -> Result<ComplexBallEval> {
        let work = prec + 16;
        let den = other
            .re
            .mul(&other.re, work)?
            .add(&other.im.mul(&other.im, work)?, work)?;
        if den.is_exact_zero() {
            return Ok(ComplexBallEval::Undefined);
        }
        if den.contains_zero() {
            return Ok(ComplexBallEval::Unknown);
        }
        let num_re = self
            .re
            .mul(&other.re, work)?
            .add(&self.im.mul(&other.im, work)?, work)?;
        let num_im = self
            .im
            .mul(&other.re, work)?
            .sub(&self.re.mul(&other.im, work)?, work)?;
        let (BallEval::Defined(re), BallEval::Defined(im)) =
            (num_re.div(&den, prec)?, num_im.div(&den, prec)?)
        else {
            return Ok(ComplexBallEval::Unknown);
        };
        Ok(ComplexBallEval::Defined(Self { re, im }))
    }

    pub(crate) fn exp(&self, prec: usize) -> Result<ComplexBallEval> {
        let work = prec + 16;
        let BallEval::Defined(r) = self.re.exp(work)? else {
            return Ok(ComplexBallEval::Unknown);
        };
        let Some((s, c)) = self.im.sin_cos(work)? else {
            return Ok(ComplexBallEval::Unknown);
        };
        Ok(ComplexBallEval::Defined(Self {
            re: r.mul(&c, prec)?,
            im: r.mul(&s, prec)?,
        }))
    }

    pub(crate) fn sin_cos(&self, prec: usize) -> Result<Option<(Self, Self)>> {
        let work = prec + 24;
        let Some((sa, ca)) = self.re.sin_cos(work)? else {
            return Ok(None);
        };
        let BallEval::Defined(ep) = self.im.exp(work)? else {
            return Ok(None);
        };
        let BallEval::Defined(em) = self.im.neg()?.exp(work)? else {
            return Ok(None);
        };
        let ch = ep.add(&em, work)?.scale_pow2(-1)?;
        let sh = ep.sub(&em, work)?.scale_pow2(-1)?;
        let sin = Self {
            re: sa.mul(&ch, prec)?,
            im: ca.mul(&sh, prec)?,
        };
        let cos = Self {
            re: ca.mul(&ch, prec)?,
            im: sa.mul(&sh, prec)?.neg()?,
        };
        Ok(Some((sin, cos)))
    }
}

pub(crate) fn evaluate_complex(
    expr: &Expr,
    x: &Ball,
    y: &Ball,
    angle: Angle,
    prec: usize,
) -> Result<ComplexBallEval> {
    crate::work::grow(|| {
        crate::work::checkpoint();
        match expr {
            Expr::Number(value) => {
                if value.is_nan() {
                    Ok(ComplexBallEval::Undefined)
                } else if value.is_finite() {
                    Ok(ComplexBallEval::Defined(ComplexBall::real(
                        Ball::from_decimal_or_f64(*value, prec)?,
                    )))
                } else {
                    Ok(ComplexBallEval::Unknown)
                }
            }
            Expr::Decimal { digits, exp10, .. } => {
                match Ball::from_decimal_digits(digits, *exp10, prec) {
                    Ok(ball) => Ok(ComplexBallEval::Defined(ComplexBall::real(ball))),
                    Err(_) => Ok(ComplexBallEval::Unknown),
                }
            }
            Expr::Constant(constant) => Ok(ComplexBallEval::Defined(ComplexBall::real(
                const_ball(*constant, prec)?,
            ))),
            Expr::Variable(Var::X) => {
                Ok(ComplexBallEval::Defined(ComplexBall::real(x.try_clone()?)))
            }
            Expr::Variable(Var::Y) => {
                Ok(ComplexBallEval::Defined(ComplexBall::real(y.try_clone()?)))
            }
            Expr::Imaginary => Ok(ComplexBallEval::Defined(ComplexBall {
                re: Ball::zero(),
                im: Ball::from_i64(1)?,
            })),
            Expr::AngleUnit => match angle {
                Angle::Radians => Ok(ComplexBallEval::Defined(ComplexBall::real(Ball::from_i64(
                    1,
                )?))),
                Angle::Degrees => match const_pi(prec + 16)?.div(&Ball::from_i64(180)?, prec)? {
                    BallEval::Defined(v) => Ok(ComplexBallEval::Defined(ComplexBall::real(v))),
                    _ => Ok(ComplexBallEval::Unknown),
                },
            },
            Expr::Negate(inner) => match evaluate_complex(inner, x, y, angle, prec)? {
                ComplexBallEval::Defined(v) => Ok(ComplexBallEval::Defined(v.neg()?)),
                other => Ok(other),
            },
            Expr::Binary { op, left, right } => {
                let l = evaluate_complex(left, x, y, angle, prec)?;
                let r = evaluate_complex(right, x, y, angle, prec)?;
                match (l, r) {
                    (ComplexBallEval::Undefined, _) | (_, ComplexBallEval::Undefined) => {
                        Ok(ComplexBallEval::Undefined)
                    }
                    (ComplexBallEval::Defined(a), ComplexBallEval::Defined(b)) => match *op {
                        BinaryOp::Add => Ok(ComplexBallEval::Defined(a.add(&b, prec)?)),
                        BinaryOp::Subtract => Ok(ComplexBallEval::Defined(a.sub(&b, prec)?)),
                        BinaryOp::Multiply => Ok(ComplexBallEval::Defined(a.mul(&b, prec)?)),
                        BinaryOp::Divide => a.div(&b, prec),
                        BinaryOp::Power => {
                            if matches!(left.as_ref(), Expr::Constant(Constant::E)) {
                                b.exp(prec)
                            } else if b.im.is_exact_zero() {
                                if let Some(k) = b.re.exact_i64()? {
                                    if k.abs() <= 64 {
                                        return complex_powi(&a, k as i32, prec);
                                    }
                                }
                                Ok(ComplexBallEval::Unknown)
                            } else {
                                Ok(ComplexBallEval::Unknown)
                            }
                        }
                        _ => Ok(ComplexBallEval::Unknown),
                    },
                    _ => Ok(ComplexBallEval::Unknown),
                }
            }
            Expr::Call {
                function,
                arguments,
            } => evaluate_complex_call(*function, arguments, x, y, angle, prec),
            _ => Ok(ComplexBallEval::Unknown),
        }
    })
}

fn complex_powi(base: &ComplexBall, exp: i32, prec: usize) -> Result<ComplexBallEval> {
    if exp == 0 {
        return Ok(ComplexBallEval::Defined(ComplexBall::real(Ball::from_i64(
            1,
        )?)));
    }
    if exp < 0 {
        let Some(pos) = exp.checked_neg() else {
            return Ok(ComplexBallEval::Unknown);
        };
        let ComplexBallEval::Defined(p) = complex_powi(base, pos, prec + 16)? else {
            return Ok(ComplexBallEval::Unknown);
        };
        return ComplexBall::real(Ball::from_i64(1)?).div(&p, prec);
    }
    let work = prec + 16;
    let mut acc = ComplexBall::real(Ball::from_i64(1)?);
    let mut factor = base.try_clone()?;
    let mut rem = exp as u32;
    while rem > 0 {
        crate::work::checkpoint();
        if rem & 1 == 1 {
            acc = acc.mul(&factor, work)?;
        }
        rem >>= 1;
        if rem > 0 {
            factor = factor.mul(&factor, work)?;
        }
    }
    Ok(ComplexBallEval::Defined(ComplexBall {
        re: acc.re.round_to(prec)?,
        im: acc.im.round_to(prec)?,
    }))
}

fn evaluate_complex_call(
    function: Function,
    arguments: &[Expr],
    x: &Ball,
    y: &Ball,
    angle: Angle,
    prec: usize,
) -> Result<ComplexBallEval> {
    let mut vals = Vec::with_capacity(arguments.len());
    let mut any_unknown = false;
    for arg in arguments {
        match evaluate_complex(arg, x, y, angle, prec)? {
            ComplexBallEval::Undefined => return Ok(ComplexBallEval::Undefined),
            ComplexBallEval::Unknown => any_unknown = true,
            ComplexBallEval::Defined(v) => vals.push(v),
        }
    }
    if any_unknown {
        return Ok(ComplexBallEval::Unknown);
    }
    match (function, vals.as_slice()) {
        (Function::Exp, [a]) => a.exp(prec),
        (Function::Sin, [a]) => {
            let arg = complex_angle_to_rad(a, angle, prec + 16)?;
            let Some(arg) = arg else {
                return Ok(ComplexBallEval::Unknown);
            };
            Ok(match arg.sin_cos(prec)? {
                Some((s, _)) => ComplexBallEval::Defined(s),
                None => ComplexBallEval::Unknown,
            })
        }
        (Function::Cos, [a]) => {
            let arg = complex_angle_to_rad(a, angle, prec + 16)?;
            let Some(arg) = arg else {
                return Ok(ComplexBallEval::Unknown);
            };
            Ok(match arg.sin_cos(prec)? {
                Some((_, c)) => ComplexBallEval::Defined(c),
                None => ComplexBallEval::Unknown,
            })
        }
        (Function::Tan, [a]) => {
            let work = prec + 16;
            let Some(arg) = complex_angle_to_rad(a, angle, work)? else {
                return Ok(ComplexBallEval::Unknown);
            };
            let Some((s, c)) = arg.sin_cos(work)? else {
                return Ok(ComplexBallEval::Unknown);
            };
            s.div(&c, prec)
        }
        (Function::Sinh, [a]) => {
            let work = prec + 16;
            let ComplexBallEval::Defined(ep) = a.exp(work)? else {
                return Ok(ComplexBallEval::Unknown);
            };
            let ComplexBallEval::Defined(em) = a.neg()?.exp(work)? else {
                return Ok(ComplexBallEval::Unknown);
            };
            let diff = ep.sub(&em, work)?;
            Ok(ComplexBallEval::Defined(ComplexBall {
                re: diff.re.scale_pow2(-1)?.round_to(prec)?,
                im: diff.im.scale_pow2(-1)?.round_to(prec)?,
            }))
        }
        (Function::Cosh, [a]) => {
            let work = prec + 16;
            let ComplexBallEval::Defined(ep) = a.exp(work)? else {
                return Ok(ComplexBallEval::Unknown);
            };
            let ComplexBallEval::Defined(em) = a.neg()?.exp(work)? else {
                return Ok(ComplexBallEval::Unknown);
            };
            let sum = ep.add(&em, work)?;
            Ok(ComplexBallEval::Defined(ComplexBall {
                re: sum.re.scale_pow2(-1)?.round_to(prec)?,
                im: sum.im.scale_pow2(-1)?.round_to(prec)?,
            }))
        }
        (Function::Tanh, [a]) => {
            let work = prec + 16;
            let ComplexBallEval::Defined(ep) = a.exp(work)? else {
                return Ok(ComplexBallEval::Unknown);
            };
            let ComplexBallEval::Defined(em) = a.neg()?.exp(work)? else {
                return Ok(ComplexBallEval::Unknown);
            };
            ep.sub(&em, work)?.div(&ep.add(&em, work)?, prec)
        }
        (Function::Re, [a]) => Ok(ComplexBallEval::Defined(ComplexBall::real(
            a.re.try_clone()?,
        ))),
        (Function::Im, [a]) => Ok(ComplexBallEval::Defined(ComplexBall::real(
            a.im.try_clone()?,
        ))),
        (Function::Conj, [a]) => Ok(ComplexBallEval::Defined(ComplexBall {
            re: a.re.try_clone()?,
            im: a.im.neg()?,
        })),
        _ => Ok(ComplexBallEval::Unknown),
    }
}

fn complex_angle_to_rad(a: &ComplexBall, angle: Angle, prec: usize) -> Result<Option<ComplexBall>> {
    match angle {
        Angle::Radians => Ok(Some(a.try_clone()?)),
        Angle::Degrees => {
            let (BallEval::Defined(re), BallEval::Defined(im)) = (
                angle_to_rad(&a.re, angle, prec)?,
                angle_to_rad(&a.im, angle, prec)?,
            ) else {
                return Ok(None);
            };
            Ok(Some(ComplexBall { re, im }))
        }
    }
}

fn is_tight_zero(diff: &Ball, left: &Ball, right: &Ball, prec: usize) -> Result<bool> {
    if !diff.contains_zero() {
        return Ok(false);
    }
    let Some(rad_log2) = diff.rad_log2_upper()? else {
        return Ok(true);
    };
    let scale_log2 = left
        .mag_log2_upper()?
        .unwrap_or(0)
        .max(right.mag_log2_upper()?.unwrap_or(0))
        .max(0);
    // Require residual radius <= 2^(-(prec - 64)) * scale (e.g. <= 2^-192 at 256-bit).
    let required = scale_log2.saturating_sub((prec as i32).saturating_sub(64));
    Ok(rad_log2 <= required)
}

/// Compare a 1-variable real equation at one point `at` via 128-bit, 256-bit,
/// and 512-bit ball escalation, returning `AgreesTight` only when the 512-bit
/// residual is tightly enclosed around zero.
pub(crate) fn compare_point_real(
    left: &Expr,
    right: Option<&Expr>,
    var: Var,
    at: f64,
    angle: Angle,
) -> BallComparison {
    let Ok(xb) = Ball::from_f64(if var == Var::X { at } else { 0.0 }) else {
        return BallComparison::Inconclusive;
    };
    let Ok(yb) = Ball::from_f64(if var == Var::Y { at } else { 0.0 }) else {
        return BallComparison::Inconclusive;
    };
    let zero = Expr::Number(0.0);
    let rhs = right.unwrap_or(&zero);
    for prec in [PREC_FAST, PREC_HIGH, PREC_EXTRA] {
        let Ok(l) = evaluate_real(left, &xb, &yb, angle, prec) else {
            return BallComparison::Inconclusive;
        };
        let Ok(r) = evaluate_real(rhs, &xb, &yb, angle, prec) else {
            return BallComparison::Inconclusive;
        };
        match (l, r) {
            (BallEval::Undefined, _) | (_, BallEval::Undefined) => {
                return BallComparison::Undefined;
            }
            (BallEval::Defined(a), BallEval::Defined(b)) => {
                let Ok(diff) = a.sub(&b, prec) else {
                    return BallComparison::Inconclusive;
                };
                if !diff.contains_zero() {
                    return BallComparison::Disjoint;
                }
                if prec == PREC_EXTRA {
                    if let Ok(true) = is_tight_zero(&diff, &a, &b, prec) {
                        return BallComparison::AgreesTight;
                    }
                }
            }
            _ => return BallComparison::Inconclusive,
        }
    }
    BallComparison::Inconclusive
}

pub(crate) fn compare_constant_real(left: &Expr, right: &Expr, angle: Angle) -> BallComparison {
    let zero = Ball::zero();
    for prec in [PREC_FAST, PREC_HIGH, PREC_EXTRA] {
        let Ok(l) = evaluate_real(left, &zero, &zero, angle, prec) else {
            return BallComparison::Inconclusive;
        };
        let Ok(r) = evaluate_real(right, &zero, &zero, angle, prec) else {
            return BallComparison::Inconclusive;
        };
        match (l, r) {
            (BallEval::Undefined, _) | (_, BallEval::Undefined) => {
                return BallComparison::Undefined;
            }
            (BallEval::Defined(a), BallEval::Defined(b)) => {
                let Ok(diff) = a.sub(&b, prec) else {
                    return BallComparison::Inconclusive;
                };
                if !diff.contains_zero() {
                    return BallComparison::Disjoint;
                }
                if prec == PREC_EXTRA {
                    if let Ok(true) = is_tight_zero(&diff, &a, &b, prec) {
                        return BallComparison::AgreesTight;
                    }
                }
            }
            _ => return BallComparison::Inconclusive,
        }
    }
    BallComparison::Inconclusive
}

pub(crate) fn compare_constant_complex(left: &Expr, right: &Expr, angle: Angle) -> BallComparison {
    let zero = Ball::zero();
    for prec in [PREC_FAST, PREC_HIGH, PREC_EXTRA] {
        let Ok(l) = evaluate_complex(left, &zero, &zero, angle, prec) else {
            return BallComparison::Inconclusive;
        };
        let Ok(r) = evaluate_complex(right, &zero, &zero, angle, prec) else {
            return BallComparison::Inconclusive;
        };
        match (l, r) {
            (ComplexBallEval::Undefined, _) | (_, ComplexBallEval::Undefined) => {
                return BallComparison::Undefined;
            }
            (ComplexBallEval::Defined(a), ComplexBallEval::Defined(b)) => {
                let Ok(diff) = a.sub(&b, prec) else {
                    return BallComparison::Inconclusive;
                };
                if !diff.contains_zero() {
                    return BallComparison::Disjoint;
                }
                if prec == PREC_EXTRA {
                    let re_tight = is_tight_zero(&diff.re, &a.re, &b.re, prec).unwrap_or(false);
                    let im_tight = is_tight_zero(&diff.im, &a.im, &b.im, prec).unwrap_or(false);
                    if re_tight && im_tight {
                        return BallComparison::AgreesTight;
                    }
                }
            }
            _ => return BallComparison::Inconclusive,
        }
    }
    BallComparison::Inconclusive
}

const VERIFY_1D: &[f64] = &[
    -31.719_283_1,
    -7.418_293_7,
    -1.618_293_7,
    -0.631_947_3,
    -0.173_107_9,
    0.219_837_1,
    0.581_923_7,
    1.317_482_9,
    4.291_837_1,
    17.483_254_9,
    53.719_283_1,
];

const VERIFY_2D: &[(f64, f64)] = &[
    (0.317_482_9, 0.581_923_7),
    (-0.429_183_7, 0.719_283_1),
    (0.618_293_7, -0.291_837_1),
    (-0.731_947_3, -0.517_482_9),
    (1.419_837_1, 2.718_293_7),
    (-2.318_472_9, 1.831_947_3),
    (3.719_283_1, -4.117_310_7),
    (-5.291_837_1, -3.483_254_9),
    (12.483_254_9, 7.318_472_9),
];

pub(crate) fn check_sampled_identity_1d(
    left: &Expr,
    right: Option<&Expr>,
    var: Var,
    angle: Angle,
    complex: bool,
) -> SampledVerdict {
    let allow_confirm = !super::interval::has_non_analytic_op(left)
        && !right.is_some_and(super::interval::has_non_analytic_op);
    check_sampled_points(
        left,
        right,
        VERIFY_1D.iter().map(|&v| match var {
            Var::X => (v, 0.0),
            Var::Y => (0.0, v),
        }),
        angle,
        complex,
        allow_confirm,
    )
}

pub(crate) fn check_sampled_identity_2d(
    left: &Expr,
    right: Option<&Expr>,
    angle: Angle,
    complex: bool,
) -> SampledVerdict {
    let allow_confirm = !super::interval::has_non_analytic_op(left)
        && !right.is_some_and(super::interval::has_non_analytic_op);
    check_sampled_points(
        left,
        right,
        VERIFY_2D.iter().copied(),
        angle,
        complex,
        allow_confirm,
    )
}

fn check_sampled_points(
    left: &Expr,
    right: Option<&Expr>,
    points: impl Iterator<Item = (f64, f64)> + Clone,
    angle: Angle,
    complex: bool,
    allow_confirm: bool,
) -> SampledVerdict {
    let mut defined_128 = 0_usize;
    for (xv, yv) in points.clone() {
        crate::work::checkpoint();
        let (Ok(xb), Ok(yb)) = (Ball::from_f64(xv), Ball::from_f64(yv)) else {
            continue;
        };
        match compare_at_point(left, right, &xb, &yb, angle, complex, PREC_FAST) {
            PointBallVerdict::Disjoint => return SampledVerdict::Refuted,
            PointBallVerdict::TightZero | PointBallVerdict::ContainsZero => defined_128 += 1,
            PointBallVerdict::Undefined => {}
            PointBallVerdict::Unknown => return SampledVerdict::Inconclusive,
        }
    }
    if defined_128 < 4 || !allow_confirm {
        return SampledVerdict::Inconclusive;
    }
    // Stage 2: 256-bit confirmation pass — residual must shrink with precision.
    let mut confirmed = 0_usize;
    for (xv, yv) in points {
        crate::work::checkpoint();
        let (Ok(xb), Ok(yb)) = (Ball::from_f64(xv), Ball::from_f64(yv)) else {
            continue;
        };
        match compare_at_point(left, right, &xb, &yb, angle, complex, PREC_HIGH) {
            PointBallVerdict::Disjoint => return SampledVerdict::Refuted,
            PointBallVerdict::TightZero => confirmed += 1,
            PointBallVerdict::Undefined => {}
            PointBallVerdict::ContainsZero | PointBallVerdict::Unknown => {
                return SampledVerdict::Inconclusive;
            }
        }
    }
    if confirmed >= 4 {
        SampledVerdict::Confirmed
    } else {
        SampledVerdict::Inconclusive
    }
}

enum PointBallVerdict {
    Disjoint,
    TightZero,
    ContainsZero,
    Undefined,
    Unknown,
}

fn compare_at_point(
    left: &Expr,
    right: Option<&Expr>,
    x: &Ball,
    y: &Ball,
    angle: Angle,
    complex: bool,
    prec: usize,
) -> PointBallVerdict {
    if complex {
        let Ok(l) = evaluate_complex(left, x, y, angle, prec) else {
            return PointBallVerdict::Unknown;
        };
        let r = match right {
            Some(expr) => match evaluate_complex(expr, x, y, angle, prec) {
                Ok(v) => v,
                Err(_) => return PointBallVerdict::Unknown,
            },
            None => ComplexBallEval::Defined(ComplexBall::real(Ball::zero())),
        };
        match (l, r) {
            (ComplexBallEval::Undefined, _) | (_, ComplexBallEval::Undefined) => {
                PointBallVerdict::Undefined
            }
            (ComplexBallEval::Defined(a), ComplexBallEval::Defined(b)) => {
                let Ok(diff) = a.sub(&b, prec) else {
                    return PointBallVerdict::Unknown;
                };
                if !diff.contains_zero() {
                    return PointBallVerdict::Disjoint;
                }
                let re_tight = is_tight_zero(&diff.re, &a.re, &b.re, prec).unwrap_or(false);
                let im_tight = is_tight_zero(&diff.im, &a.im, &b.im, prec).unwrap_or(false);
                if re_tight && im_tight {
                    PointBallVerdict::TightZero
                } else {
                    PointBallVerdict::ContainsZero
                }
            }
            _ => PointBallVerdict::Unknown,
        }
    } else {
        let Ok(l) = evaluate_real(left, x, y, angle, prec) else {
            return PointBallVerdict::Unknown;
        };
        let r = match right {
            Some(expr) => match evaluate_real(expr, x, y, angle, prec) {
                Ok(v) => v,
                Err(_) => return PointBallVerdict::Unknown,
            },
            None => BallEval::Defined(Ball::zero()),
        };
        match (l, r) {
            (BallEval::Undefined, _) | (_, BallEval::Undefined) => PointBallVerdict::Undefined,
            (BallEval::Defined(a), BallEval::Defined(b)) => {
                let Ok(diff) = a.sub(&b, prec) else {
                    return PointBallVerdict::Unknown;
                };
                if !diff.contains_zero() {
                    return PointBallVerdict::Disjoint;
                }
                if is_tight_zero(&diff, &a, &b, prec).unwrap_or(false) {
                    PointBallVerdict::TightZero
                } else {
                    PointBallVerdict::ContainsZero
                }
            }
            _ => PointBallVerdict::Unknown,
        }
    }
}

pub(crate) fn prove_constant_positive_real(expr: &Expr, angle: Angle) -> bool {
    let zero = Ball::zero();
    for prec in [PREC_FAST, PREC_HIGH, PREC_EXTRA] {
        match evaluate_real(expr, &zero, &zero, angle, prec) {
            Ok(BallEval::Defined(ball)) => {
                if ball.strictly_positive() {
                    return true;
                }
                if ball.strictly_negative() {
                    return false;
                }
            }
            Ok(BallEval::Undefined) | Ok(BallEval::Unknown) | Err(_) => return false,
        }
    }
    false
}
