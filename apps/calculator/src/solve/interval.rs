//! Sound binary64 interval arithmetic and fast counterexample pre-screening.
//!
//! Every interval `[lo, hi]` conservatively encloses the exact mathematical
//! real value over the input box using outward ULP widening (`next_down` /
//! `next_up`). Two disjoint `Defined` intervals prove a genuine counterexample
//! (`L != R`) with zero false negatives for identities, allowing ordinary
//! non-identity equations to skip symbolic proving in microseconds.

use crate::eval::{Angle, Point};
use crate::expr::{BinaryOp, Constant, Expr, Function, Var};

/// Closed finite interval `[lo, hi]` with `lo <= hi`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Interval {
    pub lo: f64,
    pub hi: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum EvalInterval {
    /// Defined and finite everywhere in the box, enclosed by `[lo, hi]`.
    Defined(Interval),
    /// Strictly undefined (domain error / pole / NaN) everywhere in the box.
    Undefined,
    /// Cannot prove uniformly defined or uniformly undefined (e.g. crosses a
    /// pole, overflows binary64, or hits an unmodeled function).
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreScreen {
    /// No defined sample was provably disjoint (and at least one overlapped,
    /// or evaluation was inconclusive). Worth attempting a global proof.
    GlobalCandidate {
        overlapped: usize,
        unknown: usize,
    },
    PartialCandidate {
        overlapped: usize,
        disagreed: usize,
    },
    DisagreedEverywhere {
        disagreed: usize,
    },
    AllUndefined,
}

fn widen_down(mut value: f64, ulps: u32) -> f64 {
    if !value.is_finite() {
        return f64::NEG_INFINITY;
    }
    if value == 0.0 {
        value = 0.0;
    }
    for _ in 0..ulps {
        value = value.next_down();
    }
    value
}

fn widen_up(mut value: f64, ulps: u32) -> f64 {
    if !value.is_finite() {
        return f64::INFINITY;
    }
    if value == 0.0 {
        value = 0.0;
    }
    for _ in 0..ulps {
        value = value.next_up();
    }
    value
}

fn finite_interval(lo: f64, hi: f64) -> EvalInterval {
    if lo.is_finite() && hi.is_finite() && lo <= hi {
        EvalInterval::Defined(Interval {
            lo: if lo == 0.0 { 0.0 } else { lo },
            hi: if hi == 0.0 { 0.0 } else { hi },
        })
    } else {
        EvalInterval::Unknown
    }
}

/// Conservative ULP cushion for libm transcendental functions.
const LIBM_ULPS: u32 = 8;

/// Conservative ULP cushion for binary64 arithmetic operations.
const ARITH_ULPS: u32 = 1;

impl Interval {
    pub(crate) fn point(value: f64) -> Option<Self> {
        value.is_finite().then_some(Self {
            lo: if value == 0.0 { 0.0 } else { value },
            hi: if value == 0.0 { 0.0 } else { value },
        })
    }

    pub(crate) fn constant(constant: Constant) -> Self {
        let value = constant.value();
        Self {
            lo: widen_down(value, 1),
            hi: widen_up(value, 1),
        }
    }

    pub(crate) fn pi() -> Self {
        Self::constant(Constant::Pi)
    }

    pub(crate) fn angle_unit(angle: Angle) -> Self {
        match angle {
            Angle::Radians => Self { lo: 1.0, hi: 1.0 },
            Angle::Degrees => {
                let value = std::f64::consts::PI / 180.0;
                Self {
                    lo: widen_down(value, 2),
                    hi: widen_up(value, 2),
                }
            }
        }
    }

    pub(crate) fn contains_zero(self) -> bool {
        self.lo <= 0.0 && self.hi >= 0.0
    }

    pub(crate) fn is_exact_zero(self) -> bool {
        self.lo == 0.0 && self.hi == 0.0
    }

    pub(crate) fn strictly_positive(self) -> bool {
        self.lo > 0.0
    }

    pub(crate) fn strictly_negative(self) -> bool {
        self.hi < 0.0
    }

    pub(crate) fn disjoint_from(self, other: Self) -> bool {
        self.hi < other.lo || other.hi < self.lo
    }

    pub(crate) fn neg(self) -> Self {
        Self {
            lo: if -self.hi == 0.0 { 0.0 } else { -self.hi },
            hi: if -self.lo == 0.0 { 0.0 } else { -self.lo },
        }
    }

    pub(crate) fn add(self, other: Self) -> EvalInterval {
        let lo = if self.lo == 0.0 || other.lo == 0.0 {
            self.lo + other.lo
        } else {
            widen_down(self.lo + other.lo, ARITH_ULPS)
        };
        let hi = if self.hi == 0.0 || other.hi == 0.0 {
            self.hi + other.hi
        } else {
            widen_up(self.hi + other.hi, ARITH_ULPS)
        };
        finite_interval(lo, hi)
    }

    pub(crate) fn sub(self, other: Self) -> EvalInterval {
        self.add(other.neg())
    }

    pub(crate) fn mul(self, other: Self) -> EvalInterval {
        let corners = [
            (self.lo, other.lo),
            (self.lo, other.hi),
            (self.hi, other.lo),
            (self.hi, other.hi),
        ];
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for (a, b) in corners {
            let p = a * b;
            if !p.is_finite() {
                return EvalInterval::Unknown;
            }
            let exact = a == 0.0 || b == 0.0 || a == 1.0 || b == 1.0 || a == -1.0 || b == -1.0;
            let p_lo = if exact { p } else { widen_down(p, ARITH_ULPS) };
            let p_hi = if exact { p } else { widen_up(p, ARITH_ULPS) };
            lo = lo.min(p_lo);
            hi = hi.max(p_hi);
        }
        finite_interval(lo, hi)
    }

    pub(crate) fn div(self, other: Self) -> EvalInterval {
        if other.is_exact_zero() {
            return EvalInterval::Undefined;
        }
        if other.contains_zero() {
            return EvalInterval::Unknown;
        }
        let corners = [
            (self.lo, other.lo),
            (self.lo, other.hi),
            (self.hi, other.lo),
            (self.hi, other.hi),
        ];
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for (a, b) in corners {
            let q = a / b;
            if !q.is_finite() {
                return EvalInterval::Unknown;
            }
            let exact = a == 0.0 || b == 1.0 || b == -1.0;
            let q_lo = if exact { q } else { widen_down(q, ARITH_ULPS) };
            let q_hi = if exact { q } else { widen_up(q, ARITH_ULPS) };
            lo = lo.min(q_lo);
            hi = hi.max(q_hi);
        }
        finite_interval(lo, hi)
    }

    pub(crate) fn abs(self) -> Self {
        if self.lo >= 0.0 {
            self
        } else if self.hi <= 0.0 {
            self.neg()
        } else {
            Self {
                lo: 0.0,
                hi: self.hi.max(-self.lo),
            }
        }
    }

    pub(crate) fn sqrt(self) -> EvalInterval {
        if self.hi < 0.0 {
            return EvalInterval::Undefined;
        }
        if self.lo < 0.0 {
            return EvalInterval::Unknown;
        }
        let lo = if self.lo == 0.0 {
            0.0
        } else {
            widen_down(self.lo.sqrt(), ARITH_ULPS).max(0.0)
        };
        let hi = if self.hi == 0.0 {
            0.0
        } else {
            widen_up(self.hi.sqrt(), ARITH_ULPS)
        };
        finite_interval(lo, hi)
    }

    pub(crate) fn cbrt(self) -> EvalInterval {
        let lo = if self.lo == 0.0 {
            0.0
        } else {
            widen_down(self.lo.cbrt(), LIBM_ULPS)
        };
        let hi = if self.hi == 0.0 {
            0.0
        } else {
            widen_up(self.hi.cbrt(), LIBM_ULPS)
        };
        finite_interval(lo, hi)
    }

    pub(crate) fn exp(self) -> EvalInterval {
        let lo = if self.lo == 0.0 {
            1.0
        } else {
            widen_down(self.lo.exp(), LIBM_ULPS).max(0.0)
        };
        let hi = if self.hi == 0.0 {
            1.0
        } else {
            widen_up(self.hi.exp(), LIBM_ULPS)
        };
        finite_interval(lo, hi)
    }

    pub(crate) fn ln(self) -> EvalInterval {
        if self.hi <= 0.0 {
            return EvalInterval::Undefined;
        }
        if self.lo <= 0.0 {
            return EvalInterval::Unknown;
        }
        let lo = if self.lo == 1.0 {
            0.0
        } else {
            widen_down(self.lo.ln(), LIBM_ULPS)
        };
        let hi = if self.hi == 1.0 {
            0.0
        } else {
            widen_up(self.hi.ln(), LIBM_ULPS)
        };
        finite_interval(lo, hi)
    }

    pub(crate) fn log10(self) -> EvalInterval {
        if self.hi <= 0.0 {
            return EvalInterval::Undefined;
        }
        if self.lo <= 0.0 {
            return EvalInterval::Unknown;
        }
        let lo = if self.lo == 1.0 {
            0.0
        } else {
            widen_down(self.lo.log10(), LIBM_ULPS)
        };
        let hi = if self.hi == 1.0 {
            0.0
        } else {
            widen_up(self.hi.log10(), LIBM_ULPS)
        };
        finite_interval(lo, hi)
    }

    pub(crate) fn log2(self) -> EvalInterval {
        if self.hi <= 0.0 {
            return EvalInterval::Undefined;
        }
        if self.lo <= 0.0 {
            return EvalInterval::Unknown;
        }
        let lo = if self.lo == 1.0 {
            0.0
        } else {
            widen_down(self.lo.log2(), LIBM_ULPS)
        };
        let hi = if self.hi == 1.0 {
            0.0
        } else {
            widen_up(self.hi.log2(), LIBM_ULPS)
        };
        finite_interval(lo, hi)
    }

    pub(crate) fn powi_small(self, exp: i32) -> EvalInterval {
        if exp == 0 {
            return EvalInterval::Defined(Self { lo: 1.0, hi: 1.0 });
        }
        if exp < 0 {
            if self.is_exact_zero() {
                return EvalInterval::Undefined;
            }
            if self.contains_zero() {
                return EvalInterval::Unknown;
            }
            let Some(pos_exp) = exp.checked_neg() else {
                return EvalInterval::Unknown;
            };
            let EvalInterval::Defined(pos) = self.powi_small(pos_exp) else {
                return EvalInterval::Unknown;
            };
            return Self { lo: 1.0, hi: 1.0 }.div(pos);
        }
        if exp == 1 {
            return EvalInterval::Defined(self);
        }
        let n = exp as u32;
        if n % 2 == 0 {
            let mag = self.abs();
            let lo = pow_nonneg_down(mag.lo, n);
            let hi = pow_nonneg_up(mag.hi, n);
            finite_interval(lo, hi)
        } else {
            let lo = pow_odd_down(self.lo, n);
            let hi = pow_odd_up(self.hi, n);
            finite_interval(lo, hi)
        }
    }

    pub(crate) fn pow(self, exp: Self) -> EvalInterval {
        // Exact integer exponent (small ones computed tightly; larger integers never marked Undefined).
        if exp.lo == exp.hi && exp.lo.fract() == 0.0 {
            if exp.lo.abs() <= 1_000.0 {
                return self.powi_small(exp.lo as i32);
            }
            if self.is_exact_zero() {
                return if exp.lo < 0.0 {
                    EvalInterval::Undefined
                } else {
                    EvalInterval::Defined(Self { lo: 0.0, hi: 0.0 })
                };
            }
            return EvalInterval::Unknown;
        }
        if self.lo > 0.0 {
            let EvalInterval::Defined(ln_base) = self.ln() else {
                return EvalInterval::Unknown;
            };
            let EvalInterval::Defined(prod) = exp.mul(ln_base) else {
                return EvalInterval::Unknown;
            };
            return prod.exp();
        }
        if self.is_exact_zero() {
            if exp.is_exact_zero() {
                return EvalInterval::Defined(Self { lo: 1.0, hi: 1.0 });
            }
            if exp.lo > 0.0 {
                return EvalInterval::Defined(Self { lo: 0.0, hi: 0.0 });
            }
            if exp.hi < 0.0 {
                return EvalInterval::Undefined;
            }
            return EvalInterval::Unknown;
        }
        if self.hi < 0.0 {
            // Check if exp is a point that eval::power treats as a real odd root.
            if exp.lo == exp.hi {
                let reciprocal = 1.0 / exp.lo;
                let rounded = reciprocal.round();
                if (reciprocal - rounded).abs() < 1e-9 && rounded.abs() % 2.0 == 1.0 {
                    let EvalInterval::Defined(mag) = self.neg().pow(exp) else {
                        return EvalInterval::Unknown;
                    };
                    return EvalInterval::Defined(mag.neg());
                }
                return EvalInterval::Undefined;
            }
            return EvalInterval::Unknown;
        }
        if self.lo == 0.0 && exp.lo > 0.0 {
            let EvalInterval::Defined(hi_pow) = Self {
                lo: self.hi,
                hi: self.hi,
            }
            .pow(exp) else {
                return EvalInterval::Unknown;
            };
            return finite_interval(0.0, hi_pow.hi);
        }
        EvalInterval::Unknown
    }

    pub(crate) fn odd_root_pow(self, exp: Self, odd_numerator: bool) -> EvalInterval {
        if self.lo >= 0.0 {
            return self.pow(exp);
        }
        if self.hi < 0.0 {
            let EvalInterval::Defined(mag) = self.neg().pow(exp) else {
                return EvalInterval::Unknown;
            };
            return if odd_numerator {
                EvalInterval::Defined(mag.neg())
            } else {
                EvalInterval::Defined(mag)
            };
        }
        if exp.lo > 0.0 {
            let EvalInterval::Defined(pos_hi) = Self {
                lo: self.hi.max(-self.lo),
                hi: self.hi.max(-self.lo),
            }
            .pow(exp) else {
                return EvalInterval::Unknown;
            };
            return if odd_numerator {
                let EvalInterval::Defined(neg_lo) = Self {
                    lo: -self.lo,
                    hi: -self.lo,
                }
                .pow(exp) else {
                    return EvalInterval::Unknown;
                };
                finite_interval(-neg_lo.hi, pos_hi.hi)
            } else {
                finite_interval(0.0, pos_hi.hi)
            };
        }
        EvalInterval::Unknown
    }

    pub(crate) fn sin(self) -> EvalInterval {
        if self.lo.abs().max(self.hi.abs()) > 1e9 || self.hi - self.lo >= 6.0 {
            return EvalInterval::Defined(Self { lo: -1.0, hi: 1.0 });
        }
        let a = self.lo.sin();
        let b = self.hi.sin();
        if !(a.is_finite() && b.is_finite()) {
            return EvalInterval::Defined(Self { lo: -1.0, hi: 1.0 });
        }
        let mut lo = widen_down(a.min(b), LIBM_ULPS).max(-1.0);
        let mut hi = widen_up(a.max(b), LIBM_ULPS).min(1.0);
        let half_pi = std::f64::consts::FRAC_PI_2;
        let margin = 1e-12 * (1.0 + self.lo.abs().max(self.hi.abs()));
        let q_lo = (self.lo / half_pi - margin).ceil() as i64;
        let q_hi = (self.hi / half_pi + margin).floor() as i64;
        for q in q_lo..=q_hi {
            match q.rem_euclid(4) {
                1 => hi = 1.0,
                3 => lo = -1.0,
                _ => {}
            }
        }
        EvalInterval::Defined(Self { lo, hi })
    }

    pub(crate) fn cos(self) -> EvalInterval {
        if self.lo.abs().max(self.hi.abs()) > 1e9 || self.hi - self.lo >= 6.0 {
            return EvalInterval::Defined(Self { lo: -1.0, hi: 1.0 });
        }
        let a = self.lo.cos();
        let b = self.hi.cos();
        if !(a.is_finite() && b.is_finite()) {
            return EvalInterval::Defined(Self { lo: -1.0, hi: 1.0 });
        }
        let mut lo = widen_down(a.min(b), LIBM_ULPS).max(-1.0);
        let mut hi = widen_up(a.max(b), LIBM_ULPS).min(1.0);
        let half_pi = std::f64::consts::FRAC_PI_2;
        let margin = 1e-12 * (1.0 + self.lo.abs().max(self.hi.abs()));
        let q_lo = (self.lo / half_pi - margin).ceil() as i64;
        let q_hi = (self.hi / half_pi + margin).floor() as i64;
        for q in q_lo..=q_hi {
            match q.rem_euclid(4) {
                0 => hi = 1.0,
                2 => lo = -1.0,
                _ => {}
            }
        }
        EvalInterval::Defined(Self { lo, hi })
    }

    pub(crate) fn tan(self) -> EvalInterval {
        if self.lo.abs().max(self.hi.abs()) > 1e9 || self.hi - self.lo >= 3.0 {
            return EvalInterval::Unknown;
        }
        let half_pi = std::f64::consts::FRAC_PI_2;
        let margin = 1e-12 * (1.0 + self.lo.abs().max(self.hi.abs()));
        let q_lo = (self.lo / half_pi - margin).ceil() as i64;
        let q_hi = (self.hi / half_pi + margin).floor() as i64;
        for q in q_lo..=q_hi {
            if q.rem_euclid(2) == 1 {
                return EvalInterval::Unknown;
            }
        }
        // Strictly increasing on any interval free of odd multiples of pi/2.
        let lo = widen_down(self.lo.tan(), LIBM_ULPS);
        let hi = widen_up(self.hi.tan(), LIBM_ULPS);
        finite_interval(lo, hi)
    }

    pub(crate) fn asin(self) -> EvalInterval {
        if self.hi < -1.0 || self.lo > 1.0 {
            return EvalInterval::Undefined;
        }
        if self.lo < -1.0 || self.hi > 1.0 {
            return EvalInterval::Unknown;
        }
        let lo = widen_down(self.lo.asin(), LIBM_ULPS);
        let hi = widen_up(self.hi.asin(), LIBM_ULPS);
        finite_interval(lo, hi)
    }

    pub(crate) fn acos(self) -> EvalInterval {
        if self.hi < -1.0 || self.lo > 1.0 {
            return EvalInterval::Undefined;
        }
        if self.lo < -1.0 || self.hi > 1.0 {
            return EvalInterval::Unknown;
        }
        // Strictly decreasing.
        let lo = widen_down(self.hi.acos(), LIBM_ULPS).max(0.0);
        let hi = widen_up(self.lo.acos(), LIBM_ULPS);
        finite_interval(lo, hi)
    }

    pub(crate) fn atan(self) -> EvalInterval {
        let lo = widen_down(self.lo.atan(), LIBM_ULPS);
        let hi = widen_up(self.hi.atan(), LIBM_ULPS);
        finite_interval(lo, hi)
    }

    pub(crate) fn sinh(self) -> EvalInterval {
        let lo = widen_down(self.lo.sinh(), LIBM_ULPS);
        let hi = widen_up(self.hi.sinh(), LIBM_ULPS);
        finite_interval(lo, hi)
    }

    pub(crate) fn cosh(self) -> EvalInterval {
        let mag = self.abs();
        let lo = if mag.lo == 0.0 {
            1.0
        } else {
            widen_down(mag.lo.cosh(), LIBM_ULPS).max(1.0)
        };
        let hi = widen_up(mag.hi.cosh(), LIBM_ULPS);
        finite_interval(lo, hi)
    }

    pub(crate) fn tanh(self) -> EvalInterval {
        let lo = widen_down(self.lo.tanh(), LIBM_ULPS).max(-1.0);
        let hi = widen_up(self.hi.tanh(), LIBM_ULPS).min(1.0);
        finite_interval(lo, hi)
    }

    pub(crate) fn hypot(self, other: Self) -> EvalInterval {
        let a = self.abs();
        let b = other.abs();
        let lo = if a.lo == 0.0 && b.lo == 0.0 {
            0.0
        } else {
            widen_down(a.lo.hypot(b.lo), LIBM_ULPS).max(0.0)
        };
        let hi = widen_up(a.hi.hypot(b.hi), LIBM_ULPS);
        finite_interval(lo, hi)
    }

    pub(crate) fn min(self, other: Self) -> Self {
        Self {
            lo: self.lo.min(other.lo),
            hi: self.hi.min(other.hi),
        }
    }

    pub(crate) fn max(self, other: Self) -> Self {
        Self {
            lo: self.lo.max(other.lo),
            hi: self.hi.max(other.hi),
        }
    }

    pub(crate) fn sign(self) -> Self {
        if self.lo > 0.0 {
            Self { lo: 1.0, hi: 1.0 }
        } else if self.hi < 0.0 {
            Self { lo: -1.0, hi: -1.0 }
        } else if self.is_exact_zero() {
            Self { lo: 0.0, hi: 0.0 }
        } else {
            Self {
                lo: if self.lo < 0.0 { -1.0 } else { 0.0 },
                hi: if self.hi > 0.0 { 1.0 } else { 0.0 },
            }
        }
    }

    pub(crate) fn floor(self) -> Self {
        Self {
            lo: self.lo.floor(),
            hi: self.hi.floor(),
        }
    }

    pub(crate) fn ceil(self) -> Self {
        Self {
            lo: self.lo.ceil(),
            hi: self.hi.ceil(),
        }
    }

    pub(crate) fn round(self) -> Self {
        Self {
            lo: self.lo.round(),
            hi: self.hi.round(),
        }
    }
}

fn pow_nonneg_down(base: f64, exp: u32) -> f64 {
    if base == 0.0 {
        return 0.0;
    }
    if base == 1.0 {
        return 1.0;
    }
    let mut acc = 1.0_f64;
    let mut factor = base;
    let mut rem = exp;
    while rem > 0 {
        if rem & 1 == 1 {
            acc = widen_down(acc * factor, ARITH_ULPS).max(0.0);
        }
        rem >>= 1;
        if rem > 0 {
            factor = widen_down(factor * factor, ARITH_ULPS).max(0.0);
        }
    }
    acc
}

fn pow_nonneg_up(base: f64, exp: u32) -> f64 {
    if base == 0.0 {
        return 0.0;
    }
    if base == 1.0 {
        return 1.0;
    }
    let mut acc = 1.0_f64;
    let mut factor = base;
    let mut rem = exp;
    while rem > 0 {
        if rem & 1 == 1 {
            acc = widen_up(acc * factor, ARITH_ULPS);
        }
        rem >>= 1;
        if rem > 0 {
            factor = widen_up(factor * factor, ARITH_ULPS);
        }
    }
    acc
}

fn pow_odd_down(base: f64, exp: u32) -> f64 {
    if base >= 0.0 {
        pow_nonneg_down(base, exp)
    } else {
        -pow_nonneg_up(-base, exp)
    }
}

fn pow_odd_up(base: f64, exp: u32) -> f64 {
    if base >= 0.0 {
        pow_nonneg_up(base, exp)
    } else {
        -pow_nonneg_down(-base, exp)
    }
}

fn to_radians_interval(value: Interval, angle: Angle) -> EvalInterval {
    match angle {
        Angle::Radians => EvalInterval::Defined(value),
        Angle::Degrees => value.mul(Interval::angle_unit(Angle::Degrees)),
    }
}

fn from_radians_interval(value: Interval, angle: Angle) -> EvalInterval {
    match angle {
        Angle::Radians => EvalInterval::Defined(value),
        Angle::Degrees => {
            let scale = Interval {
                lo: widen_down(180.0 / std::f64::consts::PI, 2),
                hi: widen_up(180.0 / std::f64::consts::PI, 2),
            };
            value.mul(scale)
        }
    }
}

pub(crate) fn evaluate(expr: &Expr, x: Interval, y: Interval, angle: Angle) -> EvalInterval {
    crate::work::grow(|| {
        crate::work::checkpoint();
        match expr {
            Expr::Number(value) => {
                if value.is_nan() {
                    EvalInterval::Undefined
                } else if value.is_finite() {
                    let exact_dyadic = (*value == 0.0)
                        || (value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_992.0)
                        || crate::exact::decimal(*value).is_some_and(|ratio| {
                            ratio.denominator() > 0
                                && ratio.numerator().unsigned_abs() <= (1_u128 << 53)
                                && (ratio.denominator() as u128).is_power_of_two()
                        });
                    if exact_dyadic {
                        EvalInterval::Defined(Interval {
                            lo: *value,
                            hi: *value,
                        })
                    } else {
                        // Enclose rounded f64 of non-dyadic decimal within 1 ULP to stay sound
                        // against decimal-exact provers.
                        finite_interval(widen_down(*value, 1), widen_up(*value, 1))
                    }
                } else {
                    EvalInterval::Unknown
                }
            }
            Expr::Decimal { value, .. } => {
                if !value.is_finite() || value.is_sign_negative() {
                    EvalInterval::Unknown
                } else if *value == 0.0 {
                    // Strictly positive decimal that underflowed `f64` (e.g. `1e-400`).
                    EvalInterval::Defined(Interval {
                        lo: 0.0,
                        hi: f64::from_bits(1),
                    })
                } else {
                    finite_interval(widen_down(*value, 1).max(0.0), widen_up(*value, 1))
                }
            }
            Expr::Constant(constant) => EvalInterval::Defined(Interval::constant(*constant)),
            Expr::Variable(Var::X) => EvalInterval::Defined(x),
            Expr::Variable(Var::Y) => EvalInterval::Defined(y),
            Expr::AngleUnit => EvalInterval::Defined(Interval::angle_unit(angle)),
            Expr::Imaginary | Expr::Index(_) | Expr::Series { .. } | Expr::Flow(_) => {
                EvalInterval::Unknown
            }
            Expr::Negate(inner) => match evaluate(inner, x, y, angle) {
                EvalInterval::Defined(v) => EvalInterval::Defined(v.neg()),
                other => other,
            },
            Expr::Factorial(_) => EvalInterval::Unknown,
            Expr::Binary { op, left, right } => {
                let l = evaluate(left, x, y, angle);
                let r = evaluate(right, x, y, angle);
                // Preserve IEEE `1^NaN = 1` and `NaN^0 = 1` non-strictness for `Power`.
                if matches!(op, BinaryOp::Power | BinaryOp::OddRootPower { .. }) {
                    if matches!(r, EvalInterval::Defined(b) if b.is_exact_zero()) {
                        return EvalInterval::Defined(Interval { lo: 1.0, hi: 1.0 });
                    }
                    if matches!(l, EvalInterval::Defined(a) if a.lo == 1.0 && a.hi == 1.0) {
                        return EvalInterval::Defined(Interval { lo: 1.0, hi: 1.0 });
                    }
                }
                match (l, r) {
                    (EvalInterval::Undefined, _) | (_, EvalInterval::Undefined) => {
                        EvalInterval::Undefined
                    }
                    (EvalInterval::Defined(a), EvalInterval::Defined(b)) => match *op {
                        BinaryOp::Add => a.add(b),
                        BinaryOp::Subtract => a.sub(b),
                        BinaryOp::Multiply => a.mul(b),
                        BinaryOp::Divide => a.div(b),
                        BinaryOp::Power => a.pow(b),
                        BinaryOp::OddRootPower { odd_numerator } => {
                            a.odd_root_pow(b, odd_numerator)
                        }
                        BinaryOp::Remainder => {
                            if b.is_exact_zero() {
                                EvalInterval::Undefined
                            } else {
                                EvalInterval::Unknown
                            }
                        }
                    },
                    _ => EvalInterval::Unknown,
                }
            }
            Expr::Call {
                function,
                arguments,
            } => evaluate_call(*function, arguments, x, y, angle),
        }
    })
}

fn evaluate_call(
    function: Function,
    arguments: &[Expr],
    x: Interval,
    y: Interval,
    angle: Angle,
) -> EvalInterval {
    let non_strict_min_max = matches!(function, Function::Min | Function::Max);
    let mut vals = Vec::with_capacity(arguments.len());
    let mut any_unknown = false;
    for arg in arguments {
        match evaluate(arg, x, y, angle) {
            EvalInterval::Undefined => {
                // f64::min/max ignore NaN but keep Inf, and Undefined covers both, so stay
                // conservatively Unknown.
                if non_strict_min_max {
                    return EvalInterval::Unknown;
                }
                return EvalInterval::Undefined;
            }
            EvalInterval::Unknown => any_unknown = true,
            EvalInterval::Defined(v) => vals.push(v),
        }
    }
    if any_unknown {
        return EvalInterval::Unknown;
    }
    match (function, vals.as_slice()) {
        (Function::Sin, [a]) => match to_radians_interval(*a, angle) {
            EvalInterval::Defined(r) => r.sin(),
            other => other,
        },
        (Function::Cos, [a]) => match to_radians_interval(*a, angle) {
            EvalInterval::Defined(r) => r.cos(),
            other => other,
        },
        (Function::Tan, [a]) => match to_radians_interval(*a, angle) {
            EvalInterval::Defined(r) => r.tan(),
            other => other,
        },
        (Function::Asin, [a]) => match a.asin() {
            EvalInterval::Defined(r) => from_radians_interval(r, angle),
            other => other,
        },
        (Function::Acos, [a]) => match a.acos() {
            EvalInterval::Defined(r) => from_radians_interval(r, angle),
            other => other,
        },
        (Function::Atan, [a]) => match a.atan() {
            EvalInterval::Defined(r) => from_radians_interval(r, angle),
            other => other,
        },
        (Function::Atan2, [y_arg, x_arg]) => {
            if x_arg.lo > 0.0 {
                let EvalInterval::Defined(q) = y_arg.div(*x_arg) else {
                    return EvalInterval::Unknown;
                };
                match q.atan() {
                    EvalInterval::Defined(r) => from_radians_interval(r, angle),
                    other => other,
                }
            } else {
                EvalInterval::Unknown
            }
        }
        (Function::Sinh, [a]) => a.sinh(),
        (Function::Cosh, [a]) => a.cosh(),
        (Function::Tanh, [a]) => a.tanh(),
        (Function::Exp, [a]) => a.exp(),
        (Function::Ln, [a]) => a.ln(),
        (Function::Log, [a]) => a.log10(),
        (Function::Log, [base, a]) => {
            if base.hi <= 0.0 || a.hi <= 0.0 || (base.lo == 1.0 && base.hi == 1.0) {
                return EvalInterval::Undefined;
            }
            if base.lo <= 0.0 || a.lo <= 0.0 || (base.lo <= 1.0 && base.hi >= 1.0) {
                return EvalInterval::Unknown;
            }
            let EvalInterval::Defined(ln_a) = a.ln() else {
                return EvalInterval::Unknown;
            };
            let EvalInterval::Defined(ln_b) = base.ln() else {
                return EvalInterval::Unknown;
            };
            ln_a.div(ln_b)
        }
        (Function::Log2, [a]) => a.log2(),
        (Function::Sqrt, [a]) => a.sqrt(),
        (Function::Cbrt, [a]) => a.cbrt(),
        (Function::Abs, [a]) => EvalInterval::Defined(a.abs()),
        (Function::Re | Function::Conj, [a]) => EvalInterval::Defined(*a),
        (Function::Im, [_]) => EvalInterval::Defined(Interval { lo: 0.0, hi: 0.0 }),
        (Function::Arg, [a]) => {
            if a.is_exact_zero() {
                EvalInterval::Undefined
            } else if a.lo > 0.0 {
                EvalInterval::Defined(Interval { lo: 0.0, hi: 0.0 })
            } else if a.hi < 0.0 {
                from_radians_interval(Interval::pi(), angle)
            } else {
                EvalInterval::Unknown
            }
        }
        (Function::Sign, [a]) => EvalInterval::Defined(a.sign()),
        (Function::Floor, [a]) => EvalInterval::Defined(a.floor()),
        (Function::Ceil, [a]) => EvalInterval::Defined(a.ceil()),
        (Function::Round, [a]) => EvalInterval::Defined(a.round()),
        (Function::Min, [first, rest @ ..]) => {
            EvalInterval::Defined(rest.iter().copied().fold(*first, Interval::min))
        }
        (Function::Max, [first, rest @ ..]) => {
            EvalInterval::Defined(rest.iter().copied().fold(*first, Interval::max))
        }
        (Function::Hypot, [a, b]) => a.hypot(*b),
        (Function::Midpoint, [a, b]) => match a.add(*b) {
            EvalInterval::Defined(sum) => sum.mul(Interval { lo: 0.5, hi: 0.5 }),
            other => other,
        },
        (Function::HypotSlope, [a, b, da, db]) => {
            let EvalInterval::Defined(h) = a.hypot(*b) else {
                return EvalInterval::Unknown;
            };
            let EvalInterval::Defined(t1) = a.mul(*da) else {
                return EvalInterval::Unknown;
            };
            let EvalInterval::Defined(t2) = b.mul(*db) else {
                return EvalInterval::Unknown;
            };
            let EvalInterval::Defined(num) = t1.add(t2) else {
                return EvalInterval::Unknown;
            };
            num.div(h)
        }
        (Function::Modulo, [_, b]) if b.is_exact_zero() => EvalInterval::Undefined,
        _ => EvalInterval::Unknown,
    }
}

pub(crate) fn evaluate_point(expr: &Expr, at: Point, angle: Angle) -> EvalInterval {
    let (Some(x), Some(y)) = (Interval::point(at.x), Interval::point(at.y)) else {
        return EvalInterval::Unknown;
    };
    evaluate(expr, x, y, angle)
}

/// Check whether `left` and `right` overlap within sound `f64` rounding bounds
/// at `at`. Returns `Some(true)` if they overlap, `Some(false)` if provably
/// disjoint, and `None` if undefined or unmodeled.
pub(crate) fn sides_overlap_at(
    left: &Expr,
    right: Option<&Expr>,
    at: Point,
    angle: Angle,
) -> Option<bool> {
    let EvalInterval::Defined(l) = evaluate_point(left, at, angle) else {
        return None;
    };
    let r = match right {
        Some(expr) => match evaluate_point(expr, at, angle) {
            EvalInterval::Defined(v) => v,
            _ => return None,
        },
        None => Interval { lo: 0.0, hi: 0.0 },
    };
    Some(!l.disjoint_from(r))
}

/// Non-lattice, multi-scale 1D sample coordinates spanning `(-1, 1)` (for
/// `asin`/`acos`), moderate reals, and large magnitudes on both sides of zero.
const SAMPLES_1D: &[f64] = &[
    -53.719_283_1,
    -17.483_254_9,
    -6.318_472_9,
    -2.419_837_1,
    -0.831_947_3,
    -0.317_482_9,
    -0.071_928_3,
    0.117_310_7,
    0.429_183_7,
    0.791_384_1,
    1.618_293_7,
    4.291_837_1,
    17.483_254_9,
    53.719_283_1,
    197.418_293_1,
    -197.418_293_1,
];

/// Non-lattice 2D sample pairs across all four quadrants and multiple scales.
const SAMPLES_2D: &[(f64, f64)] = &[
    (0.317_482_9, 0.581_923_7),
    (-0.429_183_7, 0.719_283_1),
    (0.618_293_7, -0.291_837_1),
    (-0.731_947_3, -0.517_482_9),
    (1.419_837_1, 2.718_293_7),
    (-2.318_472_9, 1.831_947_3),
    (3.719_283_1, -4.117_310_7),
    (-5.291_837_1, -3.483_254_9),
    (12.483_254_9, 7.318_472_9),
    (-17.483_254_9, 9.719_283_1),
    (0.117_310_7, 15.291_837_1),
    (-0.219_837_1, -13.618_293_7),
    (43.719_283_1, -29.418_293_1),
    (-37.831_947_3, -51.117_310_7),
];

fn classify_samples(
    left: &Expr,
    right: Option<&Expr>,
    points: impl Iterator<Item = Point>,
    angle: Angle,
) -> PreScreen {
    let mut overlapped = 0_usize;
    let mut disagreed = 0_usize;
    let mut unknown = 0_usize;
    let mut defined_or_unknown = 0_usize;
    for at in points {
        crate::work::checkpoint();
        let l = evaluate_point(left, at, angle);
        let r = match right {
            Some(expr) => evaluate_point(expr, at, angle),
            None => EvalInterval::Defined(Interval { lo: 0.0, hi: 0.0 }),
        };
        match (l, r) {
            (EvalInterval::Undefined, _) | (_, EvalInterval::Undefined) => {}
            (EvalInterval::Defined(a), EvalInterval::Defined(b)) => {
                defined_or_unknown += 1;
                if a.disjoint_from(b) {
                    disagreed += 1;
                } else {
                    overlapped += 1;
                }
            }
            _ => {
                defined_or_unknown += 1;
                unknown += 1;
            }
        }
    }
    if defined_or_unknown == 0 {
        PreScreen::AllUndefined
    } else if disagreed == 0 {
        PreScreen::GlobalCandidate {
            overlapped,
            unknown,
        }
    } else if overlapped > 0 || unknown > 0 {
        PreScreen::PartialCandidate {
            overlapped,
            disagreed,
        }
    } else {
        PreScreen::DisagreedEverywhere { disagreed }
    }
}

pub(crate) fn prescreen_0d(left: &Expr, right: Option<&Expr>, angle: Angle) -> PreScreen {
    classify_samples(left, right, std::iter::once(Point::ORIGIN), angle)
}

pub(crate) fn prescreen_1d(left: &Expr, right: Option<&Expr>, var: Var, angle: Angle) -> PreScreen {
    classify_samples(
        left,
        right,
        SAMPLES_1D.iter().map(|&v| Point::of(var, v)),
        angle,
    )
}

pub(crate) fn prescreen_2d(left: &Expr, right: Option<&Expr>, angle: Angle) -> PreScreen {
    classify_samples(
        left,
        right,
        SAMPLES_2D.iter().map(|&(x, y)| Point::at(x, y)),
        angle,
    )
}

/// Whether `expr` contains a piecewise, non-analytic, or discrete operation
/// for which sampled agreement alone must never assert a global identity.
pub(crate) fn has_non_analytic_op(expr: &Expr) -> bool {
    crate::work::grow(|| {
        crate::work::checkpoint();
        match expr {
            Expr::Number(_)
            | Expr::Decimal { .. }
            | Expr::Constant(_)
            | Expr::Variable(_)
            | Expr::Index(_)
            | Expr::AngleUnit
            | Expr::Imaginary => false,
            Expr::Negate(inner) | Expr::Factorial(inner) => has_non_analytic_op(inner),
            Expr::Binary { op, left, right } => {
                matches!(op, BinaryOp::Remainder)
                    || has_non_analytic_op(left)
                    || has_non_analytic_op(right)
            }
            Expr::Call {
                function,
                arguments,
            } => {
                matches!(
                    function,
                    Function::Abs
                        | Function::Sign
                        | Function::Floor
                        | Function::Ceil
                        | Function::Round
                        | Function::Min
                        | Function::Max
                        | Function::Modulo
                        | Function::Arg
                        | Function::Atan2
                        | Function::IsPrime
                        | Function::PrimePi
                        | Function::Mobius
                        | Function::Gcd
                        | Function::Lcm
                ) || arguments.iter().any(has_non_analytic_op)
            }
            Expr::Series {
                kind,
                term,
                from,
                to,
                ..
            } => {
                (!matches!(kind, crate::expr::Series::Integral)
                    && (!from.variables().is_empty() || !to.variables().is_empty()))
                    || has_non_analytic_op(term)
                    || has_non_analytic_op(from)
                    || has_non_analytic_op(to)
            }
            Expr::Flow(_) => true,
        }
    })
}

/// Whether `expr` contains constructs that split the real line into regions
/// (piecewise functions, radical/log/inverse-trig domain boundaries, or poles).
pub(crate) fn has_splitting_construct(expr: &Expr) -> bool {
    crate::work::grow(|| {
        crate::work::checkpoint();
        match expr {
            Expr::Number(_)
            | Expr::Decimal { .. }
            | Expr::Constant(_)
            | Expr::Variable(_)
            | Expr::Index(_)
            | Expr::AngleUnit
            | Expr::Imaginary => false,
            Expr::Negate(inner) | Expr::Factorial(inner) => has_splitting_construct(inner),
            Expr::Binary { op, left, right } => {
                let power_splits = matches!(op, BinaryOp::Power | BinaryOp::OddRootPower { .. })
                    && !left.variables().is_empty()
                    && !matches!(right.as_ref(), Expr::Number(e) if e.is_finite() && *e >= 0.0 && e.fract() == 0.0);
                (matches!(op, BinaryOp::Divide) && !right.variables().is_empty())
                    || power_splits
                    || has_splitting_construct(left)
                    || has_splitting_construct(right)
            }
            Expr::Call {
                function,
                arguments,
            } => {
                matches!(
                    function,
                    Function::Abs
                        | Function::Sign
                        | Function::Min
                        | Function::Max
                        | Function::Sqrt
                        | Function::Asin
                        | Function::Acos
                        | Function::Atan
                        | Function::Ln
                        | Function::Log
                        | Function::Log2
                        | Function::Hypot
                ) || arguments.iter().any(has_splitting_construct)
            }
            Expr::Series { term, from, to, .. } => {
                has_splitting_construct(term)
                    || has_splitting_construct(from)
                    || has_splitting_construct(to)
            }
            Expr::Flow(_) => false,
        }
    })
}
