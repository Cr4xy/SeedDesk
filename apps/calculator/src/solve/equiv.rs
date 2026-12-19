//! Canonical symbolic prover using multivariate rational normal form over independent kernels, Q(i)
//! coefficients, and Phi_n cyclotomic reduction. Also handles nested radicals (domain-guarded
//! squaring) and transcendental/integral identities via differentiation on singularity-free
//! intervals.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::Arc;

use super::integer::{Error, Int};
use super::polynomial::Polynomial;
use crate::derive::{self, By, Substitution};
use crate::eval::Angle;
use crate::expr::{BinaryOp, Constant, Expr, Function, Series, Var};

/// Maximum kernel nesting depth so derived `Clone`/`Ord`/`Drop` on `Kernel`
/// and `RatExpr` can never overflow the stack on deeply nested input.
const MAX_KERNEL_DEPTH: usize = 10;

/// Maximum AST depth inspected by `Lowerer::sign_of` (avoids quadratic blowup
/// on deeply nested `sqrt`/`abs` chains).
const MAX_SIGN_DEPTH: usize = 48;

const MAX_TERMS: usize = 384;

const MAX_STEPS: usize = 40_000;

const MAX_POLY_EXP: i32 = 16;

const MAX_CYCLOTOMIC_N: u32 = 360;

const MAX_CYCLOTOMIC_DEGREE: usize = 96;

const MAX_FACTOR_INT: u64 = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SignInfo {
    Positive,
    NonNegative,
    Negative,
    NonPositive,
    NonZero,
    Unknown,
}

impl SignInfo {
    pub(crate) const fn is_positive(self) -> bool {
        matches!(self, Self::Positive)
    }

    pub(crate) const fn is_nonnegative(self) -> bool {
        matches!(self, Self::Positive | Self::NonNegative)
    }

    pub(crate) const fn is_negative(self) -> bool {
        matches!(self, Self::Negative)
    }

    pub(crate) const fn is_nonpositive(self) -> bool {
        matches!(self, Self::Negative | Self::NonPositive)
    }

    pub(crate) const fn is_nonzero(self) -> bool {
        matches!(self, Self::Positive | Self::Negative | Self::NonZero)
    }
}

/// Shared exact rational `(num, den)` (`den > 0`), cheaply cloneable without fallible `Int` copies.
pub(crate) type ExactRat = Arc<(Int, Int)>;

