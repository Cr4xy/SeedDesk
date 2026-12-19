//! Conservative, viewport-independent proof of real-valuedness via checked exact polynomial algebra
//! that cancels conjugate pairs; unsupported functions, budget overflows, and iteration slots stay
//! unknown and get complex colouring.

use crate::exact::Ratio;
use crate::expr::{BinaryOp, Expr, Function, Var};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Nonnegative,
    Real,
    Unknown,
}

pub fn real(expr: &Expr) -> bool {
    classify(expr) != Kind::Unknown
}

fn integer(expr: &Expr) -> Option<i32> {
    crate::work::grow(|| {
        let value = match expr {
            Expr::Number(value) => *value,
            Expr::Negate(inner) => {
                if let Expr::Number(value) = **inner {
                    -value
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        (value.is_finite() && value.fract() == 0.0 && value.abs() <= 1024.0).then_some(value as i32)
    })
}

fn classify(expr: &Expr) -> Kind {
    Classifier::default().classify(expr)
}

#[derive(Default)]
struct Classifier {
    // Opt-in regression instrumentation, shared with guarded-stack continuations.
    #[cfg(test)]
    visits: Option<std::sync::atomic::AtomicUsize>,
}

impl Classifier {
    fn classify(&self, expr: &Expr) -> Kind {
        crate::work::checkpoint();
        #[cfg(test)]
        if let Some(visits) = &self.visits {
            visits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        crate::work::grow(|| {
            use Kind::{Nonnegative as N, Real as R, Unknown as U};
            let structural = match expr {
                Expr::Number(value) if !value.is_nan() => {
                    if *value >= 0.0 {
                        N
                    } else {
                        R
                    }
                }
                Expr::Decimal { .. } | Expr::Constant(_) => N,
                Expr::Variable(_) | Expr::AngleUnit => R,
                Expr::Negate(inner) | Expr::Factorial(inner) => {
                    if self.classify(inner) != U {
                        R
                    } else {
                        U
                    }
                }
                Expr::Binary { op, left, right } => {
                    let a = self.classify(left);
                    let b = self.classify(right);
                    match op {
                        BinaryOp::OddRootPower { odd_numerator } => {
                            if a == U {
                                U
                            } else if a == N || !odd_numerator {
                                N
                            } else {
                                R
                            }
                        }
                        BinaryOp::Power => match integer(right) {
                            Some(power) if a != U => {
                                if a == N || power % 2 == 0 {
                                    N
                                } else {
                                    R
                                }
                            }
                            _ => U,
                        },
                        _ if a == U || b == U => U,
                        BinaryOp::Add | BinaryOp::Multiply | BinaryOp::Divide
                            if a == N && b == N =>
                        {
                            N
                        }
                        BinaryOp::Multiply if left == right => N,
                        BinaryOp::Add
                        | BinaryOp::Subtract
                        | BinaryOp::Multiply
                        | BinaryOp::Divide
                        | BinaryOp::Remainder => R,
                    }
                }
                Expr::Call {
                    function,
                    arguments,
                } => {
                    use Function::*;
                    // Each rule asks only for its own summary. Stop at its
                    // first counterexample, classifying each needed child once.
                    match function {
                        Abs => N,
                        Re | Im | Arg => R,
                        Sqrt if arguments.first().is_some_and(|arg| self.classify(arg) == N) => N,
                        Ln | Log | Log2 if arguments.iter().all(|arg| self.classify(arg) == N) => R,
                        Hypot | Exp | Cosh
                            if arguments.iter().all(|arg| self.classify(arg) != U) =>
                        {
                            N
                        }
                        Sin | Cos | Tan | Atan | Sinh | Tanh | Cbrt | Conj | Sign | Floor
                        | Ceil | Round | Atan2 | Min | Max | Modulo | Gcd | Lcm | IsPrime
                        | PrimePi | Mobius | BesselJ | HypotSlope | Midpoint | QuotientReal
                        | QuotientImag
                            if arguments.iter().all(|arg| self.classify(arg) != U) =>
                        {
                            R
                        }
                        _ => U,
                    }
                }
                _ => U,
            };
            if structural != U {
                return structural;
            }
            algebra(expr).unwrap_or(U)
        })
    }
}

#[derive(Clone, Copy)]
struct Coefficient {
    re: Ratio,
    im: Ratio,
}
impl Coefficient {
    const ZERO: Self = Self {
        re: Ratio::ZERO,
        im: Ratio::ZERO,
    };
    const ONE: Self = Self {
        re: Ratio::ONE,
        im: Ratio::ZERO,
    };
    fn plus(self, other: Self) -> Option<Self> {
        Some(Self {
            re: self.re.plus(other.re)?,
            im: self.im.plus(other.im)?,
        })
    }
    fn negated(self) -> Option<Self> {
        Some(Self {
            re: self.re.negated()?,
            im: self.im.negated()?,
        })
    }
    fn conjugated(self) -> Option<Self> {
        Some(Self {
            re: self.re,
            im: self.im.negated()?,
        })
    }
    fn times(self, other: Self) -> Option<Self> {
        Some(Self {
            re: self.re.times(other.re)?.minus(self.im.times(other.im)?)?,
            im: self.re.times(other.im)?.plus(self.im.times(other.re)?)?,
        })
    }
    fn zero(self) -> bool {
        self.re.is_zero() && self.im.is_zero()
    }
}

#[derive(Clone)]
struct Polynomial(BTreeMap<(u16, u16), Coefficient>);
impl Polynomial {
    fn term(powers: (u16, u16), value: Coefficient) -> Self {
        Self(if value.zero() {
            BTreeMap::new()
        } else {
            BTreeMap::from([(powers, value)])
        })
    }
    fn one() -> Self {
        Self::term((0, 0), Coefficient::ONE)
    }
    fn mapped(&self, with: fn(Coefficient) -> Option<Coefficient>) -> Option<Self> {
        Some(Self(
            self.0
                .iter()
                .map(|(power, value)| Some((*power, with(*value)?)))
                .collect::<Option<_>>()?,
        ))
    }
    fn insert(&mut self, power: (u16, u16), value: Coefficient) -> Option<()> {
        let value = self
            .0
            .get(&power)
            .copied()
            .unwrap_or(Coefficient::ZERO)
            .plus(value)?;
        if value.zero() {
            self.0.remove(&power);
        } else {
            self.0.insert(power, value);
        }
        // Limits bound proof work, never the expression or its evaluation.
        (self.0.len() <= 256).then_some(())
    }
    fn plus(mut self, other: &Self) -> Option<Self> {
        for (power, value) in &other.0 {
            crate::work::checkpoint();
            self.insert(*power, *value)?;
        }
        Some(self)
    }
    fn times(&self, other: &Self, budget: &mut usize) -> Option<Self> {
        let mut product = Self(BTreeMap::new());
        for ((x, y), value) in &self.0 {
            crate::work::checkpoint();
            for ((u, v), other) in &other.0 {
                crate::work::checkpoint();
                *budget = budget.checked_sub(1)?;
                product.insert(
                    (x.checked_add(*u)?, y.checked_add(*v)?),
                    value.times(*other)?,
                )?;
            }
        }
        Some(product)
    }
    fn kind(&self) -> Kind {
        if self.0.values().any(|value| !value.im.is_zero()) {
            return Kind::Unknown;
        }
        if self
            .0
            .iter()
            .all(|((x, y), value)| x % 2 == 0 && y % 2 == 0 && !value.re.is_negative())
        {
            Kind::Nonnegative
        } else {
            Kind::Real
        }
    }
}

struct Fraction {
    top: Polynomial,
    bottom: Polynomial,
}
impl Fraction {
    fn of(top: Polynomial) -> Self {
        Self {
            top,
            bottom: Polynomial::one(),
        }
    }
    fn times(self, other: Self, budget: &mut usize) -> Option<Self> {
        Some(Self {
            top: self.top.times(&other.top, budget)?,
            bottom: self.bottom.times(&other.bottom, budget)?,
        })
    }
    fn raised(self, exponent: i32, budget: &mut usize) -> Option<Self> {
        let mut base = if exponent < 0 {
            Self {
                top: self.bottom,
                bottom: self.top,
            }
        } else {
            self
        };
        let mut count = exponent.unsigned_abs();
        let mut result = Self::of(Polynomial::one());
        while count > 0 {
            crate::work::checkpoint();
            if count & 1 != 0 {
                result = result.times(
                    Self {
                        top: base.top.clone(),
                        bottom: base.bottom.clone(),
                    },
                    budget,
                )?;
            }
            count >>= 1;
            if count > 0 {
                base = Self {
                    top: base.top.times(&base.top, budget)?,
                    bottom: base.bottom.times(&base.bottom, budget)?,
                };
            }
        }
        Some(result)
    }
}

fn fraction(expr: &Expr, budget: &mut usize) -> Option<Fraction> {
    crate::work::checkpoint();
    crate::work::grow(|| {
        *budget = budget.checked_sub(1)?;
        match expr {
            Expr::Number(value) => Some(Fraction::of(Polynomial::term(
                (0, 0),
                Coefficient {
                    re: Ratio::from_binary(*value)?,
                    im: Ratio::ZERO,
                },
            ))),
            Expr::Decimal { digits, exp10, .. } => Some(Fraction::of(Polynomial::term(
                (0, 0),
                Coefficient {
                    re: crate::exact::ratio_from_decimal(digits, *exp10)?,
                    im: Ratio::ZERO,
                },
            ))),
            Expr::Constant(constant) => Some(Fraction::of(Polynomial::term(
                (0, 0),
                Coefficient {
                    re: Ratio::from_binary(constant.value())?,
                    im: Ratio::ZERO,
                },
            ))),
            Expr::Imaginary => Some(Fraction::of(Polynomial::term(
                (0, 0),
                Coefficient {
                    re: Ratio::ZERO,
                    im: Ratio::ONE,
                },
            ))),
            Expr::Variable(var) => Some(Fraction::of(Polynomial::term(
                match var {
                    Var::X => (1, 0),
                    Var::Y => (0, 1),
                },
                Coefficient::ONE,
            ))),
            Expr::Negate(inner) => {
                let value = fraction(inner, budget)?;
                Some(Fraction {
                    top: value.top.mapped(Coefficient::negated)?,
                    bottom: value.bottom,
                })
            }
            Expr::Call {
                function: Function::Conj,
                arguments,
            } => {
                let value = fraction(arguments.first()?, budget)?;
                Some(Fraction {
                    top: value.top.mapped(Coefficient::conjugated)?,
                    bottom: value.bottom.mapped(Coefficient::conjugated)?,
                })
            }
            Expr::Binary {
                op: BinaryOp::Power,
                left,
                right,
            } => fraction(left, budget)?.raised(integer(right)?, budget),
            Expr::Binary { op, left, right } => {
                let a = fraction(left, budget)?;
                let b = fraction(right, budget)?;
                match op {
                    BinaryOp::Add | BinaryOp::Subtract => {
                        let left = a.top.times(&b.bottom, budget)?;
                        let mut right = b.top.times(&a.bottom, budget)?;
                        if *op == BinaryOp::Subtract {
                            right = right.mapped(Coefficient::negated)?;
                        }
                        Some(Fraction {
                            top: left.plus(&right)?,
                            bottom: a.bottom.times(&b.bottom, budget)?,
                        })
                    }
                    BinaryOp::Multiply => a.times(b, budget),
                    BinaryOp::Divide => a.times(
                        Fraction {
                            top: b.bottom,
                            bottom: b.top,
                        },
                        budget,
                    ),
                    _ => None,
                }
            }
            _ => None,
        }
    })
}

fn algebra(expr: &Expr) -> Option<Kind> {
    crate::work::grow(|| {
        let mut budget = 4096;
        let value = fraction(expr, &mut budget)?;
        if value.bottom.0.is_empty() {
            return None;
        }
        // Multiply by the conjugate denominator. Its squared norm is positive
        // wherever the original fraction is defined, so this proves both reality
        // and (when every remaining monomial is nonnegative) the sign.
        let numerator = value
            .top
            .times(&value.bottom.mapped(Coefficient::conjugated)?, &mut budget)?;
        Some(numerator.kind())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        assert_cancelled,
        ast::{call, num, var},
        parse_expr,
    };
    use std::sync::atomic::Ordering;

    fn kind(line: &str) -> Kind {
        classify(&parse_expr(line))
    }

    fn nested_calls(depth: usize) -> String {
        (0..depth).fold("x+y".to_owned(), |inner, level| {
            format!("{}({inner})", if level % 2 == 0 { "sin" } else { "cos" })
        })
    }

    fn counted(expr: &Expr) -> (Kind, usize) {
        let classifier = Classifier {
            visits: Some(std::sync::atomic::AtomicUsize::new(0)),
        };
        let kind = classifier.classify(expr);
        (
            kind,
            classifier.visits.as_ref().unwrap().load(Ordering::Relaxed),
        )
    }

    fn assert_real_and_unknown(real: &[&str], unknown: &[&str]) {
        for &line in real {
            assert!(kind(line) != Kind::Unknown, "{line}");
        }
        for &line in unknown {
            assert!(kind(line) == Kind::Unknown, "{line}");
        }
    }

    #[test]
    fn nested_real_calls_visit_each_node_once_including_continuations() {
        // The larger tree crosses the guarded-stack continuation boundary.
        // The counter belongs to the traversal, including that fresh stack.
        for (depth, contexts) in [(0, 1), (1, 1), (40, 1), (160, 2)] {
            let expr = parse_expr(&nested_calls(depth));
            let nodes = depth + 3;
            // One permit per node plus entry into the job context and, for
            // the deep fixture, the continuation's carried context. Duplicate
            // traversal fails without waiting for it to grow exponentially.
            let actual = crate::work::with_checkpoints(nodes + contexts, || counted(&expr));
            assert_eq!(actual, (Kind::Real, nodes));
        }
    }

    #[test]
    fn argument_summaries_stop_when_the_rule_is_settled() {
        fn unsupported() -> Expr {
            (0..160).fold(Expr::Imaginary, |inner, _| call(Function::Sin, vec![inner]))
        }
        for (function, kind) in [
            (Function::Abs, Kind::Nonnegative),
            (Function::Re, Kind::Real),
            (Function::Im, Kind::Real),
            (Function::Arg, Kind::Real),
        ] {
            assert_eq!(counted(&call(function, vec![unsupported()])), (kind, 1));
        }
        assert_eq!(
            counted(&call(Function::Sqrt, vec![num(1.0), unsupported()])),
            (Kind::Nonnegative, 2)
        );
        assert_eq!(
            counted(&call(Function::Sqrt, vec![var(Var::X), unsupported()])),
            (Kind::Unknown, 2)
        );
        for function in [Function::Ln, Function::Log, Function::Log2] {
            assert_eq!(
                counted(&call(function, vec![var(Var::X), unsupported()])),
                (Kind::Unknown, 2),
                "{function:?}"
            );
        }
        for function in [
            Function::Sin,
            Function::Hypot,
            Function::Exp,
            Function::Cosh,
            Function::Min,
            Function::HypotSlope,
            Function::Midpoint,
            Function::QuotientReal,
            Function::QuotientImag,
        ] {
            assert_eq!(
                counted(&call(function, vec![Expr::Imaginary, unsupported()])),
                (Kind::Unknown, 2),
                "{function:?}"
            );
        }
    }

    #[test]
    fn call_rules_keep_nonnegative_guards_and_empty_defaults() {
        for function in [Function::Ln, Function::Log, Function::Log2] {
            assert_eq!(counted(&call(function, Vec::new())), (Kind::Real, 1));
            assert_eq!(
                counted(&call(function, vec![num(2.0), num(0.0)])),
                (Kind::Real, 3)
            );
            for arg in [num(-1.0), num(f64::NAN), var(Var::Y)] {
                assert_eq!(
                    classify(&call(function, vec![num(2.0), arg])),
                    Kind::Unknown
                );
            }
            for value in [0.0, -0.0, 1.0 - f64::EPSILON, 1.0, 1.0 + f64::EPSILON] {
                assert_eq!(classify(&call(function, vec![num(value)])), Kind::Real);
            }
        }
        for (function, kind) in [
            (Function::Abs, Kind::Nonnegative),
            (Function::Re, Kind::Real),
            (Function::Im, Kind::Real),
            (Function::Arg, Kind::Real),
            (Function::Sqrt, Kind::Unknown),
            (Function::Hypot, Kind::Nonnegative),
            (Function::Exp, Kind::Nonnegative),
            (Function::Cosh, Kind::Nonnegative),
            (Function::Sin, Kind::Real),
            (Function::Min, Kind::Real),
        ] {
            // These direct ASTs preserve the classifier's existing defaults;
            // the parser independently enforces the written function's arity.
            assert_eq!(counted(&call(function, Vec::new())), (kind, 1));
        }
        for function in [
            Function::HypotSlope,
            Function::Midpoint,
            Function::QuotientReal,
            Function::QuotientImag,
        ] {
            let (minimum, _) = function.arity();
            let mut arguments: Vec<_> = (0..minimum).map(|_| var(Var::X)).collect();
            assert_eq!(
                counted(&call(function, arguments.clone())),
                (Kind::Real, minimum + 1)
            );
            arguments[minimum - 1] = Expr::Imaginary;
            assert_eq!(classify(&call(function, arguments)), Kind::Unknown);
        }
    }

    #[test]
    fn entry_checkpoints_cancel_structural_proofs_on_both_stack_paths() {
        for (depth, permits) in [(40, 12), (160, 140)] {
            let expr = parse_expr(&nested_calls(depth));
            let classifier = Classifier {
                visits: Some(std::sync::atomic::AtomicUsize::new(0)),
            };
            assert_cancelled(permits, || classifier.classify(&expr));
            let visits = classifier.visits.as_ref().unwrap().load(Ordering::Relaxed);
            assert!(visits < depth + 3, "the proof must be interrupted");
            if depth == 40 {
                assert_eq!(visits, permits - 1, "one permit enters the job context");
            } else {
                assert!(visits > 128, "cancellation reaches the fresh stack");
            }
        }
    }

    #[test]
    fn fraction_entry_checks_cancellation_before_a_cheap_proof() {
        let expr = num(1.0);
        assert_cancelled(1, || fraction(&expr, &mut 4096));
    }

    #[test]
    fn conjugate_polynomials_and_rationals_cancel_exactly() {
        assert_real_and_unknown(
            &[
                "z*conj(z)",
                "(z+conj(z))/2",
                "(z-conj(z))/(2i)",
                "(z*conj(z))/(1+z*conj(z))",
                "sqrt(z*conj(z))",
            ],
            &[
                "sqrt(9-z*conj(z))",
                "ln(re(z))",
                "asin(re(z))",
                "re(z)^0.5",
                "gamma(re(z))+im(z)",
                "z+1e-30i",
            ],
        );
    }

    #[test]
    fn sign_proofs_keep_only_safe_branches_real() {
        assert_real_and_unknown(
            &[
                "abs(z)",
                "re(z)",
                "im(z)",
                "arg(z)",
                "hypot(re(z),im(z))",
                "ln(abs(z))",
                "sqrt(abs(z))",
                "ln(x^2+y^2)",
                "re(z)^-2",
                "re(z)^3",
                "sin(re(z))+cos(im(z))",
            ],
            &[
                "ln(9-abs(z)^2)",
                "acos(re(z))",
                "iterate(w^2+z,w,i,2)",
                "zeta(z)",
                "sqrt(9-abs(z)^2)",
            ],
        );
    }

    #[test]
    fn exact_coefficients_do_not_reinterpret_rounded_decimals() {
        assert!(kind("(0.1+0.2-0.3)*i+x+y") == Kind::Unknown);
        assert!(kind("(0.5+0.25-0.75)*i+x+y") == Kind::Real);
        assert!(kind("pi*(x+i*y)*(x-i*y)") == Kind::Nonnegative);
        assert!(Ratio::from_binary(1e308).is_none());
        assert!(Ratio::from_binary(f64::from_bits(1)).is_none());
    }
}