#[derive(Clone, Debug, Default)]
pub(crate) struct ExactInterval {
    pub(crate) lo: Option<ExactRat>,
    pub(crate) hi: Option<ExactRat>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Assumptions {
    /// Known signs of specific subexpressions (matched structurally).
    pub(crate) signs: Vec<(Expr, SignInfo)>,
    /// When `Some((var, lo, hi))`, the single variable lies in open interval `(lo, hi)`.
    pub(crate) interval: Option<(Var, Option<f64>, Option<f64>)>,
    /// Optional exact rational endpoints matching `interval`, avoiding `f64` rounding
    /// of non-dyadic split points like `1/20` or `1/3`.
    pub(crate) interval_exact: ExactInterval,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EquivVerdict {
    /// `left - right == 0` is algebraically proven and no denominator guard is identically zero.
    ProvenEqual,
    /// `left - right` simplifies to a proven nonzero constant (no solutions possible).
    ProvenUnequal,
    /// A required denominator guard simplifies identically to zero (domain is empty).
    EmptyDomain,
    Inconclusive,
}

#[derive(Clone, Copy, Debug)]
enum Abort {
    Budget,
    Unsupported,
    Arithmetic,
    EmptyDomain,
}

impl From<Error> for Abort {
    fn from(error: Error) -> Self {
        match error {
            Error::Resource => Self::Budget,
            Error::Arithmetic => Self::Arithmetic,
        }
    }
}

type EquivResult<T> = std::result::Result<T, Abort>;

#[derive(Debug)]
struct BigRat {
    num: Int,
    den: Int, // strictly positive; 1 when num == 0
}

impl Clone for BigRat {
    fn clone(&self) -> Self {
        Self {
            num: self.num.try_clone().expect("bounded clone"),
            den: self.den.try_clone().expect("bounded clone"),
        }
    }
}

impl PartialEq for BigRat {
    fn eq(&self, other: &Self) -> bool {
        self.num == other.num && self.den == other.den
    }
}
impl Eq for BigRat {}

impl PartialOrd for BigRat {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for BigRat {
    fn cmp(&self, other: &Self) -> Ordering {
        self.num
            .cmp(&other.num)
            .then_with(|| self.den.cmp(&other.den))
    }
}

impl BigRat {
    fn zero() -> Self {
        Self {
            num: Int::zero(),
            den: Int::from_u64(1).expect("1"),
        }
    }

    fn one() -> Self {
        Self {
            num: Int::from_u64(1).expect("1"),
            den: Int::from_u64(1).expect("1"),
        }
    }

    fn new(mut num: Int, mut den: Int) -> EquivResult<Self> {
        if den.is_zero() {
            return Err(Abort::Arithmetic);
        }
        if num.is_zero() {
            return Ok(Self::zero());
        }
        if den.sign() < 0 {
            num.negate();
            den.negate();
        }
        let g = num.gcd(&den)?;
        if !g.is_one() {
            num = num.exact_div(&g)?;
            den = den.exact_div(&g)?;
        }
        if num.bit_len()? > 4096 || den.bit_len()? > 4096 {
            return Err(Abort::Budget);
        }
        Ok(Self { num, den })
    }

    fn from_i64(value: i64) -> EquivResult<Self> {
        Ok(Self {
            num: Int::from_i64(value)?,
            den: Int::from_u64(1)?,
        })
    }

    fn from_i128(value: i128) -> EquivResult<Self> {
        let neg = value < 0;
        let mag = value.unsigned_abs();
        let hi = (mag >> 64) as u64;
        let lo = mag as u64;
        let mut int = if hi == 0 {
            Int::from_u64(lo)?
        } else {
            Int::from_u64(hi)?.shl(64)?.add(&Int::from_u64(lo)?)?
        };
        if neg {
            int.negate();
        }
        Ok(Self {
            num: int,
            den: Int::from_u64(1)?,
        })
    }

    fn from_f64_literal(value: f64) -> EquivResult<Self> {
        if !value.is_finite() {
            return Err(Abort::Unsupported);
        }
        if value == 0.0 {
            return Ok(Self::zero());
        }
        if let Some((num, den)) = super::integer::decimal_ratio(value)? {
            return Self::new(num, den);
        }
        let dyadic = super::polynomial::Dyadic::from_f64(value)?;
        if dyadic.exponent >= 0 {
            let shift = usize::try_from(dyadic.exponent).map_err(|_| Abort::Budget)?;
            if shift > 1024 {
                return Err(Abort::Budget);
            }
            Self::new(dyadic.numerator.shl(shift)?, Int::from_u64(1)?)
        } else {
            let shift = usize::try_from(-dyadic.exponent).map_err(|_| Abort::Budget)?;
            if shift > 1024 {
                return Err(Abort::Budget);
            }
            Self::new(dyadic.numerator, Int::from_u64(1)?.shl(shift)?)
        }
    }

    fn from_decimal_digits(digits: &str, exp10: i32) -> EquivResult<Self> {
        let Some((num, den)) = super::integer::decimal_digits_ratio(digits, exp10)? else {
            return Err(Abort::Unsupported);
        };
        Self::new(num, den)
    }

    fn is_zero(&self) -> bool {
        self.num.is_zero()
    }

    fn is_one(&self) -> bool {
        self.num.is_one() && self.den.is_one()
    }

    fn sign(&self) -> i8 {
        self.num.sign()
    }

    fn as_small_i64(&self) -> Option<i64> {
        if !self.den.is_one() {
            return None;
        }
        let f = self.num.to_f64();
        if f.is_finite() && f.abs() <= (1_i64 << 50) as f64 {
            Some(f as i64)
        } else {
            None
        }
    }

    fn as_small_rat(&self) -> Option<(i64, i64)> {
        let nf = self.num.to_f64();
        let df = self.den.to_f64();
        if nf.is_finite()
            && df.is_finite()
            && nf.abs() <= 1_000_000.0
            && (1.0..=1_000_000.0).contains(&df)
        {
            Some((nf as i64, df as i64))
        } else {
            None
        }
    }

    fn neg(&self) -> EquivResult<Self> {
        Ok(Self {
            num: self.num.negated()?,
            den: self.den.try_clone()?,
        })
    }

    fn add(&self, other: &Self) -> EquivResult<Self> {
        if self.is_zero() {
            return Ok(other.clone());
        }
        if other.is_zero() {
            return Ok(self.clone());
        }
        let num = self.num.mul(&other.den)?.add(&other.num.mul(&self.den)?)?;
        let den = self.den.mul(&other.den)?;
        Self::new(num, den)
    }

    fn sub(&self, other: &Self) -> EquivResult<Self> {
        self.add(&other.neg()?)
    }

    fn mul(&self, other: &Self) -> EquivResult<Self> {
        if self.is_zero() || other.is_zero() {
            return Ok(Self::zero());
        }
        Self::new(self.num.mul(&other.num)?, self.den.mul(&other.den)?)
    }

    fn div(&self, other: &Self) -> EquivResult<Self> {
        if other.is_zero() {
            return Err(Abort::Arithmetic);
        }
        if self.is_zero() {
            return Ok(Self::zero());
        }
        Self::new(self.num.mul(&other.den)?, self.den.mul(&other.num)?)
    }

    fn abs(&self) -> EquivResult<Self> {
        Ok(Self {
            num: self.num.abs()?,
            den: self.den.try_clone()?,
        })
    }

    fn powi(&self, exp: i32) -> EquivResult<Self> {
        if exp == 0 {
            return Ok(Self::one());
        }
        if exp < 0 {
            if self.is_zero() {
                return Err(Abort::EmptyDomain);
            }
            let pos = exp.checked_neg().ok_or(Abort::Budget)?;
            let inv = Self::new(self.den.try_clone()?, self.num.try_clone()?)?;
            return inv.powi(pos);
        }
        let mut acc = Self::one();
        let mut base = self.clone();
        let mut rem = exp as u32;
        while rem > 0 {
            crate::work::checkpoint();
            if rem & 1 == 1 {
                acc = acc.mul(&base)?;
                if acc.num.bit_len()? > 4096 || acc.den.bit_len()? > 4096 {
                    return Err(Abort::Budget);
                }
            }
            rem >>= 1;
            if rem > 0 {
                base = base.mul(&base)?;
                if base.num.bit_len()? > 4096 || base.den.bit_len()? > 4096 {
                    return Err(Abort::Budget);
                }
            }
        }
        Ok(acc)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct GaussRat {
    re: BigRat,
    im: BigRat,
}

impl GaussRat {
    fn zero() -> Self {
        Self {
            re: BigRat::zero(),
            im: BigRat::zero(),
        }
    }

    fn one() -> Self {
        Self {
            re: BigRat::one(),
            im: BigRat::zero(),
        }
    }

    fn imag_unit() -> Self {
        Self {
            re: BigRat::zero(),
            im: BigRat::one(),
        }
    }

    fn from_rat(re: BigRat) -> Self {
        Self {
            re,
            im: BigRat::zero(),
        }
    }

    fn from_i64(value: i64) -> EquivResult<Self> {
        Ok(Self::from_rat(BigRat::from_i64(value)?))
    }

    fn is_zero(&self) -> bool {
        self.re.is_zero() && self.im.is_zero()
    }

    fn is_one(&self) -> bool {
        self.re.is_one() && self.im.is_zero()
    }

    fn is_real(&self) -> bool {
        self.im.is_zero()
    }

    fn neg(&self) -> EquivResult<Self> {
        Ok(Self {
            re: self.re.neg()?,
            im: self.im.neg()?,
        })
    }

    fn add(&self, other: &Self) -> EquivResult<Self> {
        Ok(Self {
            re: self.re.add(&other.re)?,
            im: self.im.add(&other.im)?,
        })
    }

    fn mul(&self, other: &Self) -> EquivResult<Self> {
        let re = self.re.mul(&other.re)?.sub(&self.im.mul(&other.im)?)?;
        let im = self.re.mul(&other.im)?.add(&self.im.mul(&other.re)?)?;
        Ok(Self { re, im })
    }

    fn div(&self, other: &Self) -> EquivResult<Self> {
        let norm = other.re.mul(&other.re)?.add(&other.im.mul(&other.im)?)?;
        if norm.is_zero() {
            return Err(Abort::Arithmetic);
        }
        let re = self
            .re
            .mul(&other.re)?
            .add(&self.im.mul(&other.im)?)?
            .div(&norm)?;
        let im = self
            .im
            .mul(&other.re)?
            .sub(&self.re.mul(&other.im)?)?
            .div(&norm)?;
        Ok(Self { re, im })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum OpaqueKey {
    Call(u8, Vec<RatExpr>),
    RawExpr(String),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kernel {
    Var(Var),
    Pi,
    Phi,
    /// `zeta_n = exp(i * 2*pi / n)` with `n > 4`.
    Zeta(u32),
    /// `base^(1 / root)` with `root >= 2`.
    Root(Box<RatExpr>, u32),
    Exp(Box<RatExpr>),
    Ln(Box<RatExpr>),
    Opaque(OpaqueKey),
}

type Monomial = BTreeMap<Kernel, u32>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Poly {
    terms: BTreeMap<Monomial, GaussRat>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RatExpr {
    num: Poly,
    den: Poly,
}

impl Poly {
    fn zero() -> Self {
        Self {
            terms: BTreeMap::new(),
        }
    }

    fn constant(c: GaussRat) -> Self {
        let mut terms = BTreeMap::new();
        if !c.is_zero() {
            terms.insert(BTreeMap::new(), c);
        }
        Self { terms }
    }

    fn one() -> Self {
        Self::constant(GaussRat::one())
    }

    fn kernel(k: Kernel) -> Self {
        let mut mono = BTreeMap::new();
        mono.insert(k, 1);
        let mut terms = BTreeMap::new();
        terms.insert(mono, GaussRat::one());
        Self { terms }
    }

    fn is_zero(&self) -> bool {
        self.terms.is_empty()
    }

    fn is_one(&self) -> bool {
        self.terms.len() == 1
            && self
                .terms
                .get(&BTreeMap::new())
                .is_some_and(GaussRat::is_one)
    }

    fn as_constant(&self) -> Option<&GaussRat> {
        if self.terms.is_empty() {
            return None;
        }
        if self.terms.len() == 1 {
            self.terms.get(&BTreeMap::new())
        } else {
            None
        }
    }

    fn leading_coeff(&self) -> Option<&GaussRat> {
        self.terms.values().next_back()
    }

    fn add_term(&mut self, mono: Monomial, coeff: GaussRat) -> EquivResult<()> {
        if coeff.is_zero() {
            return Ok(());
        }
        if let Some(existing) = self.terms.get_mut(&mono) {
            let sum = existing.add(&coeff)?;
            if sum.is_zero() {
                self.terms.remove(&mono);
            } else {
                *existing = sum;
            }
        } else {
            if self.terms.len() >= MAX_TERMS {
                return Err(Abort::Budget);
            }
            self.terms.insert(mono, coeff);
        }
        Ok(())
    }

    fn neg(&self) -> EquivResult<Self> {
        let mut out = Self::zero();
        for (m, c) in &self.terms {
            out.terms.insert(m.clone(), c.neg()?);
        }
        Ok(out)
    }

    fn scale(&self, factor: &GaussRat) -> EquivResult<Self> {
        if factor.is_zero() || self.is_zero() {
            return Ok(Self::zero());
        }
        let mut out = Self::zero();
        for (m, c) in &self.terms {
            out.terms.insert(m.clone(), c.mul(factor)?);
        }
        Ok(out)
    }

    fn add(&self, other: &Self) -> EquivResult<Self> {
        if self.is_zero() {
            return Ok(other.clone());
        }
        if other.is_zero() {
            return Ok(self.clone());
        }
        let mut out = self.clone();
        for (m, c) in &other.terms {
            crate::work::checkpoint();
            out.add_term(m.clone(), c.clone())?;
        }
        Ok(out)
    }

    fn mul_raw(&self, other: &Self) -> EquivResult<Self> {
        if self.is_zero() || other.is_zero() {
            return Ok(Self::zero());
        }
        if self.terms.len().saturating_mul(other.terms.len()) > MAX_TERMS * 8 {
            return Err(Abort::Budget);
        }
        let mut out = Self::zero();
        for (m1, c1) in &self.terms {
            for (m2, c2) in &other.terms {
                crate::work::checkpoint();
                let mut mono = m1.clone();
                for (k, &e) in m2 {
                    let entry = mono.entry(k.clone()).or_insert(0);
                    *entry = entry.checked_add(e).ok_or(Abort::Budget)?;
                }
                out.add_term(mono, c1.mul(c2)?)?;
            }
        }
        Ok(out)
    }

    fn pow_raw(&self, exp: u32) -> EquivResult<Self> {
        if exp == 0 {
            return Ok(Self::one());
        }
        if exp == 1 {
            return Ok(self.clone());
        }
        let mut acc = Self::one();
        let mut base = self.clone();
        let mut rem = exp;
        while rem > 0 {
            crate::work::checkpoint();
            if rem & 1 == 1 {
                acc = acc.mul_raw(&base)?;
            }
            rem >>= 1;
            if rem > 0 {
                base = base.mul_raw(&base)?;
            }
        }
        Ok(acc)
    }

    fn monomial_content(&self) -> Monomial {
        let mut iter = self.terms.keys();
        let Some(first) = iter.next() else {
            return BTreeMap::new();
        };
        let mut shared = first.clone();
        for mono in iter {
            shared.retain(|k, exp| {
                if let Some(&other_exp) = mono.get(k) {
                    *exp = (*exp).min(other_exp);
                    *exp > 0
                } else {
                    false
                }
            });
            if shared.is_empty() {
                break;
            }
        }
        shared
    }

    fn div_by_monomial(&self, divisor: &Monomial) -> Self {
        if divisor.is_empty() {
            return self.clone();
        }
        let mut out = Self::zero();
        for (m, c) in &self.terms {
            let mut reduced = m.clone();
            for (k, &de) in divisor {
                if let Some(e) = reduced.get_mut(k) {
                    *e -= de;
                    if *e == 0 {
                        reduced.remove(k);
                    }
                }
            }
            out.terms.insert(reduced, c.clone());
        }
        out
    }
}

impl RatExpr {
    fn zero() -> Self {
        Self {
            num: Poly::zero(),
            den: Poly::one(),
        }
    }

    fn one() -> Self {
        Self {
            num: Poly::one(),
            den: Poly::one(),
        }
    }

    fn constant(c: GaussRat) -> Self {
        Self {
            num: Poly::constant(c),
            den: Poly::one(),
        }
    }

    fn from_rat(r: BigRat) -> Self {
        Self::constant(GaussRat::from_rat(r))
    }

    fn from_i64(v: i64) -> EquivResult<Self> {
        Ok(Self::constant(GaussRat::from_i64(v)?))
    }

    fn kernel(k: Kernel) -> Self {
        Self {
            num: Poly::kernel(k),
            den: Poly::one(),
        }
    }

    fn is_zero(&self) -> bool {
        self.num.is_zero()
    }

    fn as_constant(&self) -> Option<GaussRat> {
        if self.is_zero() {
            return Some(GaussRat::zero());
        }
        let n = self.num.as_constant()?;
        let d = self.den.as_constant()?;
        n.div(d).ok()
    }

    fn as_real_rat(&self) -> Option<BigRat> {
        let c = self.as_constant()?;
        c.is_real().then_some(c.re)
    }

    /// Reduce algebraic relations (`Phi^2 = Phi + 1`, `Root(u, r)^r = u`), cancel
    /// monomial GCD, cancel univariate polynomial GCD when applicable, and make
    /// the denominator monic.
    fn canonical(num: Poly, den: Poly) -> EquivResult<Self> {
        if den.is_zero() {
            return Err(Abort::Arithmetic);
        }
        if num.is_zero() {
            return Ok(Self::zero());
        }
        // Reduce algebraic kernel powers inside `num` and `den` (may introduce denominators!).
        let num_reduced = reduce_poly_algebraic(&num)?;
        let den_reduced = reduce_poly_algebraic(&den)?;
        if den_reduced.num.is_zero() {
            return Err(Abort::Arithmetic);
        }
        let mut n = num_reduced.num.mul_raw(&den_reduced.den)?;
        let mut d = num_reduced.den.mul_raw(&den_reduced.num)?;
        if n.is_zero() {
            return Ok(Self::zero());
        }
        let nc = n.monomial_content();
        let dc = d.monomial_content();
        let mut shared = BTreeMap::new();
        for (k, &ne) in &nc {
            if let Some(&de) = dc.get(k) {
                shared.insert(k.clone(), ne.min(de));
            }
        }
        if !shared.is_empty() {
            n = n.div_by_monomial(&shared);
            d = d.div_by_monomial(&shared);
        }
        if let Some((rn, rd)) = cancel_univariate_gcd(&n, &d)? {
            n = rn;
            d = rd;
        }
        if let Some(lead) = d.leading_coeff().cloned() {
            if !lead.is_one() {
                let inv = GaussRat::one().div(&lead)?;
                n = n.scale(&inv)?;
                d = d.scale(&inv)?;
            }
        }
        Ok(Self { num: n, den: d })
    }

    fn neg(&self) -> EquivResult<Self> {
        Ok(Self {
            num: self.num.neg()?,
            den: self.den.clone(),
        })
    }

    fn add(&self, other: &Self) -> EquivResult<Self> {
        if self.is_zero() {
            return Ok(other.clone());
        }
        if other.is_zero() {
            return Ok(self.clone());
        }
        if self.den == other.den {
            return Self::canonical(self.num.add(&other.num)?, self.den.clone());
        }
        let num = self
            .num
            .mul_raw(&other.den)?
            .add(&other.num.mul_raw(&self.den)?)?;
        let den = self.den.mul_raw(&other.den)?;
        Self::canonical(num, den)
    }

    fn sub(&self, other: &Self) -> EquivResult<Self> {
        self.add(&other.neg()?)
    }

    fn mul(&self, other: &Self) -> EquivResult<Self> {
        if self.is_zero() || other.is_zero() {
            return Ok(Self::zero());
        }
        Self::canonical(self.num.mul_raw(&other.num)?, self.den.mul_raw(&other.den)?)
    }

    fn div(&self, other: &Self) -> EquivResult<Self> {
        if other.is_zero() {
            return Err(Abort::Arithmetic);
        }
        if self.is_zero() {
            return Ok(Self::zero());
        }
        Self::canonical(self.num.mul_raw(&other.den)?, self.den.mul_raw(&other.num)?)
    }

    fn powi(&self, exp: i32) -> EquivResult<Self> {
        if exp == 0 {
            return Ok(Self::one());
        }
        if exp.abs() > MAX_POLY_EXP {
            return Err(Abort::Budget);
        }
        if exp < 0 {
            let pos = exp.unsigned_abs();
            let num = self.den.pow_raw(pos)?;
            let den = self.num.pow_raw(pos)?;
            return Self::canonical(num, den);
        }
        let pos = exp as u32;
        Self::canonical(self.num.pow_raw(pos)?, self.den.pow_raw(pos)?)
    }
}

/// Reduce `Phi^k` (`k >= 2`, `Phi^2 = Phi + 1`) and `Root(base, r)^k` (`k >= r`, `Root^r = base`).
fn reduce_poly_algebraic(poly: &Poly) -> EquivResult<RatExpr> {
    let needs_reduction = poly.terms.keys().any(|mono| {
        mono.iter().any(|(k, &e)| match k {
            Kernel::Phi => e >= 2,
            Kernel::Root(_, r) => e >= *r,
            _ => false,
        })
    });
    if !needs_reduction {
        return Ok(RatExpr {
            num: poly.clone(),
            den: Poly::one(),
        });
    }
    let mut acc = RatExpr::zero();
    for (mono, coeff) in &poly.terms {
        crate::work::checkpoint();
        let mut term = RatExpr::constant(coeff.clone());
        let mut kept = BTreeMap::new();
        for (k, &e) in mono {
            match k {
                Kernel::Phi if e >= 2 => {
                    // Fibonacci identity: phi^n = F_n * phi + F_{n-1}.
                    let (mut a, mut b) = (0_i64, 1_i64);
                    for _ in 0..e {
                        let next = a.checked_add(b).ok_or(Abort::Budget)?;
                        a = b;
                        b = next;
                    }
                    let mut p = Poly::constant(GaussRat::from_i64(b - a)?);
                    let mut pm = BTreeMap::new();
                    pm.insert(Kernel::Phi, 1);
                    p.add_term(pm, GaussRat::from_i64(a)?)?;
                    term = term.mul(&RatExpr {
                        num: p,
                        den: Poly::one(),
                    })?;
                }
                Kernel::Root(base, r) if e >= *r => {
                    let q = e / *r;
                    let rem = e % *r;
                    if rem > 0 {
                        kept.insert(k.clone(), rem);
                    }
                    let factor = base.powi(i32::try_from(q).map_err(|_| Abort::Budget)?)?;
                    term = term.mul(&factor)?;
                }
                _ => {
                    kept.insert(k.clone(), e);
                }
            }
        }
        if !kept.is_empty() {
            let mut p = Poly::zero();
            p.terms.insert(kept, GaussRat::one());
            term = term.mul(&RatExpr {
                num: p,
                den: Poly::one(),
            })?;
        }
        acc = acc.add(&term)?;
    }
    Ok(acc)
}

/// If `num` and `den` are real univariate polynomials over `Q` in a single kernel
/// (and `den` has degree >= 1), cancel their exact polynomial GCD using `Polynomial`.
fn cancel_univariate_gcd(num: &Poly, den: &Poly) -> EquivResult<Option<(Poly, Poly)>> {
    if den.terms.len() <= 1 || num.terms.len() <= 1 {
        return Ok(None);
    }
    let mut single: Option<&Kernel> = None;
    let mut max_deg = 0_u32;
    for poly in [num, den] {
        for (mono, coeff) in &poly.terms {
            if !coeff.is_real() || mono.len() > 1 {
                return Ok(None);
            }
            if let Some((k, &e)) = mono.iter().next() {
                max_deg = max_deg.max(e);
                match single {
                    None => single = Some(k),
                    Some(prev) if prev == k => {}
                    Some(_) => return Ok(None),
                }
            }
        }
    }
    let Some(kernel) = single else {
        return Ok(None);
    };
    if max_deg > 12 {
        return Ok(None);
    }
    let to_int_poly = |poly: &Poly| -> EquivResult<(Polynomial, Int)> {
        let mut lcm_den = Int::from_u64(1)?;
        for c in poly.terms.values() {
            let g = lcm_den.gcd(&c.re.den)?;
            lcm_den = lcm_den.exact_div(&g)?.mul(&c.re.den)?;
            if lcm_den.bit_len()? > 2048 {
                return Err(Abort::Budget);
            }
        }
        let mut coeffs = Vec::with_capacity((max_deg + 1) as usize);
        for _ in 0..=(max_deg as usize) {
            coeffs.push(Int::zero());
        }
        for (mono, c) in &poly.terms {
            let deg = mono.values().next().copied().unwrap_or(0) as usize;
            let scale = lcm_den.exact_div(&c.re.den)?;
            coeffs[deg] = c.re.num.mul(&scale)?;
        }
        Ok((Polynomial::new(coeffs), lcm_den))
    };
    let (pn, ln) = to_int_poly(num)?;
    let (pd, ld) = to_int_poly(den)?;
    let g = pn.gcd(&pd)?;
    if g.is_constant() {
        return Ok(None);
    }
    let qn = pn.exact_div(&g)?;
    let qd = pd.exact_div(&g)?;
    let from_int_poly = |p: &Polynomial, den_scale: &Int| -> EquivResult<Poly> {
        let mut out = Poly::zero();
        for (deg, coeff) in p.coeffs().iter().enumerate() {
            if coeff.is_zero() {
                continue;
            }
            let r = BigRat::new(coeff.try_clone()?, den_scale.try_clone()?)?;
            let mut mono = BTreeMap::new();
            if deg > 0 {
                mono.insert(kernel.clone(), deg as u32);
            }
            out.add_term(mono, GaussRat::from_rat(r))?;
        }
        Ok(out)
    };
    Ok(Some((from_int_poly(&qn, &ln)?, from_int_poly(&qd, &ld)?)))
}

/// Compute the `n`-th cyclotomic polynomial `Phi_n(t) in Z[t]` via `t^n - 1 = prod_{d|n} Phi_d(t)`.
fn cyclotomic_poly(n: u32) -> EquivResult<Polynomial> {
    let mut divs = Vec::new();
    let mut d = 1_u32;
    while d * d <= n {
        if n % d == 0 {
            divs.push(d);
            if d != n / d {
                divs.push(n / d);
            }
        }
        d += 1;
    }
    divs.sort_unstable();
    let mut phis: BTreeMap<u32, Polynomial> = BTreeMap::new();
    for &k in &divs {
        crate::work::checkpoint();
        let mut coeffs = Vec::with_capacity(k as usize + 1);
        coeffs.push(Int::from_i64(-1)?);
        for _ in 1..(k as usize) {
            coeffs.push(Int::zero());
        }
        coeffs.push(Int::from_u64(1)?);
        let mut poly = Polynomial::new(coeffs);
        for (&prev_d, prev_phi) in &phis {
            if k % prev_d == 0 {
                poly = poly.exact_div(prev_phi)?;
            }
        }
        phis.insert(k, poly);
    }
    phis.remove(&n).ok_or(Abort::Arithmetic)
}

fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn lcm_u32(a: u32, b: u32) -> Option<u32> {
    if a == 0 || b == 0 {
        return Some(0);
    }
    (a / gcd_u32(a, b)).checked_mul(b)
}

fn euler_totient(mut n: u32) -> usize {
    let mut result = n;
    let mut p = 2_u32;
    while p * p <= n {
        if n % p == 0 {
            while n % p == 0 {
                n /= p;
            }
            result -= result / p;
        }
        p += 1;
    }
    if n > 1 {
        result -= result / n;
    }
    result as usize
}

/// Convert `exp(i * (p / q) * pi)` into an exact `RatExpr` over `Q(i)` and `Zeta(n)`.
fn exp_imag_pi_rational(p: i64, q: i64) -> EquivResult<RatExpr> {
    if q <= 0 {
        return Err(Abort::Arithmetic);
    }
    // exp(i * (p/q) * pi) = exp(i * 2*pi * p / (2*q)).
    let two_q = q.checked_mul(2).ok_or(Abort::Budget)?;
    let rem = p.rem_euclid(two_q);
    let g = gcd_u32(
        u32::try_from(rem).map_err(|_| Abort::Budget)?,
        u32::try_from(two_q).map_err(|_| Abort::Budget)?,
    );
    let m = (rem as u32) / g;
    let n = (two_q as u32) / g;
    match (n, m) {
        (1, 0) => Ok(RatExpr::one()),
        (2, 1) => RatExpr::from_i64(-1),
        (4, 1) => Ok(RatExpr::constant(GaussRat::imag_unit())),
        (4, 3) => Ok(RatExpr::constant(GaussRat::imag_unit().neg()?)),
        _ => {
            if n > MAX_CYCLOTOMIC_N || euler_totient(n) > MAX_CYCLOTOMIC_DEGREE {
                return Err(Abort::Budget);
            }
            let z = RatExpr::kernel(Kernel::Zeta(n));
            z.powi(i32::try_from(m).map_err(|_| Abort::Budget)?)
        }
    }
}

/// Exact zero test on a Poly: unifies Exp kernels and Phi/sqrt(5), embeds Zeta(n) and compatible
/// radicals into Q(zeta_N), and reduces modulo Phi_N.
fn poly_reduces_to_zero(poly: &Poly) -> EquivResult<bool> {
    if poly.is_zero() {
        return Ok(true);
    }
    let unified = unify_exp_and_algebraic_kernels(poly)?;
    if unified.is_zero() {
        return Ok(true);
    }
    let mut lcm_n = 1_u32;
    let mut has_zeta = false;
    let mut has_root2 = false;
    let mut has_root3 = false;
    let mut has_root5_or_phi = false;
    for mono in unified.terms.keys() {
        for k in mono.keys() {
            match k {
                Kernel::Zeta(n) => {
                    has_zeta = true;
                    lcm_n = lcm_u32(lcm_n, *n).ok_or(Abort::Budget)?;
                }
                Kernel::Root(base, 2) => {
                    if let Some(r) = base.as_real_rat() {
                        match r.as_small_i64() {
                            Some(2) => has_root2 = true,
                            Some(3) => has_root3 = true,
                            Some(5) => has_root5_or_phi = true,
                            _ => {}
                        }
                    }
                }
                Kernel::Phi => has_root5_or_phi = true,
                _ => {}
            }
        }
    }
    if !has_zeta {
        return Ok(false);
    }
    // Always include 4 so `i = zeta_N^(N/4)` lives in `Q(zeta_N)`.
    lcm_n = lcm_u32(lcm_n, 4).ok_or(Abort::Budget)?;
    if has_root2 {
        if let Some(next) = lcm_u32(lcm_n, 8) {
            if next <= MAX_CYCLOTOMIC_N && euler_totient(next) <= MAX_CYCLOTOMIC_DEGREE {
                lcm_n = next;
            }
        }
    }
    if has_root3 {
        if let Some(next) = lcm_u32(lcm_n, 12) {
            if next <= MAX_CYCLOTOMIC_N && euler_totient(next) <= MAX_CYCLOTOMIC_DEGREE {
                lcm_n = next;
            }
        }
    }
    if has_root5_or_phi {
        if let Some(next) = lcm_u32(lcm_n, 10) {
            if next <= MAX_CYCLOTOMIC_N && euler_totient(next) <= MAX_CYCLOTOMIC_DEGREE {
                lcm_n = next;
            }
        }
    }
    if lcm_n > MAX_CYCLOTOMIC_N || euler_totient(lcm_n) > MAX_CYCLOTOMIC_DEGREE {
        return Err(Abort::Budget);
    }
    let phi_n = cyclotomic_poly(lcm_n)?;
    let phi_deg = phi_n.degree().ok_or(Abort::Arithmetic)?;
    let n_usize = lcm_n as usize;

    // Group terms by all non-cyclotomic kernels; each group's coefficient is a
    // polynomial in `zeta_N` over `Q` (reduced mod `t^N - 1` then mod `Phi_N(t)`).
    let mut groups: BTreeMap<Monomial, Vec<BigRat>> = BTreeMap::new();
    let add_poly_vec = |dst: &mut Vec<BigRat>, src: &[BigRat]| -> EquivResult<()> {
        for (a, b) in dst.iter_mut().zip(src.iter()) {
            if !b.is_zero() {
                *a = a.add(b)?;
            }
        }
        Ok(())
    };
    let mul_mod_xn = |a: &[BigRat], b: &[BigRat]| -> EquivResult<Vec<BigRat>> {
        let mut out = vec![BigRat::zero(); n_usize];
        for (i, ai) in a.iter().enumerate() {
            if ai.is_zero() {
                continue;
            }
            for (j, bj) in b.iter().enumerate() {
                if bj.is_zero() {
                    continue;
                }
                let idx = (i + j) % n_usize;
                out[idx] = out[idx].add(&ai.mul(bj)?)?;
            }
        }
        Ok(out)
    };
    let pow_mod_xn = |mut base: Vec<BigRat>, mut exp: u32| -> EquivResult<Vec<BigRat>> {
        let mut acc = vec![BigRat::zero(); n_usize];
        acc[0] = BigRat::one();
        while exp > 0 {
            crate::work::checkpoint();
            if exp & 1 == 1 {
                acc = mul_mod_xn(&acc, &base)?;
            }
            exp >>= 1;
            if exp > 0 {
                base = mul_mod_xn(&base, &base)?;
            }
        }
        Ok(acc)
    };

    for (mono, coeff) in &unified.terms {
        crate::work::checkpoint();
        // Start with `coeff.re + coeff.im * zeta_N^(N/4)`.
        let mut cyc = vec![BigRat::zero(); n_usize];
        cyc[0] = coeff.re.clone();
        if !coeff.im.is_zero() {
            let q = n_usize / 4;
            cyc[q] = cyc[q].add(&coeff.im)?;
        }
        let mut rest = BTreeMap::new();
        for (k, &e) in mono {
            match k {
                Kernel::Zeta(n) => {
                    let step = (lcm_n / *n) as usize;
                    let shift = (step * (e as usize)) % n_usize;
                    let mut shifted = vec![BigRat::zero(); n_usize];
                    for (idx, val) in cyc.into_iter().enumerate() {
                        if !val.is_zero() {
                            let to = (idx + shift) % n_usize;
                            shifted[to] = shifted[to].add(&val)?;
                        }
                    }
                    cyc = shifted;
                }
                Kernel::Root(base, 2)
                    if lcm_n % 8 == 0
                        && base.as_real_rat().and_then(|r| r.as_small_i64()) == Some(2) =>
                {
                    // sqrt(2) = zeta_N^(N/8) + zeta_N^(7*N/8)
                    let mut r2 = vec![BigRat::zero(); n_usize];
                    r2[n_usize / 8] = BigRat::one();
                    r2[7 * (n_usize / 8)] = BigRat::one();
                    cyc = mul_mod_xn(&cyc, &pow_mod_xn(r2, e)?)?;
                }
                Kernel::Root(base, 2)
                    if lcm_n % 12 == 0
                        && base.as_real_rat().and_then(|r| r.as_small_i64()) == Some(3) =>
                {
                    // sqrt(3) = zeta_N^(N/12) + zeta_N^(11*N/12)
                    let mut r3 = vec![BigRat::zero(); n_usize];
                    r3[n_usize / 12] = BigRat::one();
                    r3[11 * (n_usize / 12)] = BigRat::one();
                    cyc = mul_mod_xn(&cyc, &pow_mod_xn(r3, e)?)?;
                }
                Kernel::Phi if lcm_n % 10 == 0 => {
                    // phi = zeta_N^(N/10) + zeta_N^(9*N/10)
                    let mut phi = vec![BigRat::zero(); n_usize];
                    phi[n_usize / 10] = BigRat::one();
                    phi[9 * (n_usize / 10)] = BigRat::one();
                    cyc = mul_mod_xn(&cyc, &pow_mod_xn(phi, e)?)?;
                }
                Kernel::Root(base, 2)
                    if lcm_n % 10 == 0
                        && base.as_real_rat().and_then(|r| r.as_small_i64()) == Some(5) =>
                {
                    // sqrt(5) = 2*phi - 1 = 2*zeta_N^(N/10) + 2*zeta_N^(9*N/10) - 1
                    let mut r5 = vec![BigRat::zero(); n_usize];
                    r5[0] = BigRat::from_i64(-1)?;
                    r5[n_usize / 10] = BigRat::from_i64(2)?;
                    r5[9 * (n_usize / 10)] = BigRat::from_i64(2)?;
                    cyc = mul_mod_xn(&cyc, &pow_mod_xn(r5, e)?)?;
                }
                _ => {
                    rest.insert(k.clone(), e);
                }
            }
        }
        let entry = groups
            .entry(rest)
            .or_insert_with(|| vec![BigRat::zero(); n_usize]);
        add_poly_vec(entry, &cyc)?;
    }

    // Reduce every group's `Q[t]` polynomial modulo monic `Phi_N(t)`.
    let phi_coeffs = phi_n.coeffs();
    for mut cyc in groups.into_values() {
        for deg in (phi_deg..n_usize).rev() {
            crate::work::checkpoint();
            let lead = cyc[deg].clone();
            if lead.is_zero() {
                continue;
            }
            cyc[deg] = BigRat::zero();
            for j in 0..phi_deg {
                if phi_coeffs[j].is_zero() {
                    continue;
                }
                let p_j = BigRat::new(phi_coeffs[j].try_clone()?, Int::from_u64(1)?)?;
                cyc[deg - phi_deg + j] = cyc[deg - phi_deg + j].sub(&lead.mul(&p_j)?)?;
            }
        }
        if cyc.iter().any(|c| !c.is_zero()) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Extract `(q, base)` from `arg` such that `arg == q * base` with `q in Q_{>0}`
/// and `base` normalized (leading coefficient real-1 or imag-1 with positive sign).
fn split_rational_scalar(arg: &RatExpr) -> EquivResult<Option<(BigRat, RatExpr)>> {
    if arg.is_zero() {
        return Ok(None);
    }
    let Some(lead) = arg.num.leading_coeff() else {
        return Ok(None);
    };
    let (scale_rat, unit_factor) = if lead.im.is_zero() {
        (lead.re.abs()?, GaussRat::from_rat(lead.re.abs()?))
    } else if lead.re.is_zero() {
        (lead.im.abs()?, GaussRat::from_rat(lead.im.abs()?))
    } else {
        return Ok(None);
    };
    let sign_neg =
        (lead.im.is_zero() && lead.re.sign() < 0) || (lead.re.is_zero() && lead.im.sign() < 0);
    let mut base = arg.div(&RatExpr::constant(unit_factor))?;
    let mut q = scale_rat;
    if sign_neg {
        base = base.neg()?;
        q = q.neg()?;
    }
    Ok(Some((q, base)))
}

/// Unify `Kernel::Exp(q_k * base)` into integer powers of one common kernel
/// `Kernel::Exp(g * base)`, and rewrite `Phi -> (1 + sqrt(5))/2` when `sqrt(5)`
/// is also present.
fn unify_exp_and_algebraic_kernels(poly: &Poly) -> EquivResult<Poly> {
    let mut exp_groups: BTreeMap<RatExpr, Vec<(RatExpr, BigRat)>> = BTreeMap::new();
    let mut has_phi = false;
    let mut has_sqrt5 = false;
    for mono in poly.terms.keys() {
        for k in mono.keys() {
            match k {
                Kernel::Exp(arg) => {
                    if let Some((q, base)) = split_rational_scalar(arg)? {
                        exp_groups
                            .entry(base)
                            .or_default()
                            .push(((**arg).clone(), q));
                    }
                }
                Kernel::Phi => has_phi = true,
                Kernel::Root(base, 2)
                    if base.as_real_rat().and_then(|r| r.as_small_i64()) == Some(5) =>
                {
                    has_sqrt5 = true;
                }
                _ => {}
            }
        }
    }
    // Build substitution map for `Exp` kernels where >= 2 distinct rational multiples share one base,
    // or where a negative scalar appears.
    let mut exp_subs: BTreeMap<RatExpr, (Kernel, i32)> = BTreeMap::new();
    for (base, entries) in exp_groups {
        let mut distinct: Vec<(RatExpr, BigRat)> = Vec::new();
        for (a, q) in entries {
            if !distinct.iter().any(|(prev, _)| prev == &a) {
                distinct.push((a, q));
            }
        }
        let needs_unify = distinct.len() >= 2 || distinct.iter().any(|(_, q)| q.sign() < 0);
        if !needs_unify {
            continue;
        }
        // Compute rational GCD g = gcd(nums) / lcm(dens) of |q_k|.
        let mut gcd_num = Int::zero();
        let mut lcm_den = Int::from_u64(1)?;
        for (_, q) in &distinct {
            let abs_num = q.num.abs()?;
            gcd_num = if gcd_num.is_zero() {
                abs_num
            } else {
                gcd_num.gcd(&abs_num)?
            };
            let g = lcm_den.gcd(&q.den)?;
            lcm_den = lcm_den.exact_div(&g)?.mul(&q.den)?;
            if lcm_den.bit_len()? > 1024 {
                return Err(Abort::Budget);
            }
        }
        let g = BigRat::new(gcd_num, lcm_den)?;
        let unit_arg = base.mul(&RatExpr::from_rat(g.clone()))?;
        let unit_kernel = Kernel::Exp(Box::new(unit_arg));
        let mut all_fit = true;
        let mut local = Vec::new();
        for (orig_arg, q) in distinct {
            let ratio = q.div(&g)?;
            let Some(m) = ratio.as_small_i64() else {
                all_fit = false;
                break;
            };
            if m.abs() > i64::from(MAX_POLY_EXP) {
                all_fit = false;
                break;
            }
            local.push((orig_arg, m as i32));
        }
        if all_fit {
            for (orig_arg, m) in local {
                exp_subs.insert(orig_arg, (unit_kernel.clone(), m));
            }
        }
    }
    let unify_phi = has_phi && has_sqrt5;
    if exp_subs.is_empty() && !unify_phi {
        return Ok(poly.clone());
    }
    let mut acc = RatExpr::zero();
    for (mono, coeff) in &poly.terms {
        crate::work::checkpoint();
        let mut term = RatExpr::constant(coeff.clone());
        let mut kept = BTreeMap::new();
        for (k, &e) in mono {
            match k {
                Kernel::Exp(arg) if exp_subs.contains_key(arg.as_ref()) => {
                    let (unit_k, m) = &exp_subs[arg.as_ref()];
                    let total_exp = m
                        .checked_mul(i32::try_from(e).map_err(|_| Abort::Budget)?)
                        .ok_or(Abort::Budget)?;
                    term = term.mul(&RatExpr::kernel(unit_k.clone()).powi(total_exp)?)?;
                }
                Kernel::Phi if unify_phi => {
                    let half =
                        RatExpr::from_rat(BigRat::new(Int::from_u64(1)?, Int::from_u64(2)?)?);
                    let r5 = RatExpr::kernel(Kernel::Root(Box::new(RatExpr::from_i64(5)?), 2));
                    let phi_val = RatExpr::one().add(&r5)?.mul(&half)?;
                    term =
                        term.mul(&phi_val.powi(i32::try_from(e).map_err(|_| Abort::Budget)?)?)?;
                }
                _ => {
                    kept.insert(k.clone(), e);
                }
            }
        }
        if !kept.is_empty() {
            let mut p = Poly::zero();
            p.terms.insert(kept, GaussRat::one());
            term = term.mul(&RatExpr {
                num: p,
                den: Poly::one(),
            })?;
        }
        acc = acc.add(&term)?;
    }
    Ok(acc.num)
}

struct Lowerer<'a> {
    angle: Angle,
    complex: bool,
    assumptions: &'a Assumptions,
    strict_positive: Vec<Expr>,
    strict_nonneg: Vec<Expr>,
    strict_nonzero: Vec<Expr>,
    in_non_strict: bool,
    guards_nonzero: Vec<RatExpr>,
    steps: usize,
}

impl<'a> Lowerer<'a> {
    fn new(
        left: &Expr,
        right: Option<&Expr>,
        angle: Angle,
        complex: bool,
        assumptions: &'a Assumptions,
    ) -> Self {
        let mut strict_positive = Vec::new();
        let mut strict_nonneg = Vec::new();
        let mut strict_nonzero = Vec::new();
        if !complex {
            collect_strict_domain_facts(
                left,
                &mut strict_positive,
                &mut strict_nonneg,
                &mut strict_nonzero,
            );
            if let Some(r) = right {
                collect_strict_domain_facts(
                    r,
                    &mut strict_positive,
                    &mut strict_nonneg,
                    &mut strict_nonzero,
                );
            }
        }
        Self {
            angle,
            complex,
            assumptions,
            strict_positive,
            strict_nonneg,
            strict_nonzero,
            in_non_strict: false,
            guards_nonzero: Vec::new(),
            steps: MAX_STEPS,
        }
    }

    fn tick(&mut self) -> EquivResult<()> {
        crate::work::checkpoint();
        self.steps = self.steps.checked_sub(1).ok_or(Abort::Budget)?;
        Ok(())
    }

    /// Infer sign of `expr` in real mode using AST structure, interval bounds,
    /// active region assumptions, and strict domain facts (`ln(u)` -> `u > 0`).
    fn sign_of(&self, expr: &Expr) -> SignInfo {
        self.sign_of_depth(expr, 0)
    }

    fn sign_of_depth(&self, expr: &Expr, depth: usize) -> SignInfo {
        if self.complex || depth >= MAX_SIGN_DEPTH {
            return SignInfo::Unknown;
        }
        crate::work::grow(|| {
            crate::work::checkpoint();
            for (assumed, sign) in &self.assumptions.signs {
                if assumed == expr {
                    return *sign;
                }
            }
            if self.strict_positive.iter().any(|e| e == expr) {
                return SignInfo::Positive;
            }
            if self.strict_nonneg.iter().any(|e| e == expr) {
                return SignInfo::NonNegative;
            }
            if self.strict_nonzero.iter().any(|e| e == expr) {
                return SignInfo::NonZero;
            }
            if let Some((var, lo, hi)) = self.assumptions.interval {
                if matches!(expr, Expr::Variable(v) if *v == var) {
                    if lo.is_some_and(|l| l >= 0.0) {
                        return SignInfo::Positive;
                    }
                    if hi.is_some_and(|h| h <= 0.0) {
                        return SignInfo::Negative;
                    }
                }
            }
            let next = depth + 1;
            match expr {
                Expr::Number(v) if v.is_finite() => {
                    if *v > 0.0 {
                        SignInfo::Positive
                    } else if *v < 0.0 {
                        SignInfo::Negative
                    } else {
                        SignInfo::NonNegative
                    }
                }
                Expr::Decimal { .. } | Expr::Constant(_) | Expr::AngleUnit => SignInfo::Positive,
                Expr::Negate(inner) => match self.sign_of_depth(inner, next) {
                    SignInfo::Positive => SignInfo::Negative,
                    SignInfo::Negative => SignInfo::Positive,
                    SignInfo::NonNegative => SignInfo::NonPositive,
                    SignInfo::NonPositive => SignInfo::NonNegative,
                    SignInfo::NonZero => SignInfo::NonZero,
                    SignInfo::Unknown => SignInfo::Unknown,
                },
                Expr::Binary { op, left, right } => {
                    let sl = self.sign_of_depth(left, next);
                    let sr = self.sign_of_depth(right, next);
                    match op {
                        BinaryOp::Add => match (sl, sr) {
                            (SignInfo::Positive, SignInfo::Positive | SignInfo::NonNegative)
                            | (SignInfo::NonNegative, SignInfo::Positive) => SignInfo::Positive,
                            (SignInfo::NonNegative, SignInfo::NonNegative) => SignInfo::NonNegative,
                            (SignInfo::Negative, SignInfo::Negative | SignInfo::NonPositive)
                            | (SignInfo::NonPositive, SignInfo::Negative) => SignInfo::Negative,
                            (SignInfo::NonPositive, SignInfo::NonPositive) => SignInfo::NonPositive,
                            _ => SignInfo::Unknown,
                        },
                        BinaryOp::Subtract => {
                            let neg_r = match sr {
                                SignInfo::Positive => SignInfo::Negative,
                                SignInfo::Negative => SignInfo::Positive,
                                SignInfo::NonNegative => SignInfo::NonPositive,
                                SignInfo::NonPositive => SignInfo::NonNegative,
                                _ => SignInfo::Unknown,
                            };
                            match (sl, neg_r) {
                                (
                                    SignInfo::Positive,
                                    SignInfo::Positive | SignInfo::NonNegative,
                                )
                                | (SignInfo::NonNegative, SignInfo::Positive) => SignInfo::Positive,
                                (SignInfo::NonNegative, SignInfo::NonNegative) => {
                                    SignInfo::NonNegative
                                }
                                (
                                    SignInfo::Negative,
                                    SignInfo::Negative | SignInfo::NonPositive,
                                )
                                | (SignInfo::NonPositive, SignInfo::Negative) => SignInfo::Negative,
                                (SignInfo::NonPositive, SignInfo::NonPositive) => {
                                    SignInfo::NonPositive
                                }
                                _ => SignInfo::Unknown,
                            }
                        }
                        BinaryOp::Multiply | BinaryOp::Divide => match (sl, sr) {
                            (SignInfo::Positive, SignInfo::Positive)
                            | (SignInfo::Negative, SignInfo::Negative) => SignInfo::Positive,
                            (SignInfo::Positive, SignInfo::Negative)
                            | (SignInfo::Negative, SignInfo::Positive) => SignInfo::Negative,
                            (SignInfo::NonNegative, SignInfo::Positive | SignInfo::NonNegative)
                            | (SignInfo::Positive, SignInfo::NonNegative) => SignInfo::NonNegative,
                            (SignInfo::NonPositive, SignInfo::Negative | SignInfo::NonPositive)
                            | (SignInfo::Negative, SignInfo::NonPositive) => SignInfo::NonNegative,
                            _ if sl.is_nonzero() && sr.is_nonzero() => SignInfo::NonZero,
                            _ => SignInfo::Unknown,
                        },
                        BinaryOp::Power => {
                            if sl.is_positive() {
                                return SignInfo::Positive;
                            }
                            if let Expr::Number(e) = right.as_ref() {
                                if e.is_finite() && e.fract() == 0.0 && (*e as i64) % 2 == 0 {
                                    if sl.is_nonzero() {
                                        return SignInfo::Positive;
                                    }
                                    if *e >= 0.0 {
                                        return SignInfo::NonNegative;
                                    }
                                }
                            }
                            SignInfo::Unknown
                        }
                        _ => SignInfo::Unknown,
                    }
                }
                Expr::Call {
                    function,
                    arguments,
                } => match (function, arguments.as_slice()) {
                    (Function::Exp | Function::Cosh, [_]) => SignInfo::Positive,
                    (Function::Sqrt, [u]) => {
                        let s = self.sign_of_depth(u, next);
                        if s.is_positive() {
                            SignInfo::Positive
                        } else if s.is_nonnegative() {
                            SignInfo::NonNegative
                        } else {
                            SignInfo::Unknown
                        }
                    }
                    (Function::Abs, [u]) => {
                        if self.sign_of_depth(u, next).is_nonzero() {
                            SignInfo::Positive
                        } else {
                            SignInfo::NonNegative
                        }
                    }
                    (Function::Hypot, [a, b]) => {
                        if self.sign_of_depth(a, next).is_nonzero()
                            || self.sign_of_depth(b, next).is_nonzero()
                        {
                            SignInfo::Positive
                        } else {
                            SignInfo::NonNegative
                        }
                    }
                    (Function::Acos, [_]) => SignInfo::NonNegative,
                    _ => SignInfo::Unknown,
                },
                _ => SignInfo::Unknown,
            }
        })
    }

    fn lower(&mut self, expr: &Expr) -> EquivResult<RatExpr> {
        crate::work::grow(|| {
            self.tick()?;
            match expr {
                Expr::Number(v) => Ok(RatExpr::from_rat(BigRat::from_f64_literal(*v)?)),
                Expr::Decimal { digits, exp10, .. } => Ok(RatExpr::from_rat(
                    BigRat::from_decimal_digits(digits, *exp10)?,
                )),
                Expr::Constant(c) => match c {
                    Constant::Pi => Ok(RatExpr::kernel(Kernel::Pi)),
                    Constant::Tau => RatExpr::from_i64(2)?.mul(&RatExpr::kernel(Kernel::Pi)),
                    Constant::E => self.make_exp(RatExpr::one()),
                    Constant::Phi => Ok(RatExpr::kernel(Kernel::Phi)),
                },
                Expr::Variable(v) => Ok(RatExpr::kernel(Kernel::Var(*v))),
                Expr::Imaginary => Ok(RatExpr::constant(GaussRat::imag_unit())),
                Expr::AngleUnit => match self.angle {
                    Angle::Radians => Ok(RatExpr::one()),
                    Angle::Degrees => RatExpr::kernel(Kernel::Pi).div(&RatExpr::from_i64(180)?),
                },
                Expr::Negate(inner) => self.lower(inner)?.neg(),
                Expr::Binary { op, left, right } => self.lower_binary(*op, left, right),
                Expr::Call {
                    function,
                    arguments,
                } => self.lower_call(*function, arguments),
                Expr::Series {
                    kind: Series::Integral,
                    term,
                    from,
                    to,
                    ..
                } => {
                    let a = self.lower(from)?;
                    let b = self.lower(to)?;
                    if is_literal_zero(term) || a == b {
                        return Ok(RatExpr::zero());
                    }
                    wrap_kernel(Kernel::Opaque(OpaqueKey::RawExpr(expr_raw_key(expr)?)))
                }
                Expr::Factorial(inner) => {
                    let v = self.lower(inner)?;
                    if let Some(r) = v.as_real_rat() {
                        if let Some(n) = r.as_small_i64() {
                            if (0..=20).contains(&n) {
                                let mut acc = 1_i128;
                                for k in 2..=n {
                                    acc *= i128::from(k);
                                }
                                return Ok(RatExpr::from_rat(BigRat::from_i128(acc)?));
                            }
                        }
                    }
                    wrap_kernel(Kernel::Opaque(OpaqueKey::RawExpr(expr_raw_key(expr)?)))
                }
                _ => wrap_kernel(Kernel::Opaque(OpaqueKey::RawExpr(expr_raw_key(expr)?))),
            }
        })
    }

    fn lower_binary(&mut self, op: BinaryOp, left: &Expr, right: &Expr) -> EquivResult<RatExpr> {
        match op {
            BinaryOp::Add => {
                let a = self.lower(left)?;
                let b = self.lower(right)?;
                a.add(&b)
            }
            BinaryOp::Subtract => {
                let a = self.lower(left)?;
                let b = self.lower(right)?;
                a.sub(&b)
            }
            BinaryOp::Multiply => {
                let a = self.lower(left)?;
                let b = self.lower(right)?;
                a.mul(&b)
            }
            BinaryOp::Divide => {
                let a = self.lower(left)?;
                let b = self.lower(right)?;
                if b.is_zero() {
                    return Err(if self.in_non_strict {
                        Abort::Arithmetic
                    } else {
                        Abort::EmptyDomain
                    });
                }
                if !self.in_non_strict {
                    self.guards_nonzero.push(b.clone());
                }
                a.div(&b)
            }
            BinaryOp::Power => {
                if matches!(left, Expr::Constant(Constant::E)) {
                    let e = self.lower(right)?;
                    return self.make_exp(e);
                }
                // Probe right under in_non_strict first for IEEE NaN^0 = 1 and 1^NaN = 1.
                let was_non_strict = self.in_non_strict;
                self.in_non_strict = true;
                let b_probe = self.lower(right);
                self.in_non_strict = was_non_strict;
                if matches!(&b_probe, Ok(b) if b.is_zero()) {
                    return Ok(RatExpr::one());
                }
                self.in_non_strict = true;
                let a_probe = self.lower(left);
                self.in_non_strict = was_non_strict;
                if matches!(&a_probe, Ok(a) if *a == RatExpr::one()) {
                    return Ok(RatExpr::one());
                }
                let a = self.lower(left)?;
                let b = self.lower(right)?;
                self.make_pow(a, b, self.sign_of(left))
            }
            BinaryOp::OddRootPower { odd_numerator } => {
                let was_non_strict = self.in_non_strict;
                self.in_non_strict = true;
                let b_probe = self.lower(right);
                self.in_non_strict = was_non_strict;
                if matches!(&b_probe, Ok(b) if b.is_zero()) {
                    return Ok(RatExpr::one());
                }
                let a = self.lower(left)?;
                let b = self.lower(right)?;
                if a == RatExpr::one() {
                    return Ok(RatExpr::one());
                }
                let sign = self.sign_of(left);
                if sign.is_nonnegative() {
                    return self.make_pow(a, b, sign);
                }
                if sign.is_negative() {
                    let mag = self.make_pow(a.neg()?, b, SignInfo::Positive)?;
                    return if odd_numerator { mag.neg() } else { Ok(mag) };
                }
                if let Some((p, q)) = b.as_real_rat().and_then(|r| r.as_small_rat()) {
                    if q > 1 && q <= 6 && p.abs() <= 12 {
                        let root = self.make_odd_root(a, q as u32)?;
                        return root.powi(p as i32);
                    }
                }
                Err(Abort::Unsupported)
            }
            BinaryOp::Remainder => Err(Abort::Unsupported),
        }
    }

    fn lower_call(&mut self, function: Function, args: &[Expr]) -> EquivResult<RatExpr> {
        match (function, args) {
            (Function::Sin, [u]) => {
                let r = self.lower_radians(u)?;
                self.trig_sin(r)
            }
            (Function::Cos, [u]) => {
                let r = self.lower_radians(u)?;
                self.trig_cos(r)
            }
            (Function::Tan, [u]) => {
                let r = self.lower_radians(u)?;
                let s = self.trig_sin(r.clone())?;
                let c = self.trig_cos(r)?;
                if c.is_zero() {
                    return Err(if self.in_non_strict {
                        Abort::Arithmetic
                    } else {
                        Abort::EmptyDomain
                    });
                }
                if !self.in_non_strict {
                    self.guards_nonzero.push(c.clone());
                }
                s.div(&c)
            }
            (Function::Sinh, [u]) => {
                let a = self.lower(u)?;
                let ep = self.make_exp(a.clone())?;
                let em = self.make_exp(a.neg()?)?;
                ep.sub(&em)?.div(&RatExpr::from_i64(2)?)
            }
            (Function::Cosh, [u]) => {
                let a = self.lower(u)?;
                let ep = self.make_exp(a.clone())?;
                let em = self.make_exp(a.neg()?)?;
                ep.add(&em)?.div(&RatExpr::from_i64(2)?)
            }
            (Function::Tanh, [u]) => {
                let a = self.lower(u)?;
                let ep = self.make_exp(a.clone())?;
                let em = self.make_exp(a.neg()?)?;
                let den = ep.add(&em)?;
                self.guards_nonzero.push(den.clone());
                ep.sub(&em)?.div(&den)
            }
            (Function::Exp, [u]) => {
                let a = self.lower(u)?;
                self.make_exp(a)
            }
            (Function::Ln, [u]) => {
                let sign = self.sign_of(u);
                if !self.complex && sign.is_nonpositive() {
                    return Err(if self.in_non_strict {
                        Abort::Arithmetic
                    } else {
                        Abort::EmptyDomain
                    });
                }
                let a = self.lower(u)?;
                self.make_ln(a, sign)
            }
            (Function::Log, [u]) => {
                let sign = self.sign_of(u);
                if !self.complex && sign.is_nonpositive() {
                    return Err(if self.in_non_strict {
                        Abort::Arithmetic
                    } else {
                        Abort::EmptyDomain
                    });
                }
                let a = self.lower(u)?;
                let num = self.make_ln(a, sign)?;
                let den = self.make_ln(RatExpr::from_i64(10)?, SignInfo::Positive)?;
                num.div(&den)
            }
            (Function::Log2, [u]) => {
                let sign = self.sign_of(u);
                if !self.complex && sign.is_nonpositive() {
                    return Err(if self.in_non_strict {
                        Abort::Arithmetic
                    } else {
                        Abort::EmptyDomain
                    });
                }
                let a = self.lower(u)?;
                let num = self.make_ln(a, sign)?;
                let den = self.make_ln(RatExpr::from_i64(2)?, SignInfo::Positive)?;
                num.div(&den)
            }
            (Function::Log, [b, u]) => {
                let sb = self.sign_of(b);
                let su = self.sign_of(u);
                if !self.complex && (sb.is_nonpositive() || su.is_nonpositive()) {
                    return Err(if self.in_non_strict {
                        Abort::Arithmetic
                    } else {
                        Abort::EmptyDomain
                    });
                }
                let base = self.lower(b)?;
                let val = self.lower(u)?;
                let num = self.make_ln(val, su)?;
                let den = self.make_ln(base, sb)?;
                if den.is_zero() {
                    return Err(if self.in_non_strict {
                        Abort::Arithmetic
                    } else {
                        Abort::EmptyDomain
                    });
                }
                if !self.in_non_strict {
                    self.guards_nonzero.push(den.clone());
                }
                num.div(&den)
            }
            (Function::Sqrt, [u]) => {
                let a = self.lower(u)?;
                self.make_sqrt(a, u)
            }
            (Function::Cbrt, [u]) => {
                let a = self.lower(u)?;
                self.make_odd_root(a, 3)
            }
            (Function::Hypot, [a, b]) if !self.complex => {
                let la = self.lower(a)?;
                let lb = self.lower(b)?;
                let sum = la.powi(2)?.add(&lb.powi(2)?)?;
                self.make_root_nonneg(sum, 2)
            }
            (Function::Abs, [u]) if !self.complex => {
                let s = self.sign_of(u);
                let a = self.lower(u)?;
                if s.is_nonnegative() {
                    Ok(a)
                } else if s.is_nonpositive() {
                    a.neg()
                } else if let Some(r) = a.as_real_rat() {
                    Ok(RatExpr::from_rat(r.abs()?))
                } else {
                    wrap_kernel(Kernel::Opaque(OpaqueKey::Call(
                        Function::Abs as u8,
                        vec![a],
                    )))
                }
            }
            (Function::Sign, [u]) if !self.complex => {
                let s = self.sign_of(u);
                if s.is_positive() {
                    RatExpr::from_i64(1)
                } else if s.is_negative() {
                    RatExpr::from_i64(-1)
                } else {
                    let a = self.lower(u)?;
                    if let Some(r) = a.as_real_rat() {
                        RatExpr::from_i64(i64::from(r.sign()))
                    } else {
                        wrap_kernel(Kernel::Opaque(OpaqueKey::Call(
                            Function::Sign as u8,
                            vec![a],
                        )))
                    }
                }
            }
            (Function::Re, [u]) if !self.complex => self.lower(u),
            (Function::Conj, [u]) if !self.complex => self.lower(u),
            (Function::Im, [u]) if !self.complex => {
                let _ = self.lower(u)?;
                Ok(RatExpr::zero())
            }
            (Function::Arg, [u]) if !self.complex => {
                let s = self.sign_of(u);
                let a = self.lower(u)?;
                if a.is_zero() {
                    return Err(if self.in_non_strict {
                        Abort::Arithmetic
                    } else {
                        Abort::EmptyDomain
                    });
                }
                if !self.in_non_strict {
                    self.guards_nonzero.push(a.clone());
                }
                if s.is_positive() || a.as_real_rat().is_some_and(|r| r.sign() > 0) {
                    Ok(RatExpr::zero())
                } else if s.is_negative() || a.as_real_rat().is_some_and(|r| r.sign() < 0) {
                    match self.angle {
                        Angle::Radians => Ok(RatExpr::kernel(Kernel::Pi)),
                        Angle::Degrees => RatExpr::from_i64(180),
                    }
                } else {
                    wrap_kernel(Kernel::Opaque(OpaqueKey::Call(
                        Function::Arg as u8,
                        vec![a],
                    )))
                }
            }
            (Function::Asin, [u]) => self.lower_inverse_trig(Function::Asin, u),
            (Function::Acos, [u]) => self.lower_inverse_trig(Function::Acos, u),
            (Function::Atan, [u]) => self.lower_inverse_trig(Function::Atan, u),
            (Function::Midpoint, [a, b]) => {
                let la = self.lower(a)?;
                let lb = self.lower(b)?;
                la.add(&lb)?.div(&RatExpr::from_i64(2)?)
            }
            (Function::HypotSlope, [a, b, da, db]) if !self.complex => {
                let la = self.lower(a)?;
                let lb = self.lower(b)?;
                let lda = self.lower(da)?;
                let ldb = self.lower(db)?;
                let h = self.make_root_nonneg(la.powi(2)?.add(&lb.powi(2)?)?, 2)?;
                self.guards_nonzero.push(h.clone());
                la.mul(&lda)?.add(&lb.mul(&ldb)?)?.div(&h)
            }
            _ => {
                if matches!(function, Function::Min | Function::Max) {
                    // f64::min/max ignore NaN, so do not run domain-dropping rewrites on non-total
                    // arguments.
                    let all_safe = args.iter().all(|a| {
                        is_total_real_expr(a)
                            || (a.variables().is_empty() && a.outermost_index().is_none())
                    });
                    if !all_safe {
                        let key = call_raw_key(function, args)?;
                        return wrap_kernel(Kernel::Opaque(OpaqueKey::RawExpr(key)));
                    }
                }
                let was_non_strict = self.in_non_strict;
                if matches!(function, Function::Min | Function::Max) {
                    self.in_non_strict = true;
                }
                let mut lowered = Vec::with_capacity(args.len());
                for arg in args {
                    match self.lower(arg) {
                        Ok(v) => lowered.push(v),
                        Err(e) => {
                            self.in_non_strict = was_non_strict;
                            return Err(e);
                        }
                    }
                }
                self.in_non_strict = was_non_strict;
                if matches!(function, Function::Min | Function::Max)
                    && !self.complex
                    && !lowered.is_empty()
                {
                    if lowered.windows(2).all(|w| w[0] == w[1]) {
                        return Ok(lowered.swap_remove(0));
                    }
                    if let Some(rats) = lowered
                        .iter()
                        .map(RatExpr::as_real_rat)
                        .collect::<Option<Vec<_>>>()
                    {
                        let mut best_idx = 0;
                        for (idx, r) in rats.iter().enumerate().skip(1) {
                            let diff = r.sub(&rats[best_idx])?;
                            let better = if function == Function::Max {
                                diff.sign() > 0
                            } else {
                                diff.sign() < 0
                            };
                            if better {
                                best_idx = idx;
                            }
                        }
                        return Ok(lowered.swap_remove(best_idx));
                    }
                }
                wrap_kernel(Kernel::Opaque(OpaqueKey::Call(function as u8, lowered)))
            }
        }
    }

    fn lower_inverse_trig(&mut self, func: Function, arg: &Expr) -> EquivResult<RatExpr> {
        let a = self.lower(arg)?;
        let rad = if let Some(r) = a.as_real_rat() {
            match (func, r.as_small_rat()) {
                (Function::Asin, Some((0, 1))) | (Function::Atan, Some((0, 1))) => {
                    Some(RatExpr::zero())
                }
                (Function::Asin, Some((1, 1))) => {
                    Some(RatExpr::kernel(Kernel::Pi).div(&RatExpr::from_i64(2)?)?)
                }
                (Function::Asin, Some((-1, 1))) => {
                    Some(RatExpr::kernel(Kernel::Pi).div(&RatExpr::from_i64(-2)?)?)
                }
                (Function::Asin, Some((1, 2))) => {
                    Some(RatExpr::kernel(Kernel::Pi).div(&RatExpr::from_i64(6)?)?)
                }
                (Function::Asin, Some((-1, 2))) => {
                    Some(RatExpr::kernel(Kernel::Pi).div(&RatExpr::from_i64(-6)?)?)
                }
                (Function::Acos, Some((1, 1))) => Some(RatExpr::zero()),
                (Function::Acos, Some((0, 1))) => {
                    Some(RatExpr::kernel(Kernel::Pi).div(&RatExpr::from_i64(2)?)?)
                }
                (Function::Acos, Some((-1, 1))) => Some(RatExpr::kernel(Kernel::Pi)),
                (Function::Acos, Some((1, 2))) => {
                    Some(RatExpr::kernel(Kernel::Pi).div(&RatExpr::from_i64(3)?)?)
                }
                (Function::Acos, Some((-1, 2))) => Some(
                    RatExpr::from_i64(2)?
                        .mul(&RatExpr::kernel(Kernel::Pi))?
                        .div(&RatExpr::from_i64(3)?)?,
                ),
                (Function::Atan, Some((1, 1))) => {
                    Some(RatExpr::kernel(Kernel::Pi).div(&RatExpr::from_i64(4)?)?)
                }
                (Function::Atan, Some((-1, 1))) => {
                    Some(RatExpr::kernel(Kernel::Pi).div(&RatExpr::from_i64(-4)?)?)
                }
                _ => None,
            }
        } else {
            None
        };
        if let Some(exact_rad) = rad {
            return match self.angle {
                Angle::Radians => Ok(exact_rad),
                Angle::Degrees => exact_rad
                    .mul(&RatExpr::from_i64(180)?)?
                    .div(&RatExpr::kernel(Kernel::Pi)),
            };
        }
        wrap_kernel(Kernel::Opaque(OpaqueKey::Call(func as u8, vec![a])))
    }

    fn lower_radians(&mut self, expr: &Expr) -> EquivResult<RatExpr> {
        let a = self.lower(expr)?;
        match self.angle {
            Angle::Radians => Ok(a),
            Angle::Degrees => a
                .mul(&RatExpr::kernel(Kernel::Pi))?
                .div(&RatExpr::from_i64(180)?),
        }
    }

    fn trig_sin(&mut self, r: RatExpr) -> EquivResult<RatExpr> {
        let i = RatExpr::constant(GaussRat::imag_unit());
        let ir = i.mul(&r)?;
        let ep = self.make_exp(ir.clone())?;
        let em = self.make_exp(ir.neg()?)?;
        let two_i = RatExpr::constant(GaussRat {
            re: BigRat::zero(),
            im: BigRat::from_i64(2)?,
        });
        ep.sub(&em)?.div(&two_i)
    }

    fn trig_cos(&mut self, r: RatExpr) -> EquivResult<RatExpr> {
        let i = RatExpr::constant(GaussRat::imag_unit());
        let ir = i.mul(&r)?;
        let ep = self.make_exp(ir.clone())?;
        let em = self.make_exp(ir.neg()?)?;
        ep.add(&em)?.div(&RatExpr::from_i64(2)?)
    }

    /// Canonical `exp(arg)`: splits sums `exp(a + b) -> exp(a) * exp(b)`,
    /// evaluates `exp(i * q * pi)` via cyclotomics, and cancels `exp(c * ln(u))`
    /// in real mode.
    fn make_exp(&mut self, arg: RatExpr) -> EquivResult<RatExpr> {
        self.tick()?;
        if arg.is_zero() {
            return Ok(RatExpr::one());
        }
        // Split sum when `arg` has a constant denominator (a polynomial in kernels!).
        if let Some(den_c) = arg.den.as_constant().cloned() {
            if arg.num.terms.len() > 1 {
                let mut prod = RatExpr::one();
                for (mono, coeff) in &arg.num.terms {
                    let scaled = coeff.div(&den_c)?;
                    let mut single_poly = Poly::zero();
                    single_poly.terms.insert(mono.clone(), scaled);
                    let piece = self.make_exp_term(RatExpr {
                        num: single_poly,
                        den: Poly::one(),
                    })?;
                    prod = prod.mul(&piece)?;
                }
                return Ok(prod);
            }
        }
        self.make_exp_term(arg)
    }

    fn make_exp_term(&mut self, arg: RatExpr) -> EquivResult<RatExpr> {
        if arg.is_zero() {
            return Ok(RatExpr::one());
        }
        if arg.den.is_one() && arg.num.terms.len() == 1 {
            let (mono, coeff) = arg.num.terms.iter().next().unwrap();
            if mono.len() == 1 && mono.get(&Kernel::Pi) == Some(&1) && coeff.re.is_zero() {
                if let Some((p, q)) = coeff.im.as_small_rat() {
                    if let Ok(cyc) = exp_imag_pi_rational(p, q) {
                        return Ok(cyc);
                    }
                }
            }
            if !self.complex && mono.len() == 1 && coeff.is_real() {
                if let Some((Kernel::Ln(u), 1)) = mono.iter().next() {
                    if let Some((p, q)) = coeff.re.as_small_rat() {
                        if q == 1 && p.abs() <= i64::from(MAX_POLY_EXP) {
                            return u.powi(p as i32);
                        }
                        if (2..=4).contains(&q) && p.abs() <= 8 {
                            let root = self.make_root_nonneg((**u).clone(), q as u32)?;
                            return root.powi(p as i32);
                        }
                    }
                }
            }
            if let Some((q, base)) = split_rational_scalar(&arg)? {
                if let Some(k) = q.as_small_i64() {
                    if k.abs() > 1 && k.abs() <= i64::from(MAX_POLY_EXP) {
                        let unit = self.make_exp_term(base)?;
                        return unit.powi(k as i32);
                    }
                    if k == -1 {
                        return RatExpr::one().div(&self.make_exp_term(base)?);
                    }
                }
            }
        }
        wrap_kernel(Kernel::Exp(Box::new(arg)))
    }

    /// Canonical `ln(a)` (only applies product/power expansion in real mode!).
    fn make_ln(&mut self, a: RatExpr, sign: SignInfo) -> EquivResult<RatExpr> {
        self.tick()?;
        if a.is_zero() {
            return Err(if self.in_non_strict {
                Abort::Arithmetic
            } else {
                Abort::EmptyDomain
            });
        }
        if a == RatExpr::one() {
            return Ok(RatExpr::zero());
        }
        if self.complex {
            return wrap_kernel(Kernel::Ln(Box::new(a)));
        }
        if let Some(r) = a.as_real_rat() {
            if r.sign() <= 0 {
                return Err(if self.in_non_strict {
                    Abort::Arithmetic
                } else {
                    Abort::EmptyDomain
                });
            }
        }
        if a.den.is_one() && a.num.terms.len() == 1 {
            let (mono, coeff) = a.num.terms.iter().next().unwrap();
            if coeff.is_one() && mono.len() == 1 {
                if let Some((Kernel::Exp(u), e)) = mono.iter().next() {
                    if is_real_ratexpr(u) {
                        return u.mul(&RatExpr::from_i64(i64::from(*e))?);
                    }
                }
            }
        }
        if let Some(r) = a.as_real_rat() {
            if let Some((n, d)) = r.as_small_rat() {
                if n > 0 && d > 0 && (n as u64) <= MAX_FACTOR_INT && (d as u64) <= MAX_FACTOR_INT {
                    let mut sum = RatExpr::zero();
                    for (prime, exp) in factor_u64(n as u64) {
                        let term = RatExpr::from_i64(i64::from(exp))?.mul(&RatExpr::kernel(
                            Kernel::Ln(Box::new(RatExpr::from_i64(prime as i64)?)),
                        ))?;
                        sum = sum.add(&term)?;
                    }
                    for (prime, exp) in factor_u64(d as u64) {
                        let term = RatExpr::from_i64(i64::from(exp))?.mul(&RatExpr::kernel(
                            Kernel::Ln(Box::new(RatExpr::from_i64(prime as i64)?)),
                        ))?;
                        sum = sum.sub(&term)?;
                    }
                    return Ok(sum);
                }
            }
        }
        // Real mode: if `a` is a single monomial product `c * prod k_i^{e_i} / (c' * prod ...)`
        // where every factor is known positive (or even power of a nonzero real -> `e * ln(|k|)`), expand!
        if a.num.terms.len() == 1 && a.den.terms.len() == 1 {
            let (nm, nc) = a.num.terms.iter().next().unwrap();
            let (dm, dc) = a.den.terms.iter().next().unwrap();
            if nc.is_real() && dc.is_real() {
                let ratio = nc.re.div(&dc.re)?;
                if ratio.sign() > 0 && (!nm.is_empty() || !dm.is_empty()) {
                    let can_expand_kernel = |k: &Kernel, e: u32| -> Option<(RatExpr, i64)> {
                        if self.kernel_is_positive(k) {
                            return Some((RatExpr::kernel(k.clone()), i64::from(e)));
                        }
                        if e % 2 == 0 && self.kernel_is_real_nonzero(k) {
                            let abs_k = wrap_kernel(Kernel::Opaque(OpaqueKey::Call(
                                Function::Abs as u8,
                                vec![RatExpr::kernel(k.clone())],
                            )))
                            .ok()?;
                            return Some((abs_k, i64::from(e)));
                        }
                        None
                    };
                    let mut pieces: Vec<(RatExpr, i64)> = Vec::new();
                    let mut ok = true;
                    for (k, &e) in nm {
                        if let Some((base, exp)) = can_expand_kernel(k, e) {
                            pieces.push((base, exp));
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        for (k, &e) in dm {
                            if let Some((base, exp)) = can_expand_kernel(k, e) {
                                pieces.push((base, -exp));
                            } else {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok && (!pieces.is_empty() || !ratio.is_one()) {
                        let mut sum = if ratio.is_one() {
                            RatExpr::zero()
                        } else {
                            self.make_ln(RatExpr::from_rat(ratio), SignInfo::Positive)?
                        };
                        for (base, exp) in pieces {
                            let ln_b = if let Some(inner_root) = extract_root(&base) {
                                let (rb, r) = inner_root;
                                self.make_ln(rb, SignInfo::Positive)?
                                    .div(&RatExpr::from_i64(i64::from(r))?)?
                            } else if let Some(inner_exp) = extract_real_exp(&base) {
                                inner_exp
                            } else {
                                wrap_kernel(Kernel::Ln(Box::new(base)))?
                            };
                            sum = sum.add(&RatExpr::from_i64(exp)?.mul(&ln_b)?)?;
                        }
                        return Ok(sum);
                    }
                }
            }
        }
        let _ = sign;
        wrap_kernel(Kernel::Ln(Box::new(a)))
    }

    fn kernel_is_positive(&self, k: &Kernel) -> bool {
        match k {
            Kernel::Pi | Kernel::Phi => true,
            Kernel::Exp(u) => is_real_ratexpr(u),
            // An odd root of a signed base (e.g. `cbrt(x+1000)`) can be negative!
            Kernel::Root(base, r) => {
                *r % 2 == 0
                    || ratexpr_is_positive_const(base)
                    || self
                        .ratexpr_sign_on_interval(base)
                        .is_some_and(SignInfo::is_positive)
            }
            Kernel::Var(v) => {
                let var_expr = Expr::Variable(*v);
                self.sign_of(&var_expr).is_positive()
            }
            _ => false,
        }
    }

    fn kernel_is_real_nonzero(&self, k: &Kernel) -> bool {
        if self.kernel_is_positive(k) {
            return true;
        }
        match k {
            Kernel::Var(v) => {
                let var_expr = Expr::Variable(*v);
                self.sign_of(&var_expr).is_nonzero()
            }
            _ => false,
        }
    }

    fn make_pow(
        &mut self,
        base: RatExpr,
        exp: RatExpr,
        base_sign: SignInfo,
    ) -> EquivResult<RatExpr> {
        self.tick()?;
        if exp.is_zero() {
            return Ok(RatExpr::one());
        }
        if base == RatExpr::one() {
            return Ok(RatExpr::one());
        }
        if let Some(r) = exp.as_real_rat() {
            if let Some(k) = r.as_small_i64() {
                if let Some(base_rat) = base.as_real_rat() {
                    if k.abs() <= 1024 {
                        return match base_rat.powi(k as i32) {
                            Ok(v) => Ok(RatExpr::from_rat(v)),
                            Err(Abort::EmptyDomain) if self.in_non_strict => Err(Abort::Arithmetic),
                            Err(e) => Err(e),
                        };
                    }
                }
                if k.abs() <= i64::from(MAX_POLY_EXP) {
                    if k < 0 && !self.in_non_strict {
                        self.guards_nonzero.push(base.clone());
                    }
                    return base.powi(k as i32);
                }
            }
            if !self.complex && base_sign.is_nonnegative() {
                if let Some((p, q)) = r.as_small_rat() {
                    if (2..=6).contains(&q) && p.abs() <= 12 {
                        let root = self.make_root_nonneg(base, q as u32)?;
                        return root.powi(p as i32);
                    }
                }
            }
        }
        // In real mode with positive base: `a^b = exp(b * ln(a))`!
        // This unifies `2^(x+1) = 2*2^x`, `4^x = 2^(2x)`, `(a^b)^c = a^(b*c)`.
        if !self.complex && (base_sign.is_positive() || ratexpr_is_positive_const(&base)) {
            let ln_base = self.make_ln(base, SignInfo::Positive)?;
            return self.make_exp(exp.mul(&ln_base)?);
        }
        Err(Abort::Unsupported)
    }

    fn make_sqrt(&mut self, a: RatExpr, orig: &Expr) -> EquivResult<RatExpr> {
        if a.is_zero() {
            return Ok(RatExpr::zero());
        }
        if !self.complex {
            if self.sign_of(orig).is_negative() {
                return Err(if self.in_non_strict {
                    Abort::Arithmetic
                } else {
                    Abort::EmptyDomain
                });
            }
            if let Some(r) = a.as_real_rat() {
                if r.sign() < 0 {
                    return Err(if self.in_non_strict {
                        Abort::Arithmetic
                    } else {
                        Abort::EmptyDomain
                    });
                }
            }
            if let Some(root) = exact_poly_square_root(&a)? {
                if let Some(sign) = self.ratexpr_sign_on_interval(&root) {
                    if sign.is_nonnegative() {
                        return Ok(root);
                    }
                    if sign.is_nonpositive() {
                        return root.neg();
                    }
                }
                return wrap_kernel(Kernel::Opaque(OpaqueKey::Call(
                    Function::Abs as u8,
                    vec![root],
                )));
            }
            return self.make_root_nonneg(a, 2);
        }
        Err(Abort::Unsupported)
    }

    fn make_root_nonneg(&mut self, a: RatExpr, r: u32) -> EquivResult<RatExpr> {
        if a.is_zero() {
            return Ok(RatExpr::zero());
        }
        if a == RatExpr::one() {
            return Ok(RatExpr::one());
        }
        // Prime-factor positive rational constants: `sqrt(8) -> 2*Root(2, 2)`, `sqrt(3/2) -> Root(3,2)*Root(2,2)/2`.
        if let Some(rat) = a.as_real_rat() {
            if rat.sign() < 0 {
                return Err(Abort::Arithmetic);
            }
            if let Some((n, d)) = rat.as_small_rat() {
                if n > 0 && d > 0 && (n as u64) <= MAX_FACTOR_INT && (d as u64) <= MAX_FACTOR_INT {
                    let mut out = RatExpr::one();
                    for (prime, exp) in factor_u64(n as u64) {
                        let q = exp / r;
                        let rem = exp % r;
                        if q > 0 {
                            out = out.mul(&RatExpr::from_i64(prime as i64)?.powi(q as i32)?)?;
                        }
                        if rem > 0 {
                            let rk = RatExpr::kernel(Kernel::Root(
                                Box::new(RatExpr::from_i64(prime as i64)?),
                                r,
                            ));
                            out = out.mul(&rk.powi(rem as i32)?)?;
                        }
                    }
                    for (prime, exp) in factor_u64(d as u64) {
                        let q = exp / r;
                        let rem = exp % r;
                        if q > 0 {
                            out = out.div(&RatExpr::from_i64(prime as i64)?.powi(q as i32)?)?;
                        }
                        if rem > 0 {
                            let rk = RatExpr::kernel(Kernel::Root(
                                Box::new(RatExpr::from_i64(prime as i64)?),
                                r,
                            ));
                            out = out.div(&rk.powi(rem as i32)?)?;
                        }
                    }
                    return Ok(out);
                }
            }
        }
        wrap_kernel(Kernel::Root(Box::new(a), r))
    }

    fn make_odd_root(&mut self, a: RatExpr, r: u32) -> EquivResult<RatExpr> {
        if a.is_zero() {
            return Ok(RatExpr::zero());
        }
        if let Some(rat) = a.as_real_rat() {
            if rat.sign() < 0 {
                return self.make_root_nonneg(a.neg()?, r)?.neg();
            }
            return self.make_root_nonneg(a, r);
        }
        wrap_kernel(Kernel::Root(Box::new(a), r))
    }

    /// Check sign of a simple polynomial `RatExpr` in one variable on `assumptions.interval`
    /// using exact Sturm root counting (preferring exact rational endpoints when known).
    fn ratexpr_sign_on_interval(&self, expr: &RatExpr) -> Option<SignInfo> {
        if let Some(r) = expr.as_real_rat() {
            return Some(if r.sign() > 0 {
                SignInfo::Positive
            } else if r.sign() < 0 {
                SignInfo::Negative
            } else {
                SignInfo::NonNegative
            });
        }
        let (var, lo, hi) = self.assumptions.interval?;
        let lo_exact = self.assumptions.interval_exact.lo.as_deref();
        let hi_exact = self.assumptions.interval_exact.hi.as_deref();
        let (pn, pd) = ratexpr_to_univariate_poly(expr, var)?;
        // Verify neither numerator nor denominator has a root strictly inside `(lo, hi)`!
        let has_interior_root = |p: &Polynomial| -> Option<bool> {
            if p.is_constant() {
                return Some(false);
            }
            let sf = p.square_free().ok()?;
            let chain = sf.sturm().ok()?;
            let at_lo = if let Some((num, den)) = lo_exact {
                chain.at_rational(num, den).ok()?.variations
            } else if let Some(a) = lo {
                let pt = super::polynomial::Dyadic::from_f64(a).ok()?;
                chain.at(&pt).ok()?.variations
            } else {
                chain.at_infinity(false)
            };
            let at_hi = if let Some((num, den)) = hi_exact {
                let ep = chain.at_rational(num, den).ok()?;
                ep.variations + usize::from(ep.is_root)
            } else if let Some(b) = hi {
                let pt = super::polynomial::Dyadic::from_f64(b).ok()?;
                let ep = chain.at(&pt).ok()?;
                ep.variations + usize::from(ep.is_root)
            } else {
                chain.at_infinity(true)
            };
            Some(at_lo > at_hi)
        };
        if has_interior_root(&pn)? || has_interior_root(&pd)? {
            return None;
        }
        let (sn, sd) = match (lo_exact, hi_exact, lo, hi) {
            (Some((an, ad)), Some((bn, bd)), _, _) => {
                let num = an.mul(bd).ok()?.add(&bn.mul(ad).ok()?).ok()?;
                let den = ad.mul(bd).ok()?.shl(1).ok()?;
                (
                    pn.sign_at_rational(&num, &den).ok()?,
                    pd.sign_at_rational(&num, &den).ok()?,
                )
            }
            (Some((an, ad)), None, _, None) => {
                let num = an.add(ad).ok()?;
                (
                    pn.sign_at_rational(&num, ad).ok()?,
                    pd.sign_at_rational(&num, ad).ok()?,
                )
            }
            (None, Some((bn, bd)), None, _) => {
                let num = bn.sub(bd).ok()?;
                (
                    pn.sign_at_rational(&num, bd).ok()?,
                    pd.sign_at_rational(&num, bd).ok()?,
                )
            }
            _ => {
                let mid = match (lo, hi) {
                    (Some(a), Some(b)) => a * 0.5 + b * 0.5,
                    (Some(a), None) => {
                        let m = a + 1.0 + a.abs();
                        if m.is_finite() {
                            m
                        } else {
                            return None;
                        }
                    }
                    (None, Some(b)) => {
                        let m = b - 1.0 - b.abs();
                        if m.is_finite() {
                            m
                        } else {
                            return None;
                        }
                    }
                    (None, None) => 0.0,
                };
                let pt = super::polynomial::Dyadic::from_f64(mid).ok()?;
                (pn.sign_at(&pt).ok()?, pd.sign_at(&pt).ok()?)
            }
        };
        if sd == 0 {
            return None;
        }
        let s = sn * sd;
        Some(if s > 0 {
            SignInfo::Positive
        } else if s < 0 {
            SignInfo::Negative
        } else {
            SignInfo::NonNegative
        })
    }
}

/// Extract an exact reduced rational `(num, den)` (`den > 0`) from a constant rational `Expr`.
pub(crate) fn expr_to_exact_rat(expr: &Expr, angle: Angle) -> Option<ExactRat> {
    let empty = Assumptions::default();
    let mut lowerer = Lowerer::new(expr, None, angle, false, &empty);
    let lowered = lowerer.lower(expr).ok()?;
    let rat = lowered.as_real_rat()?;
    Some(Arc::new((
        rat.num.try_clone().ok()?,
        rat.den.try_clone().ok()?,
    )))
}

fn ratexpr_is_positive_const(expr: &RatExpr) -> bool {
    expr.as_real_rat().is_some_and(|r| r.sign() > 0)
}

fn is_real_ratexpr(expr: &RatExpr) -> bool {
    let poly_real = |p: &Poly| {
        p.terms
            .iter()
            .all(|(m, c)| c.is_real() && m.keys().all(|k| !matches!(k, Kernel::Zeta(_))))
    };
    poly_real(&expr.num) && poly_real(&expr.den)
}

fn extract_root(expr: &RatExpr) -> Option<(RatExpr, u32)> {
    if !expr.den.is_one() || expr.num.terms.len() != 1 {
        return None;
    }
    let (mono, coeff) = expr.num.terms.iter().next()?;
    if !coeff.is_one() || mono.len() != 1 {
        return None;
    }
    let (Kernel::Root(base, r), 1) = mono.iter().next()? else {
        return None;
    };
    Some(((**base).clone(), *r))
}

fn extract_real_exp(expr: &RatExpr) -> Option<RatExpr> {
    if !expr.den.is_one() || expr.num.terms.len() != 1 {
        return None;
    }
    let (mono, coeff) = expr.num.terms.iter().next()?;
    if !coeff.is_one() || mono.len() != 1 {
        return None;
    }
    let (Kernel::Exp(arg), 1) = mono.iter().next()? else {
        return None;
    };
    is_real_ratexpr(arg).then(|| (**arg).clone())
}

/// Factor a small positive integer `n <= MAX_FACTOR_INT` into `(prime, multiplicity)`.
fn factor_u64(mut n: u64) -> Vec<(u64, u32)> {
    let mut factors = Vec::new();
    let mut d = 2_u64;
    while d * d <= n {
        if n % d == 0 {
            let mut count = 0_u32;
            while n % d == 0 {
                n /= d;
                count += 1;
            }
            factors.push((d, count));
        }
        d += if d == 2 { 1 } else { 2 };
    }
    if n > 1 {
        factors.push((n, 1));
    }
    factors
}

/// Convert a real univariate `RatExpr` in `var` into `(num_poly, den_poly)` over `Int`.
fn ratexpr_to_univariate_poly(expr: &RatExpr, var: Var) -> Option<(Polynomial, Polynomial)> {
    let convert = |p: &Poly| -> Option<(Polynomial, Int)> {
        let mut max_deg = 0_usize;
        let mut lcm_den = Int::from_u64(1).ok()?;
        for (mono, c) in &p.terms {
            if !c.is_real() {
                return None;
            }
            if mono.len() > 1 {
                return None;
            }
            if let Some((k, &e)) = mono.iter().next() {
                if *k != Kernel::Var(var) || e > 12 {
                    return None;
                }
                max_deg = max_deg.max(e as usize);
            }
            let g = lcm_den.gcd(&c.re.den).ok()?;
            lcm_den = lcm_den.exact_div(&g).ok()?.mul(&c.re.den).ok()?;
        }
        let mut coeffs = Vec::with_capacity(max_deg + 1);
        for _ in 0..=max_deg {
            coeffs.push(Int::zero());
        }
        for (mono, c) in &p.terms {
            let deg = mono.values().next().copied().unwrap_or(0) as usize;
            let scale = lcm_den.exact_div(&c.re.den).ok()?;
            coeffs[deg] = c.re.num.mul(&scale).ok()?;
        }
        Some((Polynomial::new(coeffs), lcm_den))
    };
    let (pn, ln) = convert(&expr.num)?;
    let (pd, ld) = convert(&expr.den)?;
    Some((pn.scaled(&ld).ok()?, pd.scaled(&ln).ok()?))
}

/// Detect whether `expr` is an exact rational square `s^2` (supports both monomials
/// like `x^2` and univariate polynomials like `(1 - x^2)^2 / (1 + x^2)^2`).
fn exact_poly_square_root(expr: &RatExpr) -> EquivResult<Option<RatExpr>> {
    if expr.num.terms.len() == 1 && expr.den.terms.len() == 1 {
        let (nm, nc) = expr.num.terms.iter().next().unwrap();
        let (dm, dc) = expr.den.terms.iter().next().unwrap();
        if nc.is_real()
            && dc.is_real()
            && nc.re.sign() > 0
            && dc.re.sign() > 0
            && nm.values().all(|e| e % 2 == 0)
            && dm.values().all(|e| e % 2 == 0)
        {
            if let (Some(rn), Some(rd)) = (exact_rat_sqrt(&nc.re)?, exact_rat_sqrt(&dc.re)?) {
                let mut root_n = Poly::zero();
                let mut root_d = Poly::zero();
                let mut m1 = BTreeMap::new();
                for (k, &e) in nm {
                    m1.insert(k.clone(), e / 2);
                }
                let mut m2 = BTreeMap::new();
                for (k, &e) in dm {
                    m2.insert(k.clone(), e / 2);
                }
                root_n.terms.insert(m1, GaussRat::from_rat(rn));
                root_d.terms.insert(m2, GaussRat::from_rat(rd));
                return Ok(Some(RatExpr::canonical(root_n, root_d)?));
            }
        }
    }
    for var in [Var::X, Var::Y] {
        if let Some((pn, pd)) = ratexpr_to_univariate_poly(expr, var) {
            if let (Some(rn), Some(rd)) = (int_poly_sqrt(&pn)?, int_poly_sqrt(&pd)?) {
                let to_poly = |p: &Polynomial| -> EquivResult<Poly> {
                    let mut out = Poly::zero();
                    for (deg, coeff) in p.coeffs().iter().enumerate() {
                        if coeff.is_zero() {
                            continue;
                        }
                        let mut mono = BTreeMap::new();
                        if deg > 0 {
                            mono.insert(Kernel::Var(var), deg as u32);
                        }
                        out.add_term(
                            mono,
                            GaussRat::from_rat(BigRat::new(coeff.try_clone()?, Int::from_u64(1)?)?),
                        )?;
                    }
                    Ok(out)
                };
                return Ok(Some(RatExpr::canonical(to_poly(&rn)?, to_poly(&rd)?)?));
            }
        }
    }
    Ok(None)
}

fn exact_int_sqrt(n: &Int) -> EquivResult<Option<Int>> {
    if n.sign() < 0 {
        return Ok(None);
    }
    if n.is_zero() {
        return Ok(Some(Int::zero()));
    }
    let bits = n.bit_len()?;
    let mut x = Int::from_u64(1)?.shl(bits.div_ceil(2))?;
    loop {
        crate::work::checkpoint();
        let (q, _) = n.div_rem(&x)?;
        let next = x.add(&q)?.shr(1)?;
        if next.cmp(&x) != Ordering::Less {
            return Ok((x.mul(&x)? == *n).then_some(x));
        }
        x = next;
    }
}

fn exact_rat_sqrt(r: &BigRat) -> EquivResult<Option<BigRat>> {
    if r.sign() < 0 {
        return Ok(None);
    }
    let (Some(n), Some(d)) = (exact_int_sqrt(&r.num)?, exact_int_sqrt(&r.den)?) else {
        return Ok(None);
    };
    Ok(Some(BigRat::new(n, d)?))
}

/// Exact integer polynomial square root: returns `Some(q)` iff `q^2 == p`.
fn int_poly_sqrt(p: &Polynomial) -> EquivResult<Option<Polynomial>> {
    if p.is_zero() {
        return Ok(Some(Polynomial::zero()));
    }
    let deg = p.degree().unwrap_or(0);
    if deg % 2 != 0 {
        return Ok(None);
    }
    let half = deg / 2;
    let coeffs = p.coeffs();
    let Some(lead_sqrt) = exact_int_sqrt(&coeffs[deg])? else {
        return Ok(None);
    };
    let mut q = Vec::with_capacity(half + 1);
    for _ in 0..=half {
        q.push(Int::zero());
    }
    q[half] = lead_sqrt;
    let two_lead = q[half].shl(1)?;
    for k in (0..half).rev() {
        // Coefficient of x^(half + k) in q^2 is 2*q[half]*q[k] + sum_{i=k+1..half} q[i]*q[half+k-i].
        let mut sum = Int::zero();
        for i in (k + 1)..half {
            let j = half + k - i;
            if j < half {
                sum = sum.add(&q[i].mul(&q[j])?)?;
            }
        }
        let rem = coeffs[half + k].sub(&sum)?;
        let (quot, r) = rem.div_rem(&two_lead)?;
        if !r.is_zero() {
            return Ok(None);
        }
        q[k] = quot;
    }
    let candidate = Polynomial::new(q);
    let sq = candidate.mul(&candidate)?;
    Ok((sq == *p).then_some(candidate))
}

/// Collect strict NaN-propagating domain facts from `expr` (never crossing `min`,
/// `max`, `Power` with constant `0`/`1`, `Series`, or `Flow`).
fn collect_strict_domain_facts(
    expr: &Expr,
    positive: &mut Vec<Expr>,
    nonneg: &mut Vec<Expr>,
    nonzero: &mut Vec<Expr>,
) {
    crate::work::grow(|| {
        crate::work::checkpoint();
        let push_unique = |list: &mut Vec<Expr>, item: &Expr| {
            if !list.iter().any(|e| e == item) {
                list.push(item.clone());
            }
        };
        match expr {
            Expr::Negate(inner) => collect_strict_domain_facts(inner, positive, nonneg, nonzero),
            Expr::Binary { op, left, right } => match op {
                BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply => {
                    collect_strict_domain_facts(left, positive, nonneg, nonzero);
                    collect_strict_domain_facts(right, positive, nonneg, nonzero);
                }
                BinaryOp::Divide => {
                    push_unique(nonzero, right);
                    collect_strict_domain_facts(left, positive, nonneg, nonzero);
                    collect_strict_domain_facts(right, positive, nonneg, nonzero);
                }
                BinaryOp::Power | BinaryOp::OddRootPower { .. } => {
                    // IEEE powf has 1^NaN = 1 and NaN^0 = 1, so only extract domain facts when the
                    // other operand cannot override NaN.
                    if is_provably_nonzero_const(right) {
                        collect_strict_domain_facts(left, positive, nonneg, nonzero);
                    }
                    if is_provably_non_one_const(left) {
                        collect_strict_domain_facts(right, positive, nonneg, nonzero);
                    }
                }
                BinaryOp::Remainder => {}
            },
            Expr::Call {
                function,
                arguments,
            } => {
                if matches!(function, Function::Min | Function::Max) {
                    return;
                }
                match (function, arguments.as_slice()) {
                    (Function::Ln | Function::Log | Function::Log2, [u]) => {
                        push_unique(positive, u);
                        extract_positive_consequences(u, nonzero);
                    }
                    (Function::Log, [b, u]) => {
                        push_unique(positive, b);
                        push_unique(positive, u);
                        extract_positive_consequences(u, nonzero);
                    }
                    (Function::Sqrt, [u]) => {
                        push_unique(nonneg, u);
                    }
                    _ => {}
                }
                for arg in arguments {
                    collect_strict_domain_facts(arg, positive, nonneg, nonzero);
                }
            }
            _ => {}
        }
    });
}

fn extract_positive_consequences(u: &Expr, nonzero: &mut Vec<Expr>) {
    // If `v^(2k) > 0` or `abs(v) > 0`, then `v != 0`.
    match u {
        Expr::Binary {
            op: BinaryOp::Power,
            left,
            right,
        } => {
            if let Expr::Number(e) = right.as_ref() {
                if e.is_finite()
                    && e.fract() == 0.0
                    && (*e as i64) % 2 == 0
                    && *e > 0.0
                    && !nonzero.iter().any(|x| x == left.as_ref())
                {
                    nonzero.push((**left).clone());
                }
            }
        }
        Expr::Call {
            function: Function::Abs,
            arguments,
        } if arguments.len() == 1 && !nonzero.iter().any(|x| x == &arguments[0]) => {
            nonzero.push(arguments[0].clone());
        }
        _ => {}
    }
}

/// Prove algebraic equivalence `left = right` (or `left = 0` when `right` is `None`)
/// under `assumptions` (without differentiation).
pub(crate) fn prove_algebraic(
    left: &Expr,
    right: Option<&Expr>,
    angle: Angle,
    complex: bool,
    assumptions: &Assumptions,
) -> EquivVerdict {
    prove_algebraic_depth(left, right, angle, complex, assumptions, 0)
}

fn prove_algebraic_depth(
    left: &Expr,
    right: Option<&Expr>,
    angle: Angle,
    complex: bool,
    assumptions: &Assumptions,
    square_depth: usize,
) -> EquivVerdict {
    let mut lowerer = Lowerer::new(left, right, angle, complex, assumptions);
    let l = match lowerer.lower(left) {
        Ok(v) => v,
        Err(Abort::EmptyDomain) => return EquivVerdict::EmptyDomain,
        Err(_) => return EquivVerdict::Inconclusive,
    };
    let r = match right {
        Some(expr) => match lowerer.lower(expr) {
            Ok(v) => v,
            Err(Abort::EmptyDomain) => return EquivVerdict::EmptyDomain,
            Err(_) => return EquivVerdict::Inconclusive,
        },
        None => RatExpr::zero(),
    };
    // Any denominator guard that is identically zero empties the domain!
    for guard in &lowerer.guards_nonzero {
        match poly_reduces_to_zero(&guard.num) {
            Ok(true) => return EquivVerdict::EmptyDomain,
            Ok(false) => {}
            Err(_) => return EquivVerdict::Inconclusive,
        }
    }
    let Ok(diff) = l.sub(&r) else {
        return EquivVerdict::Inconclusive;
    };
    match poly_reduces_to_zero(&diff.num) {
        Ok(true) => return EquivVerdict::ProvenEqual,
        Ok(false) => {}
        Err(_) => return EquivVerdict::Inconclusive,
    }
    // Check if `diff.num` is proven never zero (a nonzero constant or a pure
    // product of always-nonzero kernels like `exp(...)`, `pi`, `phi` — e.g.
    // `tanh(100) - 1 = -2 / (e^200 + 1)` or `e^x = 0`).
    if let Ok(unified_num) = unify_exp_and_algebraic_kernels(&diff.num) {
        if is_provably_nonzero_poly(&unified_num) {
            return EquivVerdict::ProvenUnequal;
        }
    }
    // Nested-radical squaring (`A = B  <=>  A^2 = B^2` when both sides have matching sign).
    if !complex && square_depth < 2 {
        if let Some(right_expr) = right {
            if contains_sqrt(left) || contains_sqrt(right_expr) {
                let sl = lowerer.sign_of(left);
                let sr = lowerer.sign_of(right_expr);
                let same_sign = (sl.is_nonnegative() && sr.is_nonnegative())
                    || (sl.is_nonpositive() && sr.is_nonpositive());
                if same_sign {
                    let sq_left = Expr::Binary {
                        op: BinaryOp::Power,
                        left: Box::new(left.clone()),
                        right: Box::new(Expr::Number(2.0)),
                    };
                    let sq_right = Expr::Binary {
                        op: BinaryOp::Power,
                        left: Box::new(right_expr.clone()),
                        right: Box::new(Expr::Number(2.0)),
                    };
                    let verdict = prove_algebraic_depth(
                        &sq_left,
                        Some(&sq_right),
                        angle,
                        false,
                        assumptions,
                        square_depth + 1,
                    );
                    if matches!(
                        verdict,
                        EquivVerdict::ProvenEqual | EquivVerdict::ProvenUnequal
                    ) {
                        return verdict;
                    }
                }
            }
        }
    }
    EquivVerdict::Inconclusive
}

fn contains_sqrt(expr: &Expr) -> bool {
    crate::work::grow(|| match expr {
        Expr::Call {
            function: Function::Sqrt,
            ..
        } => true,
        Expr::Negate(inner) | Expr::Factorial(inner) => contains_sqrt(inner),
        Expr::Binary { left, right, .. } => contains_sqrt(left) || contains_sqrt(right),
        Expr::Call { arguments, .. } => arguments.iter().any(contains_sqrt),
        _ => false,
    })
}

/// Whether `expr` is differentiable everywhere on a singularity-free open interval
/// (no piecewise jumps, discrete ops, flows, or non-integral series).
fn is_smooth_differentiable(expr: &Expr) -> bool {
    crate::work::grow(|| {
        crate::work::checkpoint();
        match expr {
            Expr::Number(_)
            | Expr::Decimal { .. }
            | Expr::Constant(_)
            | Expr::Variable(_)
            | Expr::Index(_)
            | Expr::AngleUnit
            | Expr::Imaginary => true,
            Expr::Negate(inner) => is_smooth_differentiable(inner),
            Expr::Factorial(_) | Expr::Flow(_) => false,
            Expr::Binary { op, left, right } => {
                !matches!(op, BinaryOp::Remainder)
                    && is_smooth_differentiable(left)
                    && is_smooth_differentiable(right)
            }
            Expr::Series {
                kind: Series::Integral,
                term,
                from,
                to,
                ..
            } => {
                is_smooth_differentiable(term)
                    && is_smooth_differentiable(from)
                    && is_smooth_differentiable(to)
            }
            Expr::Series { .. } => false,
            Expr::Call {
                function,
                arguments,
            } => {
                matches!(
                    function,
                    Function::Sin
                        | Function::Cos
                        | Function::Tan
                        | Function::Asin
                        | Function::Acos
                        | Function::Atan
                        | Function::Sinh
                        | Function::Cosh
                        | Function::Tanh
                        | Function::Exp
                        | Function::Ln
                        | Function::Log
                        | Function::Log2
                        | Function::Sqrt
                        | Function::Cbrt
                        | Function::Hypot
                        | Function::Re
                        | Function::Im
                        | Function::Conj
                ) && arguments.iter().all(is_smooth_differentiable)
            }
        }
    })
}

/// Collect constant bounds of `int(term, u, from, to)` to use as ideal check points
/// (evaluating `int(..., c, x)` at `x = c` collapses the integral to exact `0`!).
fn collect_integral_bounds(expr: &Expr, out: &mut Vec<Expr>) {
    crate::work::grow(|| match expr {
        Expr::Series {
            kind: Series::Integral,
            term,
            from,
            to,
            ..
        } => {
            if from.variables().is_empty() && from.outermost_index().is_none() {
                out.push((**from).clone());
            }
            if to.variables().is_empty() && to.outermost_index().is_none() {
                out.push((**to).clone());
            }
            collect_integral_bounds(term, out);
        }
        Expr::Negate(inner) => collect_integral_bounds(inner, out),
        Expr::Binary { left, right, .. } => {
            collect_integral_bounds(left, out);
            collect_integral_bounds(right, out);
        }
        Expr::Call { arguments, .. } => {
            for arg in arguments {
                collect_integral_bounds(arg, out);
            }
        }
        _ => {}
    });
}

/// Calculus-based prover on a **connected, singularity-free** open interval `I = (lo, hi)`:
/// proves `h(x) == 0` on `I` iff `h'(x) == 0` on `I` AND `h(x_0) == 0` at one interior point
/// `x_0 in I`; proves `h(x) != 0` on `I` when `h'(x) == 0` on `I` and `h(x_0) != 0`!
pub(crate) fn prove_on_connected_interval(
    left: &Expr,
    right: Option<&Expr>,
    var: Var,
    lo: Option<f64>,
    hi: Option<f64>,
    angle: Angle,
    assumptions: &Assumptions,
) -> EquivVerdict {
    let direct = prove_algebraic(left, right, angle, false, assumptions);
    if direct != EquivVerdict::Inconclusive {
        return direct;
    }
    if !is_smooth_differentiable(left)
        || right.is_some_and(|r| !is_smooth_differentiable(r))
        || has_unsplit_singularity(left, var)
        || right.is_some_and(|r| has_unsplit_singularity(r, var))
    {
        return EquivVerdict::Inconclusive;
    }
    let diff_expr = match right {
        Some(r) => Expr::Binary {
            op: BinaryOp::Subtract,
            left: Box::new(left.clone()),
            right: Box::new(r.clone()),
        },
        None => left.clone(),
    };
    let Ok(deriv) = derive::derivative(&diff_expr, By::Axis(var)) else {
        return EquivVerdict::Inconclusive;
    };
    let mut deriv_assumptions = assumptions.clone();
    if deriv_assumptions.interval.is_none() {
        deriv_assumptions.interval = Some((var, lo, hi));
    }
    let mut deriv_lowerer = Lowerer::new(&deriv, None, angle, false, &deriv_assumptions);
    let Ok(d_rat) = deriv_lowerer.lower(&deriv) else {
        return EquivVerdict::Inconclusive;
    };
    if !matches!(poly_reduces_to_zero(&d_rat.num), Ok(true)) {
        return EquivVerdict::Inconclusive;
    }
    // Verify the domain of `deriv` AND of the original sides has NO interior poles or
    // even-root branch points inside `(lo, hi)`.
    for guard in &deriv_lowerer.guards_nonzero {
        if guard_depends_on_var(guard, var) && !deriv_lowerer.guard_nonzero_on_interval(guard, var)
        {
            return EquivVerdict::Inconclusive;
        }
    }
    if !deriv_lowerer.roots_strictly_positive_on_interval(&d_rat, var) {
        return EquivVerdict::Inconclusive;
    }
    let mut orig_lowerer = Lowerer::new(left, right, angle, false, &deriv_assumptions);
    match orig_lowerer.lower(left) {
        Ok(l_rat) => {
            if !orig_lowerer.roots_strictly_positive_on_interval(&l_rat, var) {
                return EquivVerdict::Inconclusive;
            }
        }
        Err(Abort::EmptyDomain) => return EquivVerdict::EmptyDomain,
        Err(_) => {
            if has_var_radical_or_frac_power(left, var) {
                return EquivVerdict::Inconclusive;
            }
        }
    }
    if let Some(r_expr) = right {
        match orig_lowerer.lower(r_expr) {
            Ok(r_rat) => {
                if !orig_lowerer.roots_strictly_positive_on_interval(&r_rat, var) {
                    return EquivVerdict::Inconclusive;
                }
            }
            Err(Abort::EmptyDomain) => return EquivVerdict::EmptyDomain,
            Err(_) => {
                if has_var_radical_or_frac_power(r_expr, var) {
                    return EquivVerdict::Inconclusive;
                }
            }
        }
    }
    for guard in &orig_lowerer.guards_nonzero {
        if guard_depends_on_var(guard, var) && !orig_lowerer.guard_nonzero_on_interval(guard, var) {
            return EquivVerdict::Inconclusive;
        }
    }
    // `h'(x) == 0` on the connected interval `(lo, hi)`! So `h` is CONSTANT on `(lo, hi)`.
    // Pick a clean interior point `x_0` (preferring integral bounds, then 0, 1, -1, midpoint).
    let mut candidates: Vec<Expr> = Vec::new();
    collect_integral_bounds(&diff_expr, &mut candidates);
    for v in [0.0, 1.0, -1.0, 0.5, -0.5, 2.0, -2.0] {
        candidates.push(Expr::Number(v));
    }
    if let (Some(a), Some(b)) = (lo, hi) {
        if a.is_finite() && b.is_finite() && a < b {
            candidates.push(Expr::Number(a * 0.5 + b * 0.5));
        }
    } else if let Some(a) = lo {
        let m = a + 1.0 + a.abs();
        if m.is_finite() {
            candidates.push(Expr::Number(m));
        }
    } else if let Some(b) = hi {
        let m = b - 1.0 - b.abs();
        if m.is_finite() {
            candidates.push(Expr::Number(m));
        }
    }

    for pt_expr in candidates {
        let val = crate::exact::value(&pt_expr, angle);
        if !val.is_finite() {
            continue;
        }
        if lo.is_some_and(|a| val <= a) || hi.is_some_and(|b| val >= b) {
            continue;
        }
        let mut allowance = 40_000;
        let Some(sub_left) = derive::substitute_within(
            left,
            By::Axis(var),
            &pt_expr,
            Substitution {
                source_depth: 0,
                destination_depth: 0,
                eliminated: None,
            },
            &mut allowance,
        ) else {
            continue;
        };
        let sub_right = match right {
            Some(r) => {
                let Some(sr) = derive::substitute_within(
                    r,
                    By::Axis(var),
                    &pt_expr,
                    Substitution {
                        source_depth: 0,
                        destination_depth: 0,
                        eliminated: None,
                    },
                    &mut allowance,
                ) else {
                    continue;
                };
                Some(sr)
            }
            None => None,
        };
        let empty = Assumptions::default();
        match prove_algebraic(&sub_left, sub_right.as_ref(), angle, false, &empty) {
            EquivVerdict::ProvenEqual => return EquivVerdict::ProvenEqual,
            EquivVerdict::ProvenUnequal => return EquivVerdict::ProvenUnequal,
            // An undefined single anchor point does not prove the whole interval is empty.
            EquivVerdict::EmptyDomain => continue,
            EquivVerdict::Inconclusive => {
                // Fall back to high-precision ball check at this constant point:
                // if strictly disjoint, `h` is a proven nonzero constant on the whole interval!
                let zero_expr = Expr::Number(0.0);
                let rhs = sub_right.as_ref().unwrap_or(&zero_expr);
                if super::ball::compare_constant_real(&sub_left, rhs, angle)
                    == super::ball::BallComparison::Disjoint
                {
                    return EquivVerdict::ProvenUnequal;
                }
            }
        }
    }
    EquivVerdict::Inconclusive
}

/// If `left - right` is smooth on the connected open interval `(lo, hi)` and its
/// derivative simplifies to a univariate rational function with strictly constant
/// sign (`Positive` or `Negative`) on `(lo, hi)`, return that sign.
pub(crate) fn derivative_strict_sign_on_interval(
    left: &Expr,
    right: Option<&Expr>,
    var: Var,
    angle: Angle,
    assumptions: &Assumptions,
) -> Option<SignInfo> {
    if !is_smooth_differentiable(left)
        || right.is_some_and(|r| !is_smooth_differentiable(r))
        || has_unsplit_singularity(left, var)
        || right.is_some_and(|r| has_unsplit_singularity(r, var))
    {
        return None;
    }
    let diff_expr = match right {
        Some(r) => Expr::Binary {
            op: BinaryOp::Subtract,
            left: Box::new(left.clone()),
            right: Box::new(r.clone()),
        },
        None => left.clone(),
    };
    let deriv = derive::derivative(&diff_expr, By::Axis(var)).ok()?;
    let mut lowerer = Lowerer::new(&deriv, None, angle, false, assumptions);
    let d_rat = lowerer.lower(&deriv).ok()?;
    let sign = lowerer.ratexpr_sign_on_interval(&d_rat)?;
    (sign.is_positive() || sign.is_negative()).then_some(sign)
}

/// Global 1D/2D equivalence prover: algebraic canonicalization, plus derivative
/// proving when the expression is globally smooth without interior singularities.
pub(crate) fn prove_global(
    left: &Expr,
    right: Option<&Expr>,
    angle: Angle,
    complex: bool,
) -> EquivVerdict {
    let empty = Assumptions::default();
    let direct = prove_algebraic(left, right, angle, complex, &empty);
    if direct != EquivVerdict::Inconclusive {
        return direct;
    }
    if complex {
        return EquivVerdict::Inconclusive;
    }
    let no_splits = !super::interval::has_splitting_construct(left)
        && !right.is_some_and(super::interval::has_splitting_construct)
        && !has_tan(left)
        && !right.is_some_and(has_tan);
    if !no_splits {
        return EquivVerdict::Inconclusive;
    }
    let vars = left
        .variables()
        .union(right.map_or(crate::expr::Variables::NONE, Expr::variables));
    if let Some(var) = vars.single() {
        return prove_on_connected_interval(left, right, var, None, None, angle, &empty);
    }
    if vars.count() == 2
        && is_smooth_differentiable(left)
        && !right.is_some_and(|r| !is_smooth_differentiable(r))
    {
        let diff_expr = match right {
            Some(r) => Expr::Binary {
                op: BinaryOp::Subtract,
                left: Box::new(left.clone()),
                right: Box::new(r.clone()),
            },
            None => left.clone(),
        };
        let (Ok(dx), Ok(dy)) = (
            derive::derivative(&diff_expr, By::Axis(Var::X)),
            derive::derivative(&diff_expr, By::Axis(Var::Y)),
        ) else {
            return EquivVerdict::Inconclusive;
        };
        if prove_algebraic(&dx, None, angle, false, &empty) == EquivVerdict::ProvenEqual
            && prove_algebraic(&dy, None, angle, false, &empty) == EquivVerdict::ProvenEqual
        {
            for (xv, yv) in [(0.0, 0.0), (1.0, 1.0)] {
                let mut allowance = 40_000;
                let sub = |expr: &Expr, allowance: &mut usize| -> Option<Expr> {
                    let s1 = derive::substitute_within(
                        expr,
                        By::Axis(Var::X),
                        &Expr::Number(xv),
                        Substitution {
                            source_depth: 0,
                            destination_depth: 0,
                            eliminated: None,
                        },
                        allowance,
                    )?;
                    derive::substitute_within(
                        &s1,
                        By::Axis(Var::Y),
                        &Expr::Number(yv),
                        Substitution {
                            source_depth: 0,
                            destination_depth: 0,
                            eliminated: None,
                        },
                        allowance,
                    )
                };
                let Some(sl) = sub(left, &mut allowance) else {
                    continue;
                };
                let sr = match right {
                    Some(r) => match sub(r, &mut allowance) {
                        Some(v) => Some(v),
                        None => continue,
                    },
                    None => None,
                };
                let verdict = prove_algebraic(&sl, sr.as_ref(), angle, false, &empty);
                if matches!(
                    verdict,
                    EquivVerdict::ProvenEqual | EquivVerdict::ProvenUnequal
                ) {
                    return verdict;
                }
            }
        }
    }
    EquivVerdict::Inconclusive
}

/// Whether `expr` lowers over exact rationals with no variable-dependent guards
/// to a non-constant univariate linear polynomial `a * var + b` (`a != 0`) with
/// constant nonzero denominator (so it has exactly one real root and no poles).
pub(crate) fn is_exact_univariate_linear(expr: &Expr, var: Var, angle: Angle) -> bool {
    let empty = Assumptions::default();
    let mut lowerer = Lowerer::new(expr, None, angle, false, &empty);
    let Ok(rat) = lowerer.lower(expr) else {
        return false;
    };
    if lowerer
        .guards_nonzero
        .iter()
        .any(|g| guard_depends_on_var(g, var) || poly_reduces_to_zero(&g.num).unwrap_or(true))
    {
        return false;
    }
    if poly_depends_on_var(&rat.den, var) || !is_provably_nonzero_poly(&rat.den) {
        return false;
    }
    let mut has_linear = false;
    for (mono, coeff) in &rat.num.terms {
        if coeff.is_zero() || mono.is_empty() {
            continue;
        }
        if mono.len() == 1 && mono.get(&Kernel::Var(var)) == Some(&1) {
            has_linear = true;
        } else {
            return false;
        }
    }
    has_linear
}

fn poly_kernel_depth(p: &Poly) -> usize {
    crate::work::grow(|| {
        let mut best = 0;
        for mono in p.terms.keys() {
            for k in mono.keys() {
                best = best.max(kernel_depth(k));
            }
        }
        best
    })
}

fn ratexpr_kernel_depth(r: &RatExpr) -> usize {
    poly_kernel_depth(&r.num).max(poly_kernel_depth(&r.den))
}

fn kernel_depth(k: &Kernel) -> usize {
    crate::work::grow(|| match k {
        Kernel::Var(_) | Kernel::Pi | Kernel::Phi | Kernel::Zeta(_) => 0,
        Kernel::Exp(u) | Kernel::Ln(u) | Kernel::Root(u, _) => 1 + ratexpr_kernel_depth(u),
        Kernel::Opaque(OpaqueKey::Call(_, args)) => {
            1 + args.iter().map(ratexpr_kernel_depth).max().unwrap_or(0)
        }
        Kernel::Opaque(OpaqueKey::RawExpr(_)) => 0,
    })
}

fn wrap_kernel(k: Kernel) -> EquivResult<RatExpr> {
    if kernel_depth(&k) > MAX_KERNEL_DEPTH {
        return Err(Abort::Budget);
    }
    Ok(RatExpr::kernel(k))
}

/// Build a canonical string fingerprint for an opaque `Expr` using guarded stack
/// recursion and a strict node cap so deeply nested ASTs can never overflow the stack.
fn expr_raw_key(expr: &Expr) -> EquivResult<String> {
    const MAX_RAW_NODES: usize = 256;
    let mut out = String::new();
    let mut budget = MAX_RAW_NODES;
    write_expr_raw_key(expr, &mut out, &mut budget)?;
    Ok(out)
}

fn call_raw_key(function: Function, args: &[Expr]) -> EquivResult<String> {
    const MAX_RAW_NODES: usize = 256;
    let mut out = format!("C{}(", function as u8);
    let mut budget = MAX_RAW_NODES;
    for (idx, arg) in args.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        write_expr_raw_key(arg, &mut out, &mut budget)?;
    }
    out.push(')');
    Ok(out)
}

fn write_expr_raw_key(expr: &Expr, out: &mut String, budget: &mut usize) -> EquivResult<()> {
    use std::fmt::Write;
    if *budget == 0 {
        return Err(Abort::Budget);
    }
    *budget -= 1;
    crate::work::grow(|| match expr {
        Expr::Number(v) => {
            let _ = write!(out, "N{:x}", v.to_bits());
            Ok(())
        }
        Expr::Decimal { digits, exp10, .. } => {
            let _ = write!(out, "D{digits}e{exp10}");
            Ok(())
        }
        Expr::Constant(c) => {
            let _ = write!(out, "K{}", *c as u8);
            Ok(())
        }
        Expr::Variable(v) => {
            let _ = write!(out, "V{}", *v as u8);
            Ok(())
        }
        Expr::Index(slot) => {
            let _ = write!(out, "I{slot}");
            Ok(())
        }
        Expr::AngleUnit => {
            out.push('A');
            Ok(())
        }
        Expr::Imaginary => {
            out.push('J');
            Ok(())
        }
        Expr::Negate(inner) => {
            out.push_str("-(");
            write_expr_raw_key(inner, out, budget)?;
            out.push(')');
            Ok(())
        }
        Expr::Factorial(inner) => {
            out.push_str("!(");
            write_expr_raw_key(inner, out, budget)?;
            out.push(')');
            Ok(())
        }
        Expr::Binary { op, left, right } => {
            let tag = match op {
                BinaryOp::Add => "+",
                BinaryOp::Subtract => "-",
                BinaryOp::Multiply => "*",
                BinaryOp::Divide => "/",
                BinaryOp::Power => "^",
                BinaryOp::OddRootPower {
                    odd_numerator: true,
                } => "^o1",
                BinaryOp::OddRootPower {
                    odd_numerator: false,
                } => "^o0",
                BinaryOp::Remainder => "%",
            };
            let _ = write!(out, "B{tag}(");
            write_expr_raw_key(left, out, budget)?;
            out.push(',');
            write_expr_raw_key(right, out, budget)?;
            out.push(')');
            Ok(())
        }
        Expr::Call {
            function,
            arguments,
        } => {
            let _ = write!(out, "C{}(", *function as u8);
            for (idx, arg) in arguments.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_expr_raw_key(arg, out, budget)?;
            }
            out.push(')');
            Ok(())
        }
        Expr::Series {
            kind,
            slot,
            term,
            from,
            to,
        } => {
            let _ = write!(out, "S{}:{slot}(", *kind as u8);
            write_expr_raw_key(term, out, budget)?;
            out.push(',');
            write_expr_raw_key(from, out, budget)?;
            out.push(',');
            write_expr_raw_key(to, out, budget)?;
            out.push(')');
            Ok(())
        }
        Expr::Flow(flow) => {
            let _ = write!(out, "F{}:{}(", flow.motion as u8, flow.slot);
            for (idx, part) in flow.parts().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_expr_raw_key(part, out, budget)?;
            }
            out.push(')');
            Ok(())
        }
    })
}

/// Whether `poly` is provably never zero over all defined inputs (a nonzero
/// scalar constant or a single monomial whose factors are always nonzero).
fn is_provably_nonzero_poly(poly: &Poly) -> bool {
    if poly.terms.len() != 1 {
        return false;
    }
    let (mono, coeff) = poly.terms.iter().next().unwrap();
    if coeff.is_zero() {
        return false;
    }
    mono.keys()
        .all(|k| matches!(k, Kernel::Exp(_) | Kernel::Pi | Kernel::Phi))
}

/// Whether `expr` is provably total on `R` (cannot produce `NaN` for finite real
/// inputs), used to prevent domain-dropping rewrites inside NaN-ignoring `min`/`max`.
fn is_total_real_expr(expr: &Expr) -> bool {
    crate::work::grow(|| match expr {
        Expr::Number(v) | Expr::Decimal { value: v, .. } => v.is_finite(),
        Expr::Constant(_) | Expr::Variable(_) | Expr::AngleUnit => true,
        Expr::Negate(inner) => is_total_real_expr(inner),
        Expr::Binary { op, left, right } => match op {
            BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply => {
                is_total_real_expr(left) && is_total_real_expr(right)
            }
            BinaryOp::Divide => {
                is_total_real_expr(left)
                    && is_total_real_expr(right)
                    && is_provably_nonzero_const(right)
            }
            BinaryOp::Power => {
                is_total_real_expr(left)
                    && matches!(
                        right.as_ref(),
                        Expr::Number(e) if e.is_finite() && *e >= 0.0 && e.fract() == 0.0 && *e <= 100.0
                    )
            }
            _ => false,
        },
        Expr::Call {
            function,
            arguments,
        } => {
            matches!(
                function,
                Function::Sin
                    | Function::Cos
                    | Function::Atan
                    | Function::Sinh
                    | Function::Cosh
                    | Function::Tanh
                    | Function::Exp
                    | Function::Cbrt
                    | Function::Abs
                    | Function::Hypot
            ) && arguments.iter().all(is_total_real_expr)
        }
        _ => false,
    })
}

fn is_provably_nonzero_const(expr: &Expr) -> bool {
    match expr {
        Expr::Number(v) | Expr::Decimal { value: v, .. } => v.is_finite() && *v != 0.0,
        Expr::Constant(_) | Expr::AngleUnit => true,
        Expr::Negate(inner) => is_provably_nonzero_const(inner),
        _ => false,
    }
}

fn is_provably_non_one_const(expr: &Expr) -> bool {
    match expr {
        Expr::Number(v) => v.is_finite() && *v != 1.0,
        Expr::Decimal { digits, exp10, .. } => !(digits.as_ref() == "1" && *exp10 == 0),
        Expr::Constant(_) => true,
        Expr::Negate(inner) => match inner.as_ref() {
            Expr::Number(v) => v.is_finite() && *v != -1.0,
            Expr::Decimal { .. } | Expr::Constant(_) => true,
            _ => false,
        },
        _ => false,
    }
}

fn poly_depends_on_var(poly: &Poly, var: Var) -> bool {
    poly.terms.keys().any(|mono| {
        mono.keys().any(|k| match k {
            Kernel::Var(v) => *v == var,
            Kernel::Exp(u) | Kernel::Ln(u) | Kernel::Root(u, _) => guard_depends_on_var(u, var),
            Kernel::Opaque(OpaqueKey::Call(_, args)) => {
                args.iter().any(|a| guard_depends_on_var(a, var))
            }
            Kernel::Opaque(OpaqueKey::RawExpr(_)) => true,
            _ => false,
        })
    })
}

fn guard_depends_on_var(expr: &RatExpr, var: Var) -> bool {
    poly_depends_on_var(&expr.num, var) || poly_depends_on_var(&expr.den, var)
}

impl<'a> Lowerer<'a> {
    fn guard_nonzero_on_interval(&self, guard: &RatExpr, var: Var) -> bool {
        if self
            .ratexpr_sign_on_interval(guard)
            .is_some_and(|s| s.is_positive() || s.is_negative())
        {
            return true;
        }
        // Check single-kernel even roots like `sqrt(1 - x^2)`: nonzero iff base > 0 on `(lo, hi)`.
        if let Some((base, r)) = extract_root(guard) {
            if r % 2 == 0 {
                return self
                    .ratexpr_sign_on_interval(&base)
                    .is_some_and(SignInfo::is_positive);
            }
        }
        // Check pure `Exp` monomials (always strictly nonzero on R).
        is_provably_nonzero_poly(&guard.num)
            && !guard_depends_on_var(
                &RatExpr {
                    num: guard.den.clone(),
                    den: Poly::one(),
                },
                var,
            )
    }

    fn roots_strictly_positive_on_interval(&self, expr: &RatExpr, var: Var) -> bool {
        let check_poly = |p: &Poly| -> bool {
            for mono in p.terms.keys() {
                for k in mono.keys() {
                    if let Kernel::Root(base, r) = k {
                        if *r % 2 == 0
                            && guard_depends_on_var(base, var)
                            && !self
                                .ratexpr_sign_on_interval(base)
                                .is_some_and(SignInfo::is_positive)
                        {
                            return false;
                        }
                    }
                }
            }
            true
        };
        check_poly(&expr.num) && check_poly(&expr.den)
    }
}

/// Whether `expr` contains a function with unsplit interior poles or jumps
/// depending on `var` (e.g. `tan(x)`, `floor(x)`, `x % 1`), which disqualifies
/// connected-interval derivative and monotonicity proofs.
pub(crate) fn has_unsplit_singularity(expr: &Expr, var: Var) -> bool {
    crate::work::grow(|| {
        crate::work::checkpoint();
        match expr {
            Expr::Negate(inner) => has_unsplit_singularity(inner, var),
            Expr::Factorial(inner) => inner.variables().contains(var),
            Expr::Flow(_) => expr.variables().contains(var),
            Expr::Binary { op, left, right } => {
                (matches!(op, BinaryOp::Remainder)
                    && (left.variables().contains(var) || right.variables().contains(var)))
                    || has_unsplit_singularity(left, var)
                    || has_unsplit_singularity(right, var)
            }
            Expr::Call {
                function,
                arguments,
            } => {
                let singular = matches!(
                    function,
                    Function::Tan
                        | Function::Atan2
                        | Function::Arg
                        | Function::Floor
                        | Function::Ceil
                        | Function::Round
                        | Function::Modulo
                        | Function::Gamma
                        | Function::Zeta
                        | Function::BesselJ
                        | Function::IsPrime
                        | Function::PrimePi
                        | Function::Mobius
                        | Function::Gcd
                        | Function::Lcm
                );
                if singular && arguments.iter().any(|a| a.variables().contains(var)) {
                    return true;
                }
                arguments.iter().any(|a| has_unsplit_singularity(a, var))
            }
            Expr::Series { term, from, to, .. } => {
                has_unsplit_singularity(term, var)
                    || has_unsplit_singularity(from, var)
                    || has_unsplit_singularity(to, var)
            }
            _ => false,
        }
    })
}

fn has_var_radical_or_frac_power(expr: &Expr, var: Var) -> bool {
    crate::work::grow(|| {
        crate::work::checkpoint();
        match expr {
            Expr::Negate(inner) | Expr::Factorial(inner) => {
                has_var_radical_or_frac_power(inner, var)
            }
            Expr::Binary { op, left, right } => {
                let frac_pow = matches!(op, BinaryOp::Power | BinaryOp::OddRootPower { .. })
                    && left.variables().contains(var)
                    && !matches!(
                        right.as_ref(),
                        Expr::Number(e) if e.is_finite() && *e >= 0.0 && e.fract() == 0.0
                    );
                frac_pow
                    || has_var_radical_or_frac_power(left, var)
                    || has_var_radical_or_frac_power(right, var)
            }
            Expr::Call {
                function,
                arguments,
            } => {
                (matches!(
                    function,
                    Function::Sqrt
                        | Function::Ln
                        | Function::Log
                        | Function::Log2
                        | Function::Asin
                        | Function::Acos
                ) && arguments.iter().any(|a| a.variables().contains(var)))
                    || arguments
                        .iter()
                        .any(|a| has_var_radical_or_frac_power(a, var))
            }
            Expr::Series { term, from, to, .. } => {
                has_var_radical_or_frac_power(term, var)
                    || has_var_radical_or_frac_power(from, var)
                    || has_var_radical_or_frac_power(to, var)
            }
            _ => false,
        }
    })
}

fn is_literal_zero(expr: &Expr) -> bool {
    match expr {
        Expr::Number(v) => *v == 0.0,
        Expr::Negate(inner) => is_literal_zero(inner),
        _ => false,
    }
}

fn has_tan(expr: &Expr) -> bool {
    crate::work::grow(|| match expr {
        Expr::Call {
            function: Function::Tan,
            ..
        } => true,
        Expr::Negate(inner) | Expr::Factorial(inner) => has_tan(inner),
        Expr::Binary { left, right, .. } => has_tan(left) || has_tan(right),
        Expr::Call { arguments, .. } => arguments.iter().any(has_tan),
        Expr::Series { term, from, to, .. } => has_tan(term) || has_tan(from) || has_tan(to),
        Expr::Flow(_) => false,
        _ => false,
    })
}
