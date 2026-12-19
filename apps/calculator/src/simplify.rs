//! Rewrites closed constant real Expr into canonical Sum-of-Prod form with O(1) bottom-up Domain
//! caching.
//! Non-finite or unproven operations stay in Term::RawBinary (Domain::Unknown) so 0/0, inf - inf,
//! sqrt(-1)^2, and (-2)^(1/2)*(-2)^(1/2) never cancel into finite values.

use std::cmp::Ordering;

use crate::exact::{self, Ratio};
use crate::expr::{BinaryOp, Constant, Expr, Function, Series};

/// Largest input expression size this optimizer will inspect before declining
/// cleanly to the existing evaluators.
const MAX_INPUT_NODES: usize = 64_000;

/// Upper bound on rewrite steps for one expression so pathological trees never
/// stall the calculator worker.
const MAX_STEPS: usize = 250_000;

const MAX_EXPAND_POWER: i128 = 6;

const MAX_EXPAND_TERMS: usize = 32;

/// Largest difference `|n - m|` for cancelling integer factorial ratios `n!/m!`.
const MAX_FACTORIAL_DIFF: i128 = 64;

const SMALL_POWER_FOLD_EXP: i128 = 16;

/// Largest numerator or denominator magnitude folded from a power into `Ratio`.
const SMALL_POWER_FOLD_LIMIT: u128 = 1_000_000;

/// Cap keeps 16-digit decimal constants (e, pi) from being prime-factored.
const MAX_FACTOR_BASE: u128 = 1_000_000;

const MAX_LOG_EXPAND_FACTORS: usize = 8;

const SMALL_PRIMES: &[u128] = &[
    2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53, 59, 61, 67, 71, 73, 79, 83, 89, 97,
    101, 103, 107, 109, 113, 127, 131, 137, 139, 149, 151, 157, 163, 167, 173, 179, 181, 191, 193,
    197, 199, 211, 223, 227, 229, 233, 239, 241, 251, 257, 263, 269, 271, 277, 281, 283, 293, 307,
    311, 313, 317, 331, 337, 347, 349, 353, 359, 367, 373, 379, 383, 389, 397, 401, 409, 419, 421,
    431, 433, 439, 443, 449, 457, 461, 463, 467, 479, 487, 491, 499, 503, 509, 521, 523, 541, 547,
    557, 563, 569, 571, 577, 587, 593, 599, 601, 607, 613, 617, 619, 631, 641, 643, 647, 653, 659,
    661, 673, 677, 683, 691, 701, 709, 719, 727, 733, 739, 743, 751, 757, 761, 769, 773, 787, 797,
    809, 811, 821, 823, 827, 829, 839, 853, 857, 859, 863, 877, 881, 883, 887, 907, 911, 919, 929,
    937, 941, 947, 953, 967, 971, 977, 983, 991, 997,
];

/// Domain-preserving simplification for closed constant real expressions; returns None on
/// variables, complex terms, budget exhaustion, or no change so the caller evaluates the original
/// tree.
pub(crate) fn simplify(expr: &Expr) -> Option<Expr> {
    let mut remaining = MAX_INPUT_NODES;
    if !eligible(expr, &mut remaining) {
        return None;
    }
    let mut simplifier = Simplifier {
        steps: MAX_STEPS,
        changed: false,
    };
    let node = simplifier.lower_expr(expr).ok()?;
    if !simplifier.changed {
        return None;
    }
    Some(to_expr(node))
}

fn eligible(expr: &Expr, remaining: &mut usize) -> bool {
    crate::work::grow(|| {
        crate::work::checkpoint();
        let Some(next) = remaining.checked_sub(1) else {
            return false;
        };
        *remaining = next;
        match expr {
            Expr::Number(_) | Expr::Decimal { .. } | Expr::Constant(_) | Expr::AngleUnit => true,
            Expr::Variable(_) | Expr::Imaginary | Expr::Index(_) => false,
            Expr::Negate(inner) | Expr::Factorial(inner) => eligible(inner, remaining),
            Expr::Binary { left, right, .. } => {
                eligible(left, remaining) && eligible(right, remaining)
            }
            Expr::Call { arguments, .. } => arguments.iter().all(|arg| eligible(arg, remaining)),
            Expr::Series { term, from, to, .. } => {
                !term.is_complex()
                    && term.variables().is_empty()
                    && eligible(from, remaining)
                    && eligible(to, remaining)
            }
            Expr::Flow(flow) => {
                !flow.parts().any(Expr::is_complex)
                    && flow.parts().all(|part| part.variables().is_empty())
            }
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Domain {
    PosFinite,
    Zero,
    NegFinite,
    NonNegFinite,
    NonZeroFinite,
    Finite,
    Unknown,
}

impl Domain {
    const fn is_finite(self) -> bool {
        !matches!(self, Self::Unknown)
    }

    const fn is_positive_finite(self) -> bool {
        matches!(self, Self::PosFinite)
    }

    const fn is_nonnegative_finite(self) -> bool {
        matches!(self, Self::PosFinite | Self::Zero | Self::NonNegFinite)
    }

    const fn is_negative_finite(self) -> bool {
        matches!(self, Self::NegFinite)
    }

    const fn is_nonzero_finite(self) -> bool {
        matches!(
            self,
            Self::PosFinite | Self::NegFinite | Self::NonZeroFinite
        )
    }

    const fn is_zero(self) -> bool {
        matches!(self, Self::Zero)
    }

    const fn from_ratio(ratio: Ratio) -> Self {
        if ratio.is_zero() {
            Self::Zero
        } else if ratio.is_positive() {
            Self::PosFinite
        } else {
            Self::NegFinite
        }
    }

    const fn from_float(value: f64) -> Self {
        if !value.is_finite() {
            Self::Unknown
        } else if value == 0.0 {
            Self::Zero
        } else if value > 0.0 {
            Self::PosFinite
        } else {
            Self::NegFinite
        }
    }

    const fn negated(self) -> Self {
        match self {
            Self::PosFinite => Self::NegFinite,
            Self::NegFinite => Self::PosFinite,
            Self::Zero => Self::Zero,
            Self::NonZeroFinite => Self::NonZeroFinite,
            Self::NonNegFinite | Self::Finite => Self::Finite,
            Self::Unknown => Self::Unknown,
        }
    }

    const fn add(self, other: Self) -> Self {
        use Domain::*;
        match (self, other) {
            (Unknown, _) | (_, Unknown) => Unknown,
            (Zero, d) | (d, Zero) => d,
            (PosFinite, PosFinite | NonNegFinite) | (NonNegFinite, PosFinite) => PosFinite,
            (NegFinite, NegFinite) => NegFinite,
            (NonNegFinite, NonNegFinite) => NonNegFinite,
            _ => Finite,
        }
    }

    const fn mul(self, other: Self) -> Self {
        use Domain::*;
        match (self, other) {
            (Unknown, _) | (_, Unknown) => Unknown,
            (Zero, _) | (_, Zero) => Zero,
            (PosFinite, PosFinite) | (NegFinite, NegFinite) => PosFinite,
            (PosFinite, NegFinite) | (NegFinite, PosFinite) => NegFinite,
            (PosFinite | NonNegFinite, NonNegFinite) | (NonNegFinite, PosFinite) => NonNegFinite,
            (PosFinite | NegFinite | NonZeroFinite, PosFinite | NegFinite | NonZeroFinite) => {
                NonZeroFinite
            }
            _ => Finite,
        }
    }

    const fn meet_minmax(self, other: Self) -> Self {
        use Domain::*;
        match (self, other) {
            (Unknown, _) | (_, Unknown) => Unknown,
            (PosFinite, PosFinite) => PosFinite,
            (Zero, Zero) => Zero,
            (NegFinite, NegFinite) => NegFinite,
            (PosFinite | Zero | NonNegFinite, PosFinite | Zero | NonNegFinite) => NonNegFinite,
            (PosFinite | NegFinite | NonZeroFinite, PosFinite | NegFinite | NonZeroFinite) => {
                NonZeroFinite
            }
            _ => Finite,
        }
    }
}

#[derive(Clone, Debug)]
struct Node {
    term: Term,
    domain: Domain,
}

#[derive(Clone, Debug)]
enum Term {
    Rat(Ratio),
    Float(f64),
    /// `constant + Σ (coeff_i * atom_i)` with finite atoms, nonzero coeffs,
    /// sorted canonically with unique keys.
    Sum {
        constant: Ratio,
        terms: Vec<(Node, Ratio)>,
    },
    /// `coeff * ∏ (base_i ^ exp_i)` with nonzero `coeff` and finite factors,
    /// sorted canonically by `base_i`.
    Prod {
        coeff: Ratio,
        factors: Vec<(Node, Node)>,
    },
    Neg(Box<Node>),
    Fact(Box<Node>),
    OddPow {
        base: Box<Node>,
        exp: Box<Node>,
        odd_numerator: bool,
    },
    RawBinary {
        op: BinaryOp,
        left: Box<Node>,
        right: Box<Node>,
    },
    Call {
        function: Function,
        args: Vec<Node>,
    },
    Opaque(Box<Expr>),
}

impl Drop for Node {
    fn drop(&mut self) {
        if matches!(self.term, Term::Rat(_) | Term::Float(_)) {
            return;
        }
        fn detach(term: Term, pending: &mut Vec<Term>) {
            match term {
                Term::Sum { terms, .. } => {
                    for (node, _) in terms {
                        pending.push(node.take_term());
                    }
                }
                Term::Prod { factors, .. } => {
                    for (base, exp) in factors {
                        pending.push(base.take_term());
                        pending.push(exp.take_term());
                    }
                }
                Term::Neg(inner) | Term::Fact(inner) => {
                    pending.push((*inner).take_term());
                }
                Term::OddPow { base, exp, .. }
                | Term::RawBinary {
                    left: base,
                    right: exp,
                    ..
                } => {
                    pending.push((*base).take_term());
                    pending.push((*exp).take_term());
                }
                Term::Call { args, .. } => {
                    for arg in args {
                        pending.push(arg.take_term());
                    }
                }
                Term::Rat(_) | Term::Float(_) | Term::Opaque(_) => {}
            }
        }
        let root = std::mem::replace(&mut self.term, Term::Rat(Ratio::ZERO));
        let mut pending = Vec::new();
        detach(root, &mut pending);
        while let Some(term) = pending.pop() {
            detach(term, &mut pending);
        }
    }
}

impl Node {
    fn take_term(mut self) -> Term {
        std::mem::replace(&mut self.term, Term::Rat(Ratio::ZERO))
    }
    const fn rat(value: Ratio) -> Self {
        Self {
            term: Term::Rat(value),
            domain: Domain::from_ratio(value),
        }
    }

    const fn float(value: f64) -> Self {
        Self {
            term: Term::Float(value),
            domain: Domain::from_float(value),
        }
    }

    const fn as_ratio(&self) -> Option<Ratio> {
        match self.term {
            Term::Rat(ratio) => Some(ratio),
            _ => None,
        }
    }

    fn is_one(&self) -> bool {
        matches!(self.term, Term::Rat(ratio) if ratio.is_one())
    }

    fn is_neg_one(&self) -> bool {
        matches!(self.term, Term::Rat(ratio) if ratio.as_whole() == Some(-1))
    }

    fn is_whole(&self, expected: i128) -> bool {
        matches!(self.term, Term::Rat(ratio) if ratio.as_whole() == Some(expected))
    }
}

impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Node {}

impl PartialOrd for Node {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Node {
    fn cmp(&self, other: &Self) -> Ordering {
        cmp_term(&self.term, &other.term)
    }
}

fn cmp_ratio(left: Ratio, right: Ratio) -> Ordering {
    left.numerator()
        .cmp(&right.numerator())
        .then_with(|| left.denominator().cmp(&right.denominator()))
}

fn term_rank(term: &Term) -> u8 {
    match term {
        Term::Rat(_) => 0,
        Term::Float(_) => 1,
        Term::Opaque(_) => 2,
        Term::Call { .. } => 3,
        Term::Fact(_) => 4,
        Term::Neg(_) => 5,
        Term::OddPow { .. } => 6,
        Term::RawBinary { .. } => 7,
        Term::Prod { .. } => 8,
        Term::Sum { .. } => 9,
    }
}

fn cmp_term(left: &Term, right: &Term) -> Ordering {
    crate::work::grow(|| {
        let rank = term_rank(left).cmp(&term_rank(right));
        if rank != Ordering::Equal {
            return rank;
        }
        match (left, right) {
            (Term::Rat(a), Term::Rat(b)) => cmp_ratio(*a, *b),
            (Term::Float(a), Term::Float(b)) => a.total_cmp(b),
            (Term::Opaque(a), Term::Opaque(b)) => cmp_expr(a, b),
            (
                Term::Call {
                    function: fa,
                    args: aa,
                },
                Term::Call {
                    function: fb,
                    args: ab,
                },
            ) => (*fa as u8).cmp(&(*fb as u8)).then_with(|| aa.cmp(ab)),
            (Term::Fact(a), Term::Fact(b)) | (Term::Neg(a), Term::Neg(b)) => a.cmp(b),
            (
                Term::OddPow {
                    base: ba,
                    exp: ea,
                    odd_numerator: oa,
                },
                Term::OddPow {
                    base: bb,
                    exp: eb,
                    odd_numerator: ob,
                },
            ) => oa.cmp(ob).then_with(|| ba.cmp(bb)).then_with(|| ea.cmp(eb)),
            (
                Term::RawBinary {
                    op: oa,
                    left: la,
                    right: ra,
                },
                Term::RawBinary {
                    op: ob,
                    left: lb,
                    right: rb,
                },
            ) => cmp_binary_op(*oa, *ob)
                .then_with(|| la.cmp(lb))
                .then_with(|| ra.cmp(rb)),
            (
                Term::Prod {
                    coeff: ca,
                    factors: fa,
                },
                Term::Prod {
                    coeff: cb,
                    factors: fb,
                },
            ) => fa.cmp(fb).then_with(|| cmp_ratio(*ca, *cb)),
            (
                Term::Sum {
                    constant: ca,
                    terms: ta,
                },
                Term::Sum {
                    constant: cb,
                    terms: tb,
                },
            ) => cmp_ratio(*ca, *cb).then_with(|| {
                ta.len().cmp(&tb.len()).then_with(|| {
                    for ((na, ra), (nb, rb)) in ta.iter().zip(tb.iter()) {
                        let ord = na.cmp(nb).then_with(|| cmp_ratio(*ra, *rb));
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                    Ordering::Equal
                })
            }),
            _ => unreachable!("matching ranks always match variants"),
        }
    })
}

fn cmp_binary_op(left: BinaryOp, right: BinaryOp) -> Ordering {
    let key = |op: BinaryOp| match op {
        BinaryOp::Add => (0_u8, false),
        BinaryOp::Subtract => (1, false),
        BinaryOp::Multiply => (2, false),
        BinaryOp::Divide => (3, false),
        BinaryOp::Power => (4, false),
        BinaryOp::OddRootPower { odd_numerator } => (5, odd_numerator),
        BinaryOp::Remainder => (6, false),
    };
    key(left).cmp(&key(right))
}

fn cmp_expr(left: &Expr, right: &Expr) -> Ordering {
    crate::work::grow(|| {
        let rank = |expr: &Expr| match expr {
            Expr::Number(_) => 0_u8,
            Expr::Decimal { .. } => 12,
            Expr::Constant(_) => 1,
            Expr::Variable(_) => 2,
            Expr::AngleUnit => 3,
            Expr::Imaginary => 4,
            Expr::Index(_) => 5,
            Expr::Negate(_) => 6,
            Expr::Factorial(_) => 7,
            Expr::Binary { .. } => 8,
            Expr::Call { .. } => 9,
            Expr::Series { .. } => 10,
            Expr::Flow(_) => 11,
        };
        let ord = rank(left).cmp(&rank(right));
        if ord != Ordering::Equal {
            return ord;
        }
        match (left, right) {
            (Expr::Number(a), Expr::Number(b)) => a.total_cmp(b),
            (
                Expr::Decimal {
                    value: av,
                    digits: ad,
                    exp10: ae,
                },
                Expr::Decimal {
                    value: bv,
                    digits: bd,
                    exp10: be,
                },
            ) => ad
                .cmp(bd)
                .then_with(|| ae.cmp(be))
                .then_with(|| av.total_cmp(bv)),
            (Expr::Constant(a), Expr::Constant(b)) => a.cmp(b),
            (Expr::Variable(a), Expr::Variable(b)) => (*a as u8).cmp(&(*b as u8)),
            (Expr::AngleUnit, Expr::AngleUnit) | (Expr::Imaginary, Expr::Imaginary) => {
                Ordering::Equal
            }
            (Expr::Index(a), Expr::Index(b)) => a.cmp(b),
            (Expr::Negate(a), Expr::Negate(b)) | (Expr::Factorial(a), Expr::Factorial(b)) => {
                cmp_expr(a, b)
            }
            (
                Expr::Binary {
                    op: oa,
                    left: la,
                    right: ra,
                },
                Expr::Binary {
                    op: ob,
                    left: lb,
                    right: rb,
                },
            ) => cmp_binary_op(*oa, *ob)
                .then_with(|| cmp_expr(la, lb))
                .then_with(|| cmp_expr(ra, rb)),
            (
                Expr::Call {
                    function: fa,
                    arguments: aa,
                },
                Expr::Call {
                    function: fb,
                    arguments: ab,
                },
            ) => (*fa as u8).cmp(&(*fb as u8)).then_with(|| {
                aa.len().cmp(&ab.len()).then_with(|| {
                    for (x, y) in aa.iter().zip(ab.iter()) {
                        let o = cmp_expr(x, y);
                        if o != Ordering::Equal {
                            return o;
                        }
                    }
                    Ordering::Equal
                })
            }),
            (
                Expr::Series {
                    kind: ka,
                    slot: sa,
                    term: ta,
                    from: fa,
                    to: ua,
                },
                Expr::Series {
                    kind: kb,
                    slot: sb,
                    term: tb,
                    from: fb,
                    to: ub,
                },
            ) => (*ka as u8)
                .cmp(&(*kb as u8))
                .then_with(|| sa.cmp(sb))
                .then_with(|| cmp_expr(ta, tb))
                .then_with(|| cmp_expr(fa, fb))
                .then_with(|| cmp_expr(ua, ub)),
            (Expr::Flow(a), Expr::Flow(b)) => (a.motion as u8)
                .cmp(&(b.motion as u8))
                .then_with(|| a.slot.cmp(&b.slot))
                .then_with(|| a.names.cmp(&b.names))
                .then_with(|| cmp_expr_slice(&a.rates, &b.rates))
                .then_with(|| cmp_expr_slice(&a.start, &b.start))
                .then_with(|| cmp_expr(&a.from, &b.from))
                .then_with(|| cmp_expr(&a.to, &b.to))
                .then_with(|| cmp_expr_slice(&a.of, &b.of)),
            _ => unreachable!("matching ranks always match variants"),
        }
    })
}

fn cmp_expr_slice(left: &[Expr], right: &[Expr]) -> Ordering {
    left.len().cmp(&right.len()).then_with(|| {
        for (a, b) in left.iter().zip(right.iter()) {
            let ord = cmp_expr(a, b);
            if ord != Ordering::Equal {
                return ord;
            }
        }
        Ordering::Equal
    })
}

#[derive(Clone, Copy, Debug)]
struct Aborted;

struct Simplifier {
    steps: usize,
    changed: bool,
}

impl Simplifier {
    fn tick(&mut self) -> Result<(), Aborted> {
        crate::work::checkpoint();
        let Some(next) = self.steps.checked_sub(1) else {
            return Err(Aborted);
        };
        self.steps = next;
        Ok(())
    }

    fn lower_expr(&mut self, expr: &Expr) -> Result<Node, Aborted> {
        crate::work::grow(|| {
            self.tick()?;
            match expr {
                Expr::Number(value) => {
                    if !value.is_finite() {
                        Ok(Node::float(*value))
                    } else if *value == 0.0 {
                        if value.is_sign_negative() {
                            Ok(Node::float(*value))
                        } else {
                            Ok(Node::rat(Ratio::ZERO))
                        }
                    } else if let Some(ratio) = exact::decimal(*value) {
                        Ok(Node::rat(ratio))
                    } else {
                        Ok(Node::float(*value))
                    }
                }
                Expr::Decimal { digits, exp10, .. } => {
                    if let Some(ratio) = exact::ratio_from_decimal(digits, *exp10) {
                        Ok(Node::rat(ratio))
                    } else {
                        Ok(Node {
                            term: Term::Opaque(Box::new(expr.clone())),
                            domain: Domain::PosFinite,
                        })
                    }
                }
                Expr::Constant(constant) => Ok(Node {
                    term: Term::Opaque(Box::new(Expr::Constant(*constant))),
                    domain: Domain::PosFinite,
                }),
                Expr::AngleUnit => Ok(Node {
                    term: Term::Opaque(Box::new(Expr::AngleUnit)),
                    domain: Domain::PosFinite,
                }),
                Expr::Variable(_) | Expr::Imaginary | Expr::Index(_) => Err(Aborted),
                Expr::Series {
                    kind,
                    slot,
                    term,
                    from,
                    to,
                } => {
                    let from_node = self.lower_expr(from)?;
                    let to_node = self.lower_expr(to)?;
                    Ok(Node {
                        term: Term::Opaque(Box::new(Expr::Series {
                            kind: *kind,
                            slot: *slot,
                            term: term.clone(),
                            from: Box::new(to_expr(from_node)),
                            to: Box::new(to_expr(to_node)),
                        })),
                        domain: series_domain(*kind),
                    })
                }
                Expr::Flow(_) => Ok(Node {
                    term: Term::Opaque(Box::new(expr.clone())),
                    domain: Domain::Unknown,
                }),
                Expr::Negate(inner) => {
                    let inner = self.lower_expr(inner)?;
                    self.make_neg(inner)
                }
                Expr::Factorial(inner) => {
                    let inner = self.lower_expr(inner)?;
                    self.make_fact(inner)
                }
                Expr::Binary { op, left, right } => {
                    let left = self.lower_expr(left)?;
                    let right = self.lower_expr(right)?;
                    match *op {
                        BinaryOp::Add => self.make_add(left, right),
                        BinaryOp::Subtract => {
                            if !left.domain.is_finite() || !right.domain.is_finite() {
                                Ok(raw_binary(BinaryOp::Subtract, left, right))
                            } else {
                                let neg = self.make_neg(right)?;
                                self.make_add(left, neg)
                            }
                        }
                        BinaryOp::Multiply => self.make_mul(left, right),
                        BinaryOp::Divide => self.make_div(left, right),
                        BinaryOp::Power => self.make_pow(left, right),
                        BinaryOp::OddRootPower { odd_numerator } => {
                            self.make_odd_pow(left, right, odd_numerator)
                        }
                        BinaryOp::Remainder => Ok(raw_binary(BinaryOp::Remainder, left, right)),
                    }
                }
                Expr::Call {
                    function,
                    arguments,
                } => {
                    let mut args = Vec::with_capacity(arguments.len());
                    for argument in arguments {
                        args.push(self.lower_expr(argument)?);
                    }
                    self.make_call(*function, args)
                }
            }
        })
    }

    fn make_neg(&mut self, node: Node) -> Result<Node, Aborted> {
        crate::work::grow(|| {
            self.tick()?;
            if !node.domain.is_finite() {
                return Ok(Node {
                    domain: Domain::Unknown,
                    term: Term::Neg(Box::new(node)),
                });
            }
            let domain = node.domain;
            match node.take_term() {
                Term::Rat(ratio) => {
                    if ratio.is_zero() {
                        // Preserve `-(0)` as `Neg(0)` so `1 / (-0)` keeps its
                        // IEEE-754 sign unless absorbed into a larger sum/prod.
                        return Ok(Node {
                            term: Term::Neg(Box::new(Node::rat(Ratio::ZERO))),
                            domain: Domain::Zero,
                        });
                    }
                    if let Some(neg) = ratio.negated() {
                        Ok(Node::rat(neg))
                    } else {
                        Ok(Node {
                            domain: domain.negated(),
                            term: Term::Neg(Box::new(Node::rat(ratio))),
                        })
                    }
                }
                Term::Float(value) => Ok(Node::float(-value)),
                Term::Neg(inner) => {
                    self.changed = true;
                    Ok(*inner)
                }
                Term::Prod { coeff, factors } => {
                    if let Some(neg) = coeff.negated() {
                        Ok(Node {
                            domain: domain.negated(),
                            term: Term::Prod {
                                coeff: neg,
                                factors,
                            },
                        })
                    } else {
                        Ok(Node {
                            domain: domain.negated(),
                            term: Term::Neg(Box::new(Node {
                                term: Term::Prod { coeff, factors },
                                domain,
                            })),
                        })
                    }
                }
                Term::Sum { constant, terms } => {
                    let Some(neg_const) = constant.negated() else {
                        return Ok(Node {
                            domain: domain.negated(),
                            term: Term::Neg(Box::new(Node {
                                term: Term::Sum { constant, terms },
                                domain,
                            })),
                        });
                    };
                    let mut neg_terms = Vec::with_capacity(terms.len());
                    for (atom, coeff) in &terms {
                        let Some(neg_coeff) = coeff.negated() else {
                            return Ok(Node {
                                domain: domain.negated(),
                                term: Term::Neg(Box::new(Node {
                                    term: Term::Sum { constant, terms },
                                    domain,
                                })),
                            });
                        };
                        neg_terms.push((atom.clone(), neg_coeff));
                    }
                    Ok(Node {
                        domain: domain.negated(),
                        term: Term::Sum {
                            constant: neg_const,
                            terms: neg_terms,
                        },
                    })
                }
                other => {
                    let inner = Node {
                        term: other,
                        domain,
                    };
                    Ok(Node {
                        domain: inner.domain.negated(),
                        term: Term::Prod {
                            coeff: Ratio::from_whole(-1),
                            factors: vec![(inner, Node::rat(Ratio::ONE))],
                        },
                    })
                }
            }
        })
    }

    fn make_fact(&mut self, inner: Node) -> Result<Node, Aborted> {
        crate::work::grow(|| {
            self.tick()?;
            if inner.domain.is_zero() || inner.is_one() {
                self.changed = true;
                return Ok(Node::rat(Ratio::ONE));
            }
            let domain = if inner.domain.is_nonnegative_finite() {
                Domain::PosFinite
            } else {
                Domain::Unknown
            };
            Ok(Node {
                term: Term::Fact(Box::new(inner)),
                domain,
            })
        })
    }

    fn make_add(&mut self, left: Node, right: Node) -> Result<Node, Aborted> {
        crate::work::grow(|| {
            self.tick()?;
            if !left.domain.is_finite() || !right.domain.is_finite() {
                return Ok(raw_binary(BinaryOp::Add, left, right));
            }
            if left.domain.is_zero() {
                self.changed = true;
                return Ok(right);
            }
            if right.domain.is_zero() {
                self.changed = true;
                return Ok(left);
            }
            if let (Some(a), Some(b)) = (left.as_ratio(), right.as_ratio()) {
                if let Some(sum) = a.plus(b) {
                    self.changed = true;
                    return Ok(Node::rat(sum));
                }
            }

            let mut constant = Ratio::ZERO;
            let mut terms: Vec<(Node, Ratio)> = Vec::new();
            let mut overflow_atoms: Vec<Node> = Vec::new();
            self.push_summand(left, &mut constant, &mut terms, &mut overflow_atoms)?;
            self.push_summand(right, &mut constant, &mut terms, &mut overflow_atoms)?;
            if !overflow_atoms.is_empty() {
                let mut acc = self.finish_sum(constant, terms)?;
                for extra in overflow_atoms {
                    acc = raw_binary(BinaryOp::Add, acc, extra);
                }
                return Ok(acc);
            }
            self.finish_sum(constant, terms)
        })
    }

    fn push_summand(
        &mut self,
        node: Node,
        constant: &mut Ratio,
        terms: &mut Vec<(Node, Ratio)>,
        overflow_atoms: &mut Vec<Node>,
    ) -> Result<(), Aborted> {
        self.tick()?;
        let domain = node.domain;
        match node.take_term() {
            Term::Rat(ratio) => {
                if let Some(sum) = constant.plus(ratio) {
                    if !constant.is_zero() {
                        self.changed = true;
                    }
                    *constant = sum;
                } else {
                    overflow_atoms.push(Node::rat(ratio));
                }
            }
            Term::Sum {
                constant: sub_const,
                terms: sub_terms,
            } => {
                if !sub_const.is_zero() {
                    if let Some(sum) = constant.plus(sub_const) {
                        if !constant.is_zero() {
                            self.changed = true;
                        }
                        *constant = sum;
                    } else {
                        overflow_atoms.push(Node::rat(sub_const));
                    }
                }
                for (atom, coeff) in sub_terms {
                    self.insert_sum_term(atom, coeff, terms, overflow_atoms)?;
                }
            }
            Term::Prod { coeff, factors } => {
                let unit_domain = prod_factors_domain(&factors);
                let atom = if factors.len() == 1 && factors[0].1.is_one() {
                    factors.into_iter().next().unwrap().0
                } else {
                    Node {
                        term: Term::Prod {
                            coeff: Ratio::ONE,
                            factors,
                        },
                        domain: unit_domain,
                    }
                };
                self.insert_sum_term(atom, coeff, terms, overflow_atoms)?;
            }
            Term::Neg(inner) if inner.domain.is_zero() => {}
            other => {
                let atom = Node {
                    term: other,
                    domain,
                };
                self.insert_sum_term(atom, Ratio::ONE, terms, overflow_atoms)?;
            }
        }
        Ok(())
    }

    fn insert_sum_term(
        &mut self,
        atom: Node,
        coeff: Ratio,
        terms: &mut Vec<(Node, Ratio)>,
        overflow_atoms: &mut Vec<Node>,
    ) -> Result<(), Aborted> {
        self.tick()?;
        if coeff.is_zero() {
            self.changed = true;
            return Ok(());
        }
        match terms.binary_search_by(|(existing, _)| existing.cmp(&atom)) {
            Ok(index) => {
                if let Some(combined) = terms[index].1.plus(coeff) {
                    self.changed = true;
                    if combined.is_zero() {
                        terms.remove(index);
                    } else {
                        terms[index].1 = combined;
                    }
                } else {
                    let scaled = self.make_mul(Node::rat(coeff), atom)?;
                    overflow_atoms.push(scaled);
                }
            }
            Err(index) => terms.insert(index, (atom, coeff)),
        }
        Ok(())
    }

    fn finish_sum(
        &mut self,
        mut constant: Ratio,
        mut terms: Vec<(Node, Ratio)>,
    ) -> Result<Node, Aborted> {
        self.cancel_trig_hyperbolic_pairs(&mut constant, &mut terms)?;

        if terms.is_empty() {
            return Ok(Node::rat(constant));
        }
        if constant.is_zero() && terms.len() == 1 {
            let (atom, coeff) = terms.pop().unwrap();
            return if coeff.is_one() {
                Ok(atom)
            } else {
                self.make_mul(Node::rat(coeff), atom)
            };
        }

        let mut domain = Domain::from_ratio(constant);
        for (atom, coeff) in &terms {
            domain = domain.add(Domain::from_ratio(*coeff).mul(atom.domain));
        }
        Ok(Node {
            term: Term::Sum { constant, terms },
            domain,
        })
    }

    fn cancel_trig_hyperbolic_pairs(
        &mut self,
        constant: &mut Ratio,
        terms: &mut Vec<(Node, Ratio)>,
    ) -> Result<(), Aborted> {
        if terms.len() < 2 {
            return Ok(());
        }
        let mut idx = 0;
        while idx < terms.len() {
            self.tick()?;
            let Some((kind, arg)) = trig_square_atom(&terms[idx].0) else {
                idx += 1;
                continue;
            };
            if !arg.domain.is_finite() {
                idx += 1;
                continue;
            }
            let coeff = terms[idx].1;
            let (wanted_kind, wanted_coeff, delta) = match kind {
                SquareKind::Sin => (SquareKind::Cos, coeff, coeff),
                SquareKind::Cos => (SquareKind::Sin, coeff, coeff),
                SquareKind::Cosh => {
                    let Some(neg) = coeff.negated() else {
                        idx += 1;
                        continue;
                    };
                    (SquareKind::Sinh, neg, coeff)
                }
                SquareKind::Sinh => {
                    let Some(neg) = coeff.negated() else {
                        idx += 1;
                        continue;
                    };
                    (SquareKind::Cosh, neg, neg)
                }
            };
            let partner = ((idx + 1)..terms.len()).find(|&j| {
                terms[j].1 == wanted_coeff
                    && trig_square_atom(&terms[j].0).is_some_and(|(other_kind, other_arg)| {
                        other_kind == wanted_kind && other_arg == arg
                    })
            });
            if let Some(j) = partner {
                if let Some(next_const) = constant.plus(delta) {
                    *constant = next_const;
                    terms.remove(j);
                    terms.remove(idx);
                    self.changed = true;
                    continue;
                }
            }
            idx += 1;
        }
        Ok(())
    }

    fn make_div(&mut self, left: Node, right: Node) -> Result<Node, Aborted> {
        crate::work::grow(|| {
            self.tick()?;
            if !left.domain.is_finite() || !right.domain.is_nonzero_finite() {
                return Ok(raw_binary(BinaryOp::Divide, left, right));
            }
            if left.domain.is_zero() {
                self.changed = true;
                return Ok(Node::rat(Ratio::ZERO));
            }
            if right.is_one() {
                self.changed = true;
                return Ok(left);
            }
            if right.is_neg_one() {
                self.changed = true;
                return self.make_neg(left);
            }
            if let (Some(a), Some(b)) = (left.as_ratio(), right.as_ratio()) {
                if let Some(q) = a.divided_by(b) {
                    if !b.is_one()
                        && (q.denominator() != b.numerator() || q.numerator() != a.numerator())
                    {
                        self.changed = true;
                    }
                    return Ok(Node::rat(q));
                }
            }
            let inv = self.make_pow(right, Node::rat(Ratio::from_whole(-1)))?;
            self.make_mul(left, inv)
        })
    }

    fn make_mul(&mut self, left: Node, right: Node) -> Result<Node, Aborted> {
        crate::work::grow(|| {
            self.tick()?;
            if !left.domain.is_finite() || !right.domain.is_finite() {
                return Ok(raw_binary(BinaryOp::Multiply, left, right));
            }
            if left.domain.is_zero() || right.domain.is_zero() {
                self.changed = true;
                return Ok(Node::rat(Ratio::ZERO));
            }
            if left.is_one() {
                self.changed = true;
                return Ok(right);
            }
            if right.is_one() {
                self.changed = true;
                return Ok(left);
            }
            if left.is_neg_one() {
                return self.make_neg(right);
            }
            if right.is_neg_one() {
                return self.make_neg(left);
            }
            if let (Some(a), Some(b)) = (left.as_ratio(), right.as_ratio()) {
                if let Some(prod) = a.times(b) {
                    self.changed = true;
                    return Ok(Node::rat(prod));
                }
                // Transition smoothly to factored `Prod` on i128 overflow so
                // chains like `(1/2)^126 * (1/2)` become `2^(-127)`.
                self.changed = true;
                let mut factors = Vec::new();
                let mut coeff = Ratio::ONE;
                factor_ratio_into(a, &mut coeff, &mut factors)?;
                factor_ratio_into(b, &mut coeff, &mut factors)?;
                return self.normalize_prod(coeff, factors);
            }

            let mut coeff = Ratio::ONE;
            let mut factors: Vec<(Node, Node)> = Vec::new();
            self.push_factor(left, &mut coeff, &mut factors)?;
            self.push_factor(right, &mut coeff, &mut factors)?;
            let product = self.normalize_prod(coeff, factors)?;
            self.try_distribute_prod(product)
        })
    }

    fn push_factor(
        &mut self,
        node: Node,
        coeff: &mut Ratio,
        factors: &mut Vec<(Node, Node)>,
    ) -> Result<(), Aborted> {
        self.tick()?;
        let domain = node.domain;
        match node.take_term() {
            Term::Rat(ratio) => {
                if let Some(combined) = coeff.times(ratio) {
                    *coeff = combined;
                } else {
                    self.changed = true;
                    let old = *coeff;
                    *coeff = Ratio::ONE;
                    factor_ratio_into(old, coeff, factors)?;
                    factor_ratio_into(ratio, coeff, factors)?;
                }
            }
            Term::Prod {
                coeff: sub_coeff,
                factors: sub_factors,
            } => {
                if let Some(combined) = coeff.times(sub_coeff) {
                    *coeff = combined;
                } else {
                    self.changed = true;
                    let old = *coeff;
                    *coeff = Ratio::ONE;
                    factor_ratio_into(old, coeff, factors)?;
                    factor_ratio_into(sub_coeff, coeff, factors)?;
                }
                factors.extend(sub_factors);
            }
            other => {
                factors.push((
                    Node {
                        term: other,
                        domain,
                    },
                    Node::rat(Ratio::ONE),
                ));
            }
        }
        Ok(())
    }

    fn normalize_prod(
        &mut self,
        mut coeff: Ratio,
        mut factors: Vec<(Node, Node)>,
    ) -> Result<Node, Aborted> {
        if coeff.is_zero() {
            self.changed = true;
            return Ok(Node::rat(Ratio::ZERO));
        }

        // 1. Absorb `coeff` factors into matching positive integer bases
        // already present in `factors` (e.g. `2 * 2^500 -> 2^501`,
        // `(1/2) * 2^(-127) -> 2^(-128)`).
        if !coeff.is_one() && coeff.as_whole() != Some(-1) {
            let mut extra_exponents: Vec<(usize, i128)> = Vec::new();
            let mut num = coeff.numerator().unsigned_abs();
            let mut den = coeff.denominator().unsigned_abs();
            let sign = if coeff.is_negative() { -1_i128 } else { 1_i128 };
            for (index, (base, _)) in factors.iter().enumerate() {
                if let Some(ratio) = base.as_ratio() {
                    if let Some(whole) = ratio.as_whole() {
                        if whole >= 2 {
                            let p = whole as u128;
                            let mut delta = 0_i128;
                            while num % p == 0 {
                                crate::work::checkpoint();
                                num /= p;
                                delta += 1;
                            }
                            while den % p == 0 {
                                crate::work::checkpoint();
                                den /= p;
                                delta -= 1;
                            }
                            if delta != 0 {
                                extra_exponents.push((index, delta));
                            }
                        }
                    }
                }
            }
            if !extra_exponents.is_empty() {
                if let (Ok(n), Ok(d)) = (i128::try_from(num), i128::try_from(den)) {
                    if let Some(new_coeff) = Ratio::new(sign * n, d) {
                        coeff = new_coeff;
                        self.changed = true;
                        for (index, delta) in extra_exponents {
                            let old_exp =
                                std::mem::replace(&mut factors[index].1, Node::rat(Ratio::ONE));
                            factors[index].1 =
                                self.make_add(old_exp, Node::rat(Ratio::from_whole(delta)))?;
                        }
                    }
                }
            }
        }

        let mut exp_sum: Option<Node> = None;
        let mut exp_count = 0usize;
        let mut kept: Vec<(Node, Node)> = Vec::with_capacity(factors.len());
        for (base, exp) in factors {
            if exp.is_one()
                && matches!(&base.term, Term::Call { function: Function::Exp, args } if args.len() == 1 && args[0].domain.is_finite())
            {
                let Term::Call { mut args, .. } = base.take_term() else {
                    unreachable!("checked Exp call");
                };
                let arg = args.pop().unwrap();
                exp_count += 1;
                exp_sum = match exp_sum {
                    None => Some(arg),
                    Some(acc) => {
                        self.changed = true;
                        Some(self.make_add(acc, arg)?)
                    }
                };
                continue;
            }
            kept.push((base, exp));
        }
        if let Some(arg) = exp_sum {
            if exp_count > 1 || arg.domain.is_zero() {
                let merged_exp = self.make_call(Function::Exp, vec![arg])?;
                if !merged_exp.is_one() {
                    self.push_factor(merged_exp, &mut coeff, &mut kept)?;
                }
            } else {
                kept.push((
                    Node {
                        term: Term::Call {
                            function: Function::Exp,
                            args: vec![arg],
                        },
                        domain: Domain::PosFinite,
                    },
                    Node::rat(Ratio::ONE),
                ));
            }
        }
        factors = kept;

        factors.sort_by(|(a, _), (b, _)| a.cmp(b));
        let mut merged: Vec<(Node, Node)> = Vec::with_capacity(factors.len());
        for (base, exp) in factors {
            self.tick()?;
            if exp.domain.is_zero() && base.domain.is_finite() {
                self.changed = true;
                continue;
            }
            if let Some((last_base, last_exp)) = merged.last_mut() {
                if *last_base == base && can_merge_same_base(&base, last_exp, &exp) {
                    let prev = std::mem::replace(last_exp, Node::rat(Ratio::ONE));
                    let sum = self.make_add(prev, exp)?;
                    self.changed = true;
                    if sum.domain.is_zero() {
                        merged.pop();
                    } else {
                        *last_exp = sum;
                    }
                    continue;
                }
            }
            merged.push((base, exp));
        }

        self.cancel_factorials(&mut coeff, &mut merged)?;

        // 5. Fold any factor whose exponent reduced back to a small integer
        // rational power (or extract small whole parts from rational radical
        // exponents so `√8` canonicalizes to `2√2` and `1/√2` to `(1/2)√2`).
        let mut final_factors: Vec<(Node, Node)> = Vec::with_capacity(merged.len());
        for (base, exp) in merged {
            self.tick()?;
            if exp.domain.is_zero() && base.domain.is_finite() {
                self.changed = true;
                continue;
            }
            if let (Some(base_rat), Some(exp_rat)) = (base.as_ratio(), exp.as_ratio()) {
                if let Some(whole) = exp_rat.as_whole() {
                    if whole.abs() <= SMALL_POWER_FOLD_EXP {
                        if let Some(folded) = base_rat.power(whole) {
                            if folded.numerator().unsigned_abs() <= SMALL_POWER_FOLD_LIMIT
                                && folded.denominator().unsigned_abs() <= SMALL_POWER_FOLD_LIMIT
                            {
                                if let Some(next_coeff) = coeff.times(folded) {
                                    coeff = next_coeff;
                                    self.changed = true;
                                    continue;
                                }
                            }
                        }
                    }
                } else if base_rat.is_positive() && exp_rat.denominator() > 1 {
                    let trunc = exp_rat.numerator() / exp_rat.denominator();
                    if trunc != 0 && trunc.abs() <= SMALL_POWER_FOLD_EXP {
                        if let (Some(pulled), Some(rem)) = (
                            base_rat.power(trunc),
                            exp_rat.minus(Ratio::from_whole(trunc)),
                        ) {
                            if pulled.numerator().unsigned_abs() <= SMALL_POWER_FOLD_LIMIT
                                && pulled.denominator().unsigned_abs() <= SMALL_POWER_FOLD_LIMIT
                            {
                                if let Some(next_coeff) = coeff.times(pulled) {
                                    coeff = next_coeff;
                                    self.changed = true;
                                    if !rem.is_zero() {
                                        final_factors.push((base, Node::rat(rem)));
                                    }
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
            final_factors.push((base, exp));
        }

        if final_factors.is_empty() {
            return Ok(Node::rat(coeff));
        }
        if coeff.is_one() && final_factors.len() == 1 && final_factors[0].1.is_one() {
            return Ok(final_factors.pop().unwrap().0);
        }
        let domain = Domain::from_ratio(coeff).mul(prod_factors_domain(&final_factors));
        Ok(Node {
            term: Term::Prod {
                coeff,
                factors: final_factors,
            },
            domain,
        })
    }

    fn cancel_factorials(
        &mut self,
        coeff: &mut Ratio,
        factors: &mut Vec<(Node, Node)>,
    ) -> Result<(), Aborted> {
        let mut i = 0;
        while i < factors.len() {
            self.tick()?;
            let Some((n, exp_i)) = fact_integer_factor(&factors[i]) else {
                i += 1;
                continue;
            };
            let partner = ((i + 1)..factors.len()).find_map(|j| {
                let (m, exp_j) = fact_integer_factor(&factors[j])?;
                let opposite = (exp_i > 0 && exp_j < 0) || (exp_i < 0 && exp_j > 0);
                let diff = (n - m).abs();
                (opposite && diff > 0 && diff <= MAX_FACTORIAL_DIFF).then_some((j, m, exp_j))
            });
            let Some((j, m, exp_j)) = partner else {
                i += 1;
                continue;
            };

            let (hi, lo, numerator_higher) = if n > m {
                (n, m, exp_i > 0)
            } else {
                (m, n, exp_j > 0)
            };
            let mut rising = Ratio::ONE;
            let mut overflowed = false;
            for k in (lo + 1)..=hi {
                crate::work::checkpoint();
                if let Some(next) = rising.times(Ratio::from_whole(k)) {
                    rising = next;
                } else {
                    overflowed = true;
                    break;
                }
            }
            if overflowed {
                i += 1;
                continue;
            }
            let ratio_piece = if numerator_higher {
                Some(rising)
            } else {
                rising.reciprocal()
            };
            let Some(piece) = ratio_piece else {
                i += 1;
                continue;
            };
            let Some(next_coeff) = coeff.times(piece) else {
                i += 1;
                continue;
            };
            *coeff = next_coeff;
            self.changed = true;

            let next_j = if exp_j > 0 { exp_j - 1 } else { exp_j + 1 };
            let next_i = if exp_i > 0 { exp_i - 1 } else { exp_i + 1 };
            if next_j == 0 {
                factors.remove(j);
            } else {
                factors[j].1 = Node::rat(Ratio::from_whole(next_j));
            }
            if next_i == 0 {
                factors.remove(i);
            } else {
                factors[i].1 = Node::rat(Ratio::from_whole(next_i));
            }
        }
        Ok(())
    }

    /// Distribute small finite products of sums (such as `(√3 + √2)(√3 - √2)`
    /// or `2*(a + b)`) only after matching factors have already cancelled.
    fn try_distribute_prod(&mut self, product: Node) -> Result<Node, Aborted> {
        if !matches!(product.term, Term::Prod { .. }) {
            return Ok(product);
        }
        let product_domain = product.domain;
        let Term::Prod { coeff, factors } = product.take_term() else {
            unreachable!("checked Prod")
        };
        let has_sum_factor = factors
            .iter()
            .any(|(base, exp)| matches!(base.term, Term::Sum { .. }) && exp.is_one());
        if !has_sum_factor {
            return Ok(Node {
                term: Term::Prod { coeff, factors },
                domain: product_domain,
            });
        }
        let mut total_terms = 1usize;
        for (base, exp) in &factors {
            if matches!(base.term, Term::Sum { .. }) {
                if !exp.is_one() {
                    return Ok(Node {
                        term: Term::Prod { coeff, factors },
                        domain: product_domain,
                    });
                }
                total_terms = total_terms.saturating_mul(sum_term_count(base));
                if total_terms > MAX_EXPAND_TERMS {
                    return Ok(Node {
                        term: Term::Prod { coeff, factors },
                        domain: product_domain,
                    });
                }
            }
        }
        let mut acc: Vec<Node> = vec![Node::rat(coeff)];
        for (base, exp) in factors {
            if matches!(base.term, Term::Sum { .. }) && exp.is_one() {
                let summands = split_sum(base);
                let mut next = Vec::with_capacity(acc.len() * summands.len());
                for left in &acc {
                    for right in &summands {
                        next.push(self.make_mul(left.clone(), right.clone())?);
                    }
                }
                acc = next;
            } else {
                let factor = if exp.is_one() {
                    base
                } else {
                    self.make_pow(base, exp)?
                };
                for item in &mut acc {
                    let prev = std::mem::replace(item, Node::rat(Ratio::ONE));
                    *item = self.make_mul(prev, factor.clone())?;
                }
            }
        }
        self.changed = true;
        let mut sum = Node::rat(Ratio::ZERO);
        for item in acc {
            sum = self.make_add(sum, item)?;
        }
        Ok(sum)
    }

    fn make_pow(&mut self, base: Node, exp: Node) -> Result<Node, Aborted> {
        crate::work::grow(|| {
            self.tick()?;
            if !base.domain.is_finite() || !exp.domain.is_finite() {
                return Ok(raw_binary(BinaryOp::Power, base, exp));
            }
            if exp.domain.is_zero() {
                self.changed = true;
                return Ok(Node::rat(Ratio::ONE));
            }
            if exp.is_one() {
                self.changed = true;
                return Ok(base);
            }
            if base.is_one() {
                self.changed = true;
                return Ok(Node::rat(Ratio::ONE));
            }
            if base.domain.is_zero() {
                if exp.domain.is_positive_finite() {
                    self.changed = true;
                    return Ok(Node::rat(Ratio::ZERO));
                }
                return Ok(raw_binary(BinaryOp::Power, base, exp));
            }

            // `e^v -> exp(v)` for symbolic `e` and finite `v`, enabling `e^ln(u) -> u`.
            if matches!(
                base.term,
                Term::Opaque(ref inner) if matches!(**inner, Expr::Constant(Constant::E))
            ) {
                self.changed = true;
                return self.make_call(Function::Exp, vec![exp]);
            }

            if let Term::Call {
                function: Function::Exp,
                args,
            } = &base.term
            {
                if args.len() == 1 && args[0].domain.is_finite() {
                    let u = args[0].clone();
                    self.changed = true;
                    let prod = self.make_mul(u, exp)?;
                    return self.make_call(Function::Exp, vec![prod]);
                }
            }

            if let Term::Call {
                function: Function::Cbrt,
                args,
            } = &base.term
            {
                if args.len() == 1 && args[0].domain.is_finite() {
                    if let Some(quotient) = divide_exact_integer_factor(&exp, 3, self)? {
                        if quotient.domain.is_nonnegative_finite()
                            || args[0].domain.is_nonzero_finite()
                        {
                            let u = args[0].clone();
                            self.changed = true;
                            return self.make_pow(u, quotient);
                        }
                    }
                }
            }

            if let Term::Call {
                function: Function::Abs,
                args,
            } = &base.term
            {
                if args.len() == 1
                    && args[0].domain.is_finite()
                    && as_integer_parity(&exp) == Some(true)
                    && (exp.domain.is_nonnegative_finite() || args[0].domain.is_nonzero_finite())
                {
                    let u = args[0].clone();
                    self.changed = true;
                    return self.make_pow(u, exp);
                }
            }

            if let Term::Call {
                function: Function::Hypot,
                args,
            } = &base.term
            {
                if args.len() == 2 && args[0].domain.is_finite() && args[1].domain.is_finite() {
                    if let Some(half) = divide_exact_integer_factor(&exp, 2, self)? {
                        if is_positive_integer(&half) {
                            let a2 =
                                self.make_pow(args[0].clone(), Node::rat(Ratio::from_whole(2)))?;
                            let b2 =
                                self.make_pow(args[1].clone(), Node::rat(Ratio::from_whole(2)))?;
                            let sum = self.make_add(a2, b2)?;
                            self.changed = true;
                            return self.make_pow(sum, half);
                        }
                    }
                }
            }

            if let Some(reduced) = self.try_pow_log_inverse(&base, &exp)? {
                return Ok(reduced);
            }

            // Negative base with proven integer exponent: separate the sign so
            // `(-2)^2000 -> 2^2000` (`PosFinite`) and `(-2)^1999 -> -(2^1999)`.
            if base.domain.is_negative_finite() {
                if let Some(even) = as_integer_parity(&exp) {
                    let pos = self.make_neg(base)?;
                    let mag = self.make_pow(pos, exp)?;
                    self.changed = true;
                    return if even { Ok(mag) } else { self.make_neg(mag) };
                }
                return Ok(raw_binary(BinaryOp::Power, base, exp));
            }

            if matches!(base.term, Term::Prod { .. }) {
                let base_domain = base.domain;
                let Term::Prod { coeff, factors } = base.take_term() else {
                    unreachable!("checked Prod")
                };
                let all_positive = coeff.is_positive()
                    && factors.iter().all(|(b, _)| b.domain.is_positive_finite());
                let integer_exp = as_integer_parity(&exp).is_some()
                    && (exp.domain.is_nonnegative_finite() || base_domain.is_nonzero_finite());
                if all_positive || integer_exp {
                    let mut result = if coeff.is_one() {
                        Node::rat(Ratio::ONE)
                    } else {
                        self.make_pow(Node::rat(coeff), exp.clone())?
                    };
                    let mut distributed = true;
                    let mut pieces = Vec::with_capacity(factors.len());
                    for (b, e) in &factors {
                        let can_combine = b.domain.is_positive_finite()
                            || (as_integer_parity(e).is_some()
                                && as_integer_parity(&exp).is_some()
                                && (b.domain.is_nonzero_finite()
                                    || (e.domain.is_positive_finite()
                                        && exp.domain.is_positive_finite())));
                        if !can_combine {
                            distributed = false;
                            break;
                        }
                        let new_exp = self.make_mul(e.clone(), exp.clone())?;
                        pieces.push((b.clone(), new_exp));
                    }
                    if distributed {
                        self.changed = true;
                        for (b, new_exp) in pieces {
                            let piece = self.make_pow(b, new_exp)?;
                            result = self.make_mul(result, piece)?;
                        }
                        return Ok(result);
                    }
                }
                let restored = Node {
                    term: Term::Prod { coeff, factors },
                    domain: base_domain,
                };
                return Ok(self.wrap_single_power(restored, exp));
            }

            if let Some(base_rat) = base.as_ratio() {
                if base_rat.is_positive() {
                    if let Some(whole) = exp.as_ratio().and_then(Ratio::as_whole) {
                        if whole.abs() <= SMALL_POWER_FOLD_EXP {
                            if let Some(folded) = base_rat.power(whole) {
                                if folded.numerator().unsigned_abs() <= SMALL_POWER_FOLD_LIMIT
                                    && folded.denominator().unsigned_abs() <= SMALL_POWER_FOLD_LIMIT
                                {
                                    self.changed = true;
                                    return Ok(Node::rat(folded));
                                }
                            }
                        }
                    }
                    // Factor small clean rational bases into primes so `4^1000 -> 2^2000`,
                    // `15^500 -> 3^500 * 5^500`, `(3/5)^(1/2) -> 3^(1/2)*5^(-1/2)`,
                    // while leaving decimal constants like `e` and `pi` intact.
                    if base_rat.numerator().unsigned_abs() <= MAX_FACTOR_BASE
                        && base_rat.denominator().unsigned_abs() <= MAX_FACTOR_BASE
                    {
                        let mut factored = Vec::new();
                        let mut unit_coeff = Ratio::ONE;
                        factor_ratio_into(base_rat, &mut unit_coeff, &mut factored)?;
                        let changed_structure = factored.len() > 1
                            || factored
                                .first()
                                .is_some_and(|(b, e)| !e.is_one() || *b != base);
                        if changed_structure {
                            self.changed = true;
                            let mut result = Node::rat(Ratio::ONE);
                            for (prime_base, mult) in factored {
                                let combined_exp = self.make_mul(mult, exp.clone())?;
                                let piece = self.wrap_power_or_fold(prime_base, combined_exp)?;
                                result = self.make_mul(result, piece)?;
                            }
                            return Ok(result);
                        }
                    }
                    return self.wrap_power_or_fold(base, exp);
                }
            }

            if matches!(base.term, Term::Sum { .. }) {
                if let Some(k) = exp.as_ratio().and_then(Ratio::as_whole) {
                    if (2..=MAX_EXPAND_POWER).contains(&k) {
                        if let Some(expanded) = self.try_expand_sum_power(&base, k as usize)? {
                            self.changed = true;
                            return Ok(expanded);
                        }
                    }
                }
            }

            Ok(self.wrap_single_power(base, exp))
        })
    }

    fn try_pow_log_inverse(&mut self, base: &Node, exp: &Node) -> Result<Option<Node>, Aborted> {
        let extract = |node: &Node| -> Option<(Node, Node)> {
            match &node.term {
                Term::Call { function, args } => match (*function, args.as_slice()) {
                    (Function::Log2, [u]) if base.is_whole(2) && u.domain.is_positive_finite() => {
                        Some((u.clone(), Node::rat(Ratio::ONE)))
                    }
                    (Function::Log, [u]) if base.is_whole(10) && u.domain.is_positive_finite() => {
                        Some((u.clone(), Node::rat(Ratio::ONE)))
                    }
                    (Function::Log, [b, u])
                        if b == base
                            && b.domain.is_positive_finite()
                            && !b.is_one()
                            && u.domain.is_positive_finite() =>
                    {
                        Some((u.clone(), Node::rat(Ratio::ONE)))
                    }
                    _ => None,
                },
                Term::Prod { coeff, factors } => {
                    let mut target: Option<Node> = None;
                    let mut rest = Vec::new();
                    for (fb, fe) in factors {
                        if target.is_none() && fe.is_one() {
                            if let Term::Call { function, args } = &fb.term {
                                let matched = match (*function, args.as_slice()) {
                                    (Function::Log2, [u])
                                        if base.is_whole(2) && u.domain.is_positive_finite() =>
                                    {
                                        Some(u.clone())
                                    }
                                    (Function::Log, [u])
                                        if base.is_whole(10) && u.domain.is_positive_finite() =>
                                    {
                                        Some(u.clone())
                                    }
                                    (Function::Log, [b, u])
                                        if b == base
                                            && b.domain.is_positive_finite()
                                            && !b.is_one()
                                            && u.domain.is_positive_finite() =>
                                    {
                                        Some(u.clone())
                                    }
                                    _ => None,
                                };
                                if let Some(u) = matched {
                                    target = Some(u);
                                    continue;
                                }
                            }
                        }
                        rest.push((fb.clone(), fe.clone()));
                    }
                    let u = target?;
                    let scale = if rest.is_empty() {
                        Node::rat(*coeff)
                    } else {
                        let domain = Domain::from_ratio(*coeff).mul(prod_factors_domain(&rest));
                        Node {
                            term: Term::Prod {
                                coeff: *coeff,
                                factors: rest,
                            },
                            domain,
                        }
                    };
                    Some((u, scale))
                }
                _ => None,
            }
        };
        if let Some((u, scale)) = extract(exp) {
            self.changed = true;
            return Ok(Some(self.make_pow(u, scale)?));
        }
        Ok(None)
    }

    fn try_expand_sum_power(&mut self, base: &Node, power: usize) -> Result<Option<Node>, Aborted> {
        let base_terms = sum_term_count(base);
        if base_terms > MAX_EXPAND_TERMS {
            return Ok(None);
        }
        let mut acc = base.clone();
        for _ in 1..power {
            let next_max = sum_term_count(&acc).saturating_mul(base_terms);
            if next_max > MAX_EXPAND_TERMS {
                return Ok(None);
            }
            acc = self.mul_sums(acc, base.clone())?;
            if sum_term_count(&acc) > MAX_EXPAND_TERMS {
                return Ok(None);
            }
        }
        Ok(Some(acc))
    }

    /// Distribute directly so a * a expands instead of collapsing back to a^2.
    fn mul_sums(&mut self, left: Node, right: Node) -> Result<Node, Aborted> {
        let left_parts = split_sum(left);
        let right_parts = split_sum(right);
        let mut sum = Node::rat(Ratio::ZERO);
        for a in &left_parts {
            for b in &right_parts {
                let term = self.make_mul(a.clone(), b.clone())?;
                sum = self.make_add(sum, term)?;
            }
        }
        Ok(sum)
    }

    fn wrap_power_or_fold(&mut self, base: Node, exp: Node) -> Result<Node, Aborted> {
        if exp.domain.is_zero() {
            self.changed = true;
            return Ok(Node::rat(Ratio::ONE));
        }
        if exp.is_one() {
            self.changed = true;
            return Ok(base);
        }
        self.normalize_prod(Ratio::ONE, vec![(base, exp)])
    }

    fn wrap_single_power(&self, base: Node, exp: Node) -> Node {
        let domain = pow_domain(&base, &exp);
        if !domain.is_finite() {
            return raw_binary(BinaryOp::Power, base, exp);
        }
        Node {
            term: Term::Prod {
                coeff: Ratio::ONE,
                factors: vec![(base, exp)],
            },
            domain,
        }
    }

    fn make_odd_pow(
        &mut self,
        base: Node,
        exp: Node,
        odd_numerator: bool,
    ) -> Result<Node, Aborted> {
        crate::work::grow(|| {
            self.tick()?;
            if base.domain.is_nonnegative_finite() {
                return self.make_pow(base, exp);
            }
            if base.domain.is_negative_finite() && exp.domain.is_finite() {
                let pos = self.make_neg(base)?;
                let mag = self.make_pow(pos, exp)?;
                self.changed = true;
                return if odd_numerator {
                    self.make_neg(mag)
                } else {
                    Ok(mag)
                };
            }
            let domain = odd_pow_domain(&base, &exp, odd_numerator);
            Ok(Node {
                term: Term::OddPow {
                    base: Box::new(base),
                    exp: Box::new(exp),
                    odd_numerator,
                },
                domain,
            })
        })
    }

    fn make_call(&mut self, function: Function, mut args: Vec<Node>) -> Result<Node, Aborted> {
        crate::work::grow(|| {
            self.tick()?;
            match (function, args.len()) {
                (Function::Sqrt, 1) => {
                    let u = args.pop().unwrap();
                    if u.domain.is_zero() {
                        self.changed = true;
                        return Ok(Node::rat(Ratio::ZERO));
                    }
                    if u.domain.is_nonnegative_finite() {
                        return self.make_pow(u, Node::rat(Ratio::HALF));
                    }
                    Ok(Node {
                        term: Term::Call {
                            function,
                            args: vec![u],
                        },
                        domain: Domain::Unknown,
                    })
                }
                (Function::Cbrt, 1) => {
                    let u = args.pop().unwrap();
                    if u.domain.is_zero() {
                        self.changed = true;
                        return Ok(Node::rat(Ratio::ZERO));
                    }
                    if u.domain.is_nonnegative_finite() {
                        return self.make_pow(u, Node::rat(Ratio::THIRD));
                    }
                    if u.domain.is_negative_finite() {
                        self.changed = true;
                        let pos = self.make_neg(u)?;
                        let root = self.make_pow(pos, Node::rat(Ratio::THIRD))?;
                        return self.make_neg(root);
                    }
                    let domain = u.domain;
                    Ok(Node {
                        term: Term::Call {
                            function,
                            args: vec![u],
                        },
                        domain,
                    })
                }
                (Function::Exp, 1) => {
                    let u = args.pop().unwrap();
                    if u.domain.is_zero() {
                        self.changed = true;
                        return Ok(Node::rat(Ratio::ONE));
                    }
                    if let Some((v, scale)) = extract_ln_factor(&u) {
                        self.changed = true;
                        return self.make_pow(v, scale);
                    }
                    let domain = if u.domain.is_finite() {
                        Domain::PosFinite
                    } else {
                        Domain::Unknown
                    };
                    Ok(Node {
                        term: Term::Call {
                            function,
                            args: vec![u],
                        },
                        domain,
                    })
                }
                (Function::Ln, 1) => {
                    let u = args.pop().unwrap();
                    self.make_log(LogBase::Natural, u)
                }
                (Function::Log2, 1) => {
                    let u = args.pop().unwrap();
                    self.make_log(LogBase::Two, u)
                }
                (Function::Log, 1) => {
                    let u = args.pop().unwrap();
                    self.make_log(LogBase::Ten, u)
                }
                (Function::Log, 2) => {
                    let u = args.pop().unwrap();
                    let b = args.pop().unwrap();
                    self.make_log(LogBase::Custom(b), u)
                }
                (Function::Abs, 1) => {
                    let u = args.pop().unwrap();
                    if u.domain.is_nonnegative_finite() {
                        self.changed = true;
                        return Ok(u);
                    }
                    if u.domain.is_negative_finite() {
                        self.changed = true;
                        return self.make_neg(u);
                    }
                    if matches!(
                        u.term,
                        Term::Call {
                            function: Function::Abs,
                            ..
                        }
                    ) {
                        self.changed = true;
                        return Ok(u);
                    }
                    if u.domain.is_finite() && is_structurally_negative(&u) {
                        self.changed = true;
                        let pos = self.make_neg(u)?;
                        return self.make_call(Function::Abs, vec![pos]);
                    }
                    let domain = if u.domain.is_nonzero_finite() {
                        Domain::PosFinite
                    } else if u.domain.is_finite() {
                        Domain::NonNegFinite
                    } else {
                        Domain::Unknown
                    };
                    Ok(Node {
                        term: Term::Call {
                            function,
                            args: vec![u],
                        },
                        domain,
                    })
                }
                (Function::Hypot, 2) => {
                    let b = args.pop().unwrap();
                    let a = args.pop().unwrap();
                    if a.domain.is_zero() && b.domain.is_finite() {
                        self.changed = true;
                        return self.make_call(Function::Abs, vec![b]);
                    }
                    if b.domain.is_zero() && a.domain.is_finite() {
                        self.changed = true;
                        return self.make_call(Function::Abs, vec![a]);
                    }
                    let domain = if a.domain.is_finite() && b.domain.is_finite() {
                        if a.domain.is_nonzero_finite() || b.domain.is_nonzero_finite() {
                            Domain::PosFinite
                        } else {
                            Domain::NonNegFinite
                        }
                    } else {
                        Domain::Unknown
                    };
                    Ok(Node {
                        term: Term::Call {
                            function,
                            args: vec![a, b],
                        },
                        domain,
                    })
                }
                (
                    Function::Sin
                    | Function::Tan
                    | Function::Sinh
                    | Function::Tanh
                    | Function::Asin
                    | Function::Atan,
                    1,
                ) => {
                    let u = args.pop().unwrap();
                    if u.domain.is_zero() {
                        self.changed = true;
                        return Ok(Node::rat(Ratio::ZERO));
                    }
                    if u.domain.is_finite() && is_structurally_negative(&u) {
                        self.changed = true;
                        let pos = self.make_neg(u)?;
                        let call = self.make_call(function, vec![pos])?;
                        return self.make_neg(call);
                    }
                    let domain = call_domain(function, std::slice::from_ref(&u));
                    Ok(Node {
                        term: Term::Call {
                            function,
                            args: vec![u],
                        },
                        domain,
                    })
                }
                (Function::Cos | Function::Cosh, 1) => {
                    let u = args.pop().unwrap();
                    if u.domain.is_zero() {
                        self.changed = true;
                        return Ok(Node::rat(Ratio::ONE));
                    }
                    if u.domain.is_finite() && is_structurally_negative(&u) {
                        self.changed = true;
                        let pos = self.make_neg(u)?;
                        return self.make_call(function, vec![pos]);
                    }
                    let domain = call_domain(function, std::slice::from_ref(&u));
                    Ok(Node {
                        term: Term::Call {
                            function,
                            args: vec![u],
                        },
                        domain,
                    })
                }
                (Function::Re | Function::Conj, 1) => {
                    let u = args.pop().unwrap();
                    if u.domain.is_finite() {
                        self.changed = true;
                        return Ok(u);
                    }
                    Ok(Node {
                        term: Term::Call {
                            function,
                            args: vec![u],
                        },
                        domain: Domain::Unknown,
                    })
                }
                (Function::Im, 1) => {
                    let u = args.pop().unwrap();
                    if u.domain.is_finite() {
                        self.changed = true;
                        return Ok(Node::rat(Ratio::ZERO));
                    }
                    Ok(Node {
                        term: Term::Call {
                            function,
                            args: vec![u],
                        },
                        domain: Domain::Unknown,
                    })
                }
                (Function::Sign, 1) => {
                    let u = args.pop().unwrap();
                    match u.domain {
                        Domain::PosFinite => {
                            self.changed = true;
                            Ok(Node::rat(Ratio::ONE))
                        }
                        Domain::NegFinite => {
                            self.changed = true;
                            Ok(Node::rat(Ratio::from_whole(-1)))
                        }
                        Domain::Zero => {
                            self.changed = true;
                            Ok(Node::rat(Ratio::ZERO))
                        }
                        _ => {
                            let domain = call_domain(function, std::slice::from_ref(&u));
                            Ok(Node {
                                term: Term::Call {
                                    function,
                                    args: vec![u],
                                },
                                domain,
                            })
                        }
                    }
                }
                _ => {
                    let domain = call_domain(function, &args);
                    Ok(Node {
                        term: Term::Call { function, args },
                        domain,
                    })
                }
            }
        })
    }

    fn make_log(&mut self, base: LogBase, arg: Node) -> Result<Node, Aborted> {
        crate::work::grow(|| {
            self.tick()?;
            let base_valid = match &base {
                LogBase::Natural | LogBase::Two | LogBase::Ten => true,
                LogBase::Custom(b) => b.domain.is_positive_finite() && is_proven_not_one(b),
            };
            if !base_valid || !arg.domain.is_positive_finite() {
                return Ok(build_raw_log(base, arg, Domain::Unknown));
            }
            if arg.is_one() {
                self.changed = true;
                return Ok(Node::rat(Ratio::ZERO));
            }
            match &base {
                LogBase::Natural => {
                    if matches!(
                        arg.term,
                        Term::Opaque(ref inner) if matches!(**inner, Expr::Constant(Constant::E))
                    ) {
                        self.changed = true;
                        return Ok(Node::rat(Ratio::ONE));
                    }
                    if let Term::Call {
                        function: Function::Exp,
                        args,
                    } = &arg.term
                    {
                        if args.len() == 1 && args[0].domain.is_finite() {
                            self.changed = true;
                            return Ok(args[0].clone());
                        }
                    }
                }
                LogBase::Two => {
                    if arg.is_whole(2) {
                        self.changed = true;
                        return Ok(Node::rat(Ratio::ONE));
                    }
                }
                LogBase::Ten => {
                    if arg.is_whole(10) {
                        self.changed = true;
                        return Ok(Node::rat(Ratio::ONE));
                    }
                }
                LogBase::Custom(b) => {
                    if &arg == b {
                        self.changed = true;
                        return Ok(Node::rat(Ratio::ONE));
                    }
                }
            }

            if let Term::Prod { coeff, factors } = &arg.term {
                if coeff.is_positive()
                    && factors.len() <= MAX_LOG_EXPAND_FACTORS
                    && factors
                        .iter()
                        .all(|(b, e)| b.domain.is_positive_finite() && e.domain.is_finite())
                {
                    let coeff = *coeff;
                    let factors = factors.clone();
                    self.changed = true;
                    let mut sum = if coeff.is_one() {
                        Node::rat(Ratio::ZERO)
                    } else {
                        self.make_log(base.clone(), Node::rat(coeff))?
                    };
                    for (b, e) in factors {
                        let log_b = self.make_log(base.clone(), b)?;
                        let piece = self.make_mul(e, log_b)?;
                        sum = self.make_add(sum, piece)?;
                    }
                    return Ok(sum);
                }
            }

            let domain = log_domain(&base, &arg);
            Ok(build_raw_log(base, arg, domain))
        })
    }
}

#[derive(Clone)]
enum LogBase {
    Natural,
    Two,
    Ten,
    Custom(Node),
}

fn build_raw_log(base: LogBase, arg: Node, domain: Domain) -> Node {
    match base {
        LogBase::Natural => Node {
            term: Term::Call {
                function: Function::Ln,
                args: vec![arg],
            },
            domain,
        },
        LogBase::Two => Node {
            term: Term::Call {
                function: Function::Log2,
                args: vec![arg],
            },
            domain,
        },
        LogBase::Ten => Node {
            term: Term::Call {
                function: Function::Log,
                args: vec![arg],
            },
            domain,
        },
        LogBase::Custom(b) => Node {
            term: Term::Call {
                function: Function::Log,
                args: vec![b, arg],
            },
            domain,
        },
    }
}

fn raw_binary(op: BinaryOp, left: Node, right: Node) -> Node {
    Node {
        term: Term::RawBinary {
            op,
            left: Box::new(left),
            right: Box::new(right),
        },
        domain: Domain::Unknown,
    }
}

fn series_domain(kind: Series) -> Domain {
    match kind {
        Series::Sum
        | Series::Product
        | Series::Integral
        | Series::Iterate
        | Series::Escape
        | Series::Family
        | Series::Orbit => Domain::Unknown,
    }
}

fn pow_domain(base: &Node, exp: &Node) -> Domain {
    if !base.domain.is_finite() || !exp.domain.is_finite() {
        return Domain::Unknown;
    }
    if base.domain.is_positive_finite() {
        return Domain::PosFinite;
    }
    if exp.domain.is_zero() {
        return Domain::PosFinite;
    }
    if base.domain.is_zero() {
        return if exp.domain.is_positive_finite() {
            Domain::Zero
        } else {
            Domain::Unknown
        };
    }
    if base.domain.is_nonnegative_finite() && exp.domain.is_positive_finite() {
        return Domain::NonNegFinite;
    }
    if let Some(even) = as_integer_parity(exp) {
        if exp.domain.is_nonnegative_finite() {
            return if even {
                if base.domain.is_nonzero_finite() {
                    Domain::PosFinite
                } else {
                    Domain::NonNegFinite
                }
            } else {
                base.domain
            };
        }
        if base.domain.is_nonzero_finite() {
            return if even { Domain::PosFinite } else { base.domain };
        }
    }
    Domain::Unknown
}

fn odd_pow_domain(base: &Node, exp: &Node, odd_numerator: bool) -> Domain {
    if !base.domain.is_finite() || !exp.domain.is_finite() {
        return Domain::Unknown;
    }
    if exp.domain.is_positive_finite() {
        if !odd_numerator {
            return if base.domain.is_nonzero_finite() {
                Domain::PosFinite
            } else {
                Domain::NonNegFinite
            };
        }
        return base.domain;
    }
    if exp.domain.is_negative_finite() && base.domain.is_nonzero_finite() {
        return if !odd_numerator {
            Domain::PosFinite
        } else {
            base.domain
        };
    }
    Domain::Unknown
}

fn prod_factors_domain(factors: &[(Node, Node)]) -> Domain {
    let mut domain = Domain::PosFinite;
    for (base, exp) in factors {
        let piece = if exp.is_one() {
            base.domain
        } else {
            pow_domain(base, exp)
        };
        domain = domain.mul(piece);
    }
    domain
}

fn call_domain(function: Function, args: &[Node]) -> Domain {
    let all_finite = args.iter().all(|arg| arg.domain.is_finite());
    match function {
        Function::Sin
        | Function::Cos
        | Function::Atan
        | Function::Atan2
        | Function::Sinh
        | Function::Tanh
        | Function::Floor
        | Function::Ceil
        | Function::Round
        | Function::Sign
        | Function::Re
        | Function::Conj => {
            if all_finite {
                Domain::Finite
            } else {
                Domain::Unknown
            }
        }
        Function::Cosh => {
            if all_finite {
                Domain::PosFinite
            } else {
                Domain::Unknown
            }
        }
        Function::Min | Function::Max => args
            .iter()
            .map(|arg| arg.domain)
            .reduce(Domain::meet_minmax)
            .unwrap_or(Domain::Unknown),
        _ => Domain::Unknown,
    }
}

fn constant_cmp_one(node: &Node) -> Option<Ordering> {
    match node.term {
        Term::Rat(ratio) => Some(ratio.numerator().cmp(&ratio.denominator())),
        Term::Float(value) if value.is_finite() => value.partial_cmp(&1.0),
        _ => None,
    }
}

fn is_proven_not_one(node: &Node) -> bool {
    matches!(
        constant_cmp_one(node),
        Some(Ordering::Less | Ordering::Greater)
    )
}

fn log_domain(base: &LogBase, arg: &Node) -> Domain {
    let base_cmp = match base {
        LogBase::Natural | LogBase::Two | LogBase::Ten => Some(Ordering::Greater),
        LogBase::Custom(b) => {
            if !b.domain.is_positive_finite() {
                return Domain::Unknown;
            }
            constant_cmp_one(b)
        }
    };
    let Some(base_ord) = base_cmp else {
        return Domain::Unknown;
    };
    if base_ord == Ordering::Equal || !arg.domain.is_positive_finite() {
        return Domain::Unknown;
    }
    match constant_cmp_one(arg) {
        Some(Ordering::Equal) => Domain::Zero,
        Some(arg_ord) => {
            if arg_ord == base_ord {
                Domain::PosFinite
            } else {
                Domain::NegFinite
            }
        }
        None => Domain::Finite,
    }
}

fn is_structurally_negative(node: &Node) -> bool {
    match &node.term {
        Term::Rat(ratio) => ratio.is_negative(),
        Term::Float(value) => value.is_finite() && *value < 0.0,
        Term::Neg(_) => true,
        Term::Prod { coeff, .. } => coeff.is_negative(),
        _ => false,
    }
}

/// Returns `Some(true)` if `node` is a proven even integer, `Some(false)` if
/// a proven odd integer, and `None` otherwise.
fn as_integer_parity(node: &Node) -> Option<bool> {
    crate::work::grow(|| match &node.term {
        Term::Rat(ratio) => ratio.as_whole().map(|n| n % 2 == 0),
        Term::Prod { coeff, factors } => {
            let mut even = coeff.as_whole()? % 2 == 0;
            for (base, exp) in factors {
                let b = base.as_ratio()?.as_whole()?;
                if !is_nonnegative_integer(exp) {
                    return None;
                }
                if b % 2 == 0 && is_positive_integer(exp) {
                    even = true;
                }
            }
            Some(even)
        }
        _ => None,
    })
}

fn is_nonnegative_integer(node: &Node) -> bool {
    crate::work::grow(|| match &node.term {
        Term::Rat(ratio) => ratio.as_whole().is_some_and(|n| n >= 0),
        Term::Prod { coeff, factors } => {
            coeff.as_whole().is_some_and(|c| c >= 0)
                && factors.iter().all(|(base, exp)| {
                    base.as_ratio()
                        .and_then(Ratio::as_whole)
                        .is_some_and(|b| b >= 0)
                        && is_nonnegative_integer(exp)
                })
        }
        _ => false,
    })
}

fn is_positive_integer(node: &Node) -> bool {
    is_nonnegative_integer(node) && node.domain.is_positive_finite()
}

fn divide_exact_integer_factor(
    node: &Node,
    divisor: i128,
    simplifier: &mut Simplifier,
) -> Result<Option<Node>, Aborted> {
    match &node.term {
        Term::Rat(ratio) => {
            if let Some(whole) = ratio.as_whole() {
                if whole % divisor == 0 {
                    return Ok(Some(Node::rat(Ratio::from_whole(whole / divisor))));
                }
            }
            Ok(None)
        }
        Term::Prod { coeff, factors } => {
            if as_integer_parity(node).is_none() {
                return Ok(None);
            }
            if let Some(c) = coeff.as_whole() {
                if c % divisor == 0 {
                    let reduced = simplifier
                        .normalize_prod(Ratio::from_whole(c / divisor), factors.clone())?;
                    return Ok(Some(reduced));
                }
            }
            for (index, (base, exp)) in factors.iter().enumerate() {
                if base.is_whole(divisor) && is_positive_integer(exp) {
                    let mut next_factors = factors.clone();
                    let next_exp =
                        simplifier.make_add(exp.clone(), Node::rat(Ratio::from_whole(-1)))?;
                    if next_exp.domain.is_zero() {
                        next_factors.remove(index);
                    } else {
                        next_factors[index].1 = next_exp;
                    }
                    let reduced = simplifier.normalize_prod(*coeff, next_factors)?;
                    return Ok(Some(reduced));
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn can_merge_same_base(base: &Node, e1: &Node, e2: &Node) -> bool {
    if !pow_domain(base, e1).is_finite() || !pow_domain(base, e2).is_finite() {
        return false;
    }
    if base.domain.is_positive_finite() {
        return true;
    }
    if base.domain.is_nonzero_finite()
        && as_integer_parity(e1).is_some()
        && as_integer_parity(e2).is_some()
    {
        return true;
    }
    base.domain.is_nonnegative_finite()
        && e1.domain.is_positive_finite()
        && e2.domain.is_positive_finite()
}

fn fact_integer_factor(factor: &(Node, Node)) -> Option<(i128, i128)> {
    let Term::Fact(inner) = &factor.0.term else {
        return None;
    };
    let n = inner.as_ratio()?.as_whole()?;
    if n < 0 {
        return None;
    }
    let exp = factor.1.as_ratio()?.as_whole()?;
    if exp == 0 {
        return None;
    }
    Some((n, exp))
}

fn factor_ratio_into(
    ratio: Ratio,
    coeff: &mut Ratio,
    factors: &mut Vec<(Node, Node)>,
) -> Result<(), Aborted> {
    if ratio.is_negative() {
        *coeff = coeff.negated().ok_or(Aborted)?;
    }
    factor_u128_into(ratio.numerator().unsigned_abs(), 1, factors)?;
    factor_u128_into(ratio.denominator().unsigned_abs(), -1, factors)?;
    Ok(())
}

fn factor_u128_into(
    mut value: u128,
    sign: i128,
    factors: &mut Vec<(Node, Node)>,
) -> Result<(), Aborted> {
    if value <= 1 {
        return Ok(());
    }
    for &prime in SMALL_PRIMES {
        if prime * prime > value {
            break;
        }
        let mut count = 0_i128;
        while value % prime == 0 {
            crate::work::checkpoint();
            value /= prime;
            count += 1;
        }
        if count > 0 {
            factors.push((
                Node::rat(Ratio::from_whole(prime as i128)),
                Node::rat(Ratio::from_whole(sign * count)),
            ));
        }
    }
    if value > 1 {
        let whole = i128::try_from(value).map_err(|_| Aborted)?;
        factors.push((
            Node::rat(Ratio::from_whole(whole)),
            Node::rat(Ratio::from_whole(sign)),
        ));
    }
    Ok(())
}

fn extract_ln_factor(node: &Node) -> Option<(Node, Node)> {
    match &node.term {
        Term::Call {
            function: Function::Ln,
            args,
        } if args.len() == 1 && args[0].domain.is_positive_finite() => {
            Some((args[0].clone(), Node::rat(Ratio::ONE)))
        }
        Term::Prod { coeff, factors } => {
            let mut target = None;
            let mut rest = Vec::new();
            for (fb, fe) in factors {
                if target.is_none() && fe.is_one() {
                    if let Term::Call {
                        function: Function::Ln,
                        args,
                    } = &fb.term
                    {
                        if args.len() == 1 && args[0].domain.is_positive_finite() {
                            target = Some(args[0].clone());
                            continue;
                        }
                    }
                }
                rest.push((fb.clone(), fe.clone()));
            }
            let v = target?;
            let scale = if rest.is_empty() {
                Node::rat(*coeff)
            } else {
                let domain = Domain::from_ratio(*coeff).mul(prod_factors_domain(&rest));
                Node {
                    term: Term::Prod {
                        coeff: *coeff,
                        factors: rest,
                    },
                    domain,
                }
            };
            Some((v, scale))
        }
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SquareKind {
    Sin,
    Cos,
    Sinh,
    Cosh,
}

fn trig_square_atom(atom: &Node) -> Option<(SquareKind, &Node)> {
    let Term::Prod { coeff, factors } = &atom.term else {
        return None;
    };
    if !coeff.is_one() || factors.len() != 1 || !factors[0].1.is_whole(2) {
        return None;
    }
    let Term::Call { function, args } = &factors[0].0.term else {
        return None;
    };
    if args.len() != 1 {
        return None;
    }
    let kind = match function {
        Function::Sin => SquareKind::Sin,
        Function::Cos => SquareKind::Cos,
        Function::Sinh => SquareKind::Sinh,
        Function::Cosh => SquareKind::Cosh,
        _ => return None,
    };
    Some((kind, &args[0]))
}

fn sum_term_count(node: &Node) -> usize {
    match &node.term {
        Term::Sum { constant, terms } => terms.len() + usize::from(!constant.is_zero()),
        _ => 1,
    }
}

fn split_sum(node: Node) -> Vec<Node> {
    let domain = node.domain;
    match node.take_term() {
        Term::Sum { constant, terms } => {
            let mut out = Vec::with_capacity(terms.len() + 1);
            if !constant.is_zero() {
                out.push(Node::rat(constant));
            }
            for (atom, coeff) in terms {
                if coeff.is_one() {
                    out.push(atom);
                } else {
                    let domain = Domain::from_ratio(coeff).mul(atom.domain);
                    out.push(Node {
                        term: Term::Prod {
                            coeff,
                            factors: vec![(atom, Node::rat(Ratio::ONE))],
                        },
                        domain,
                    });
                }
            }
            out
        }
        other => vec![Node {
            term: other,
            domain,
        }],
    }
}

fn to_expr(node: Node) -> Expr {
    crate::work::grow(|| match node.take_term() {
        Term::Rat(ratio) => emit_ratio(ratio),
        Term::Float(value) => Expr::Number(value),
        Term::Opaque(expr) => *expr,
        Term::Neg(inner) => Expr::Negate(Box::new(to_expr(*inner))),
        Term::Fact(inner) => Expr::Factorial(Box::new(to_expr(*inner))),
        Term::OddPow {
            base,
            exp,
            odd_numerator,
        } => Expr::Binary {
            op: BinaryOp::OddRootPower { odd_numerator },
            left: Box::new(to_expr(*base)),
            right: Box::new(to_expr(*exp)),
        },
        Term::RawBinary { op, left, right } => Expr::Binary {
            op,
            left: Box::new(to_expr(*left)),
            right: Box::new(to_expr(*right)),
        },
        Term::Call { function, args } => Expr::Call {
            function,
            arguments: args.into_iter().map(to_expr).collect(),
        },
        Term::Prod { coeff, factors } => emit_prod(coeff, factors),
        Term::Sum { constant, terms } => emit_sum(constant, terms),
    })
}

fn emit_i128(value: i128) -> Expr {
    if value < 0 {
        return Expr::Negate(Box::new(emit_u128(value.unsigned_abs())));
    }
    emit_u128(value.unsigned_abs())
}

fn emit_u128(value: u128) -> Expr {
    const EXACT_LIMIT: u128 = 1 << 53;
    const CHUNK_BITS: u32 = 52;
    const CHUNK_MASK: u128 = (1 << CHUNK_BITS) - 1;
    const CHUNK_SCALE: f64 = (1_u64 << CHUNK_BITS) as f64;
    if value < EXACT_LIMIT {
        return Expr::Number(value as f64);
    }
    let hi = value >> CHUNK_BITS;
    let lo = value & CHUNK_MASK;
    let shifted = Expr::Binary {
        op: BinaryOp::Multiply,
        left: Box::new(emit_u128(hi)),
        right: Box::new(Expr::Number(CHUNK_SCALE)),
    };
    if lo == 0 {
        shifted
    } else {
        Expr::Binary {
            op: BinaryOp::Add,
            left: Box::new(shifted),
            right: Box::new(Expr::Number(lo as f64)),
        }
    }
}

/// If `ratio` has an exact terminating base-10 decimal expansion fitting
/// [`Expr::Decimal`]'s bounds, return `(canonical_positive_digits, exp10)`.
fn ratio_to_canonical_decimal(ratio: Ratio) -> Option<(String, i32)> {
    if ratio.is_zero() {
        return None;
    }
    let num = ratio.numerator().unsigned_abs();
    let den = ratio.denominator().unsigned_abs();
    let twos = den.trailing_zeros();
    let mut rest = den >> twos;
    let mut fives = 0_u32;
    while rest % 5 == 0 {
        rest /= 5;
        fives += 1;
    }
    if rest != 1 {
        return None;
    }
    let exp_neg = twos.max(fives);
    let mut digits = Vec::new();
    let mut n = num;
    while n > 0 {
        digits.push((n % 10) as u8);
        n /= 10;
    }
    let (factor, count) = if twos >= fives {
        (5_u16, twos - fives)
    } else {
        (2_u16, fives - twos)
    };
    for _ in 0..count {
        let mut carry = 0_u16;
        for d in &mut digits {
            let prod = u16::from(*d) * factor + carry;
            *d = (prod % 10) as u8;
            carry = prod / 10;
        }
        while carry > 0 {
            digits.push((carry % 10) as u8);
            carry /= 10;
        }
    }
    let trailing = digits.iter().position(|&d| d != 0)?;
    let significant = &digits[trailing..];
    if significant.is_empty() || significant.len() > 200 {
        return None;
    }
    let exp10 = i32::try_from(trailing)
        .ok()?
        .checked_sub(i32::try_from(exp_neg).ok()?)?;
    if exp10.unsigned_abs() > 1000 {
        return None;
    }
    let text: String = significant
        .iter()
        .rev()
        .map(|&d| (b'0' + d) as char)
        .collect();
    Some((text, exp10))
}

fn emit_ratio(ratio: Ratio) -> Expr {
    let as_f64 = ratio.to_f64();
    if exact::decimal(as_f64) == Some(ratio) {
        return Expr::Number(as_f64);
    }
    // Keep exact binary64 dyadics (e.g. 1/2^60) in Divide form instead of Expr::Decimal.
    if as_f64.is_finite() && Ratio::from_binary(as_f64) != Some(ratio) {
        if let Some((digits, exp10)) = ratio_to_canonical_decimal(ratio) {
            let magnitude = Expr::Decimal {
                value: as_f64.abs(),
                digits: digits.into_boxed_str(),
                exp10,
            };
            return if ratio.is_negative() {
                Expr::Negate(Box::new(magnitude))
            } else {
                magnitude
            };
        }
    }
    let numerator = emit_i128(ratio.numerator());
    if ratio.denominator() == 1 {
        numerator
    } else {
        Expr::Binary {
            op: BinaryOp::Divide,
            left: Box::new(numerator),
            right: Box::new(emit_i128(ratio.denominator())),
        }
    }
}

fn emit_power(base: Node, exp: Node) -> Expr {
    if exp.is_one() {
        return to_expr(base);
    }
    if let Some(ratio) = exp.as_ratio() {
        if ratio == Ratio::HALF && base.domain.is_nonnegative_finite() {
            return Expr::Call {
                function: Function::Sqrt,
                arguments: vec![to_expr(base)],
            };
        }
        if ratio == Ratio::THIRD && base.domain.is_nonnegative_finite() {
            return Expr::Call {
                function: Function::Cbrt,
                arguments: vec![to_expr(base)],
            };
        }
    }
    Expr::Binary {
        op: BinaryOp::Power,
        left: Box::new(to_expr(base)),
        right: Box::new(to_expr(exp)),
    }
}

fn emit_prod(coeff: Ratio, factors: Vec<(Node, Node)>) -> Expr {
    const EXACT_LIMIT: u128 = 1 << 53;
    let negative = coeff.is_negative();
    let abs_num = coeff.numerator().unsigned_abs();
    let abs_den = coeff.denominator().unsigned_abs();
    let mut num_parts: Vec<Expr> = Vec::new();
    let mut den_parts: Vec<Expr> = Vec::new();
    let emitted_compact = if abs_num >= EXACT_LIMIT || abs_den >= EXACT_LIMIT {
        let abs_coeff = if negative {
            coeff.negated().unwrap_or(coeff)
        } else {
            coeff
        };
        let abs_f64 = abs_coeff.to_f64();
        if exact::decimal(abs_f64) == Some(abs_coeff) {
            Some(Expr::Number(abs_f64))
        } else if abs_f64.is_finite() && Ratio::from_binary(abs_f64) != Some(abs_coeff) {
            ratio_to_canonical_decimal(abs_coeff).map(|(digits, exp10)| Expr::Decimal {
                value: abs_f64.abs(),
                digits: digits.into_boxed_str(),
                exp10,
            })
        } else {
            None
        }
    } else {
        None
    };
    if let Some(compact) = emitted_compact {
        num_parts.push(compact);
    } else {
        if abs_num != 1 {
            num_parts.push(emit_u128(abs_num));
        }
        if abs_den != 1 {
            den_parts.push(emit_u128(abs_den));
        }
    }
    for (base, exp) in factors {
        if let Some(ratio) = exp.as_ratio() {
            if ratio.is_negative() {
                if let Some(pos) = ratio.negated() {
                    den_parts.push(emit_power(base, Node::rat(pos)));
                    continue;
                }
            }
        }
        num_parts.push(emit_power(base, exp));
    }
    let num = multiply_exprs(num_parts);
    let combined = if den_parts.is_empty() {
        num
    } else {
        Expr::Binary {
            op: BinaryOp::Divide,
            left: Box::new(num),
            right: Box::new(multiply_exprs(den_parts)),
        }
    };
    if negative {
        Expr::Negate(Box::new(combined))
    } else {
        combined
    }
}

fn multiply_exprs(parts: Vec<Expr>) -> Expr {
    let mut iter = parts.into_iter();
    let Some(mut acc) = iter.next() else {
        return Expr::Number(1.0);
    };
    for part in iter {
        acc = Expr::Binary {
            op: BinaryOp::Multiply,
            left: Box::new(acc),
            right: Box::new(part),
        };
    }
    acc
}

fn emit_sum(constant: Ratio, terms: Vec<(Node, Ratio)>) -> Expr {
    let mut acc: Option<Expr> = (!constant.is_zero()).then(|| emit_ratio(constant));
    for (atom, coeff) in terms {
        let negative = coeff.is_negative();
        let abs_coeff = if negative {
            coeff.negated().unwrap_or(coeff)
        } else {
            coeff
        };
        let piece = if abs_coeff.is_one() {
            to_expr(atom)
        } else {
            Expr::Binary {
                op: BinaryOp::Multiply,
                left: Box::new(emit_ratio(abs_coeff)),
                right: Box::new(to_expr(atom)),
            }
        };
        acc = Some(match acc {
            None => {
                if negative {
                    Expr::Negate(Box::new(piece))
                } else {
                    piece
                }
            }
            Some(existing) => Expr::Binary {
                op: if negative {
                    BinaryOp::Subtract
                } else {
                    BinaryOp::Add
                },
                left: Box::new(existing),
                right: Box::new(piece),
            },
        });
    }
    acc.unwrap_or(Expr::Number(0.0))
}

#[cfg(test)]
mod tests {
    use crate::analysis::{Outcome, Truth};
    use crate::eval::{evaluate, Angle, Point};
    use crate::exact;
    use crate::expr::{BinaryOp, Expr, Function};
    use crate::solve::Solution;
    use crate::test_support::ast::{bin, call1, div, neg, num, pow};
    use crate::test_support::{
        analyse, close_within, eval_rad, exact_in as worked_in, exact_rad as worked,
        nested_unary_postfix, parse_expr as read,
    };

    fn close(left: f64, right: f64) -> bool {
        close_within(left, right, 1e-12)
    }

    #[track_caller]
    fn assert_worked(cases: &[(&str, f64)]) {
        for &(input, expected) in cases {
            assert_eq!(worked(input), expected, "{input}");
        }
    }

    fn nested_parenthesized_power(
        base: &str,
        inner_exp: &str,
        outer_exp: &str,
        depth: usize,
    ) -> String {
        format!(
            "{}{base}{}{}",
            "(".repeat(2 * depth),
            format!(")^({inner_exp})").repeat(depth),
            format!(")^({outer_exp})").repeat(depth),
        )
    }

    #[test]
    fn target_deep_nested_sqrt_and_squares_cancel_to_exact_base() {
        for depth in [128, 500, 2_000] {
            let input = nested_unary_postfix("sqrt(", "2", depth, "\u{b2}", depth);
            assert_eq!(worked(&input), 2.0, "depth {depth} should cancel to 2");
        }
        assert_eq!(
            worked(&nested_unary_postfix("sqrt(", "2", 128, "\u{b2}", 129)),
            4.0
        );
        assert_eq!(
            worked(&nested_unary_postfix("sqrt(", "2", 128, "\u{b2}", 127)),
            2.0_f64.sqrt()
        );
        assert_eq!(
            worked(&nested_unary_postfix(
                "\u{221a}(",
                "3/5",
                200,
                "\u{b2}",
                200
            )),
            0.6
        );
        let explicit = format!(
            "{}{}2{}{}",
            "(".repeat(128),
            "sqrt(".repeat(128),
            ")".repeat(128),
            "^2)".repeat(128)
        );
        assert_eq!(worked(&explicit), 2.0);
    }

    #[test]
    fn target_deep_nested_sqrt_cancels_against_large_power_of_two_exponent() {
        for depth in [128, 500] {
            let roots = nested_unary_postfix("sqrt(", "2", depth, "", 0);
            let input = format!("({roots})^(2^{depth})");
            assert_eq!(worked(&input), 2.0, "depth {depth} with ^(2^{depth})");
        }
        let roots = nested_unary_postfix("sqrt(", "2", 200, "", 0);
        assert_eq!(worked(&format!("({roots})^(2^201)")), 4.0);
    }

    #[test]
    fn target_deep_nested_cbrt_and_arbitrary_rational_roots_cancel() {
        // Cube roots overflow i128 at depth 81 without symbolic simplification.
        for depth in [100, 300] {
            assert_eq!(
                worked(&nested_unary_postfix("cbrt(", "2", depth, "\u{b3}", depth)),
                2.0,
                "cbrt depth {depth}"
            );
            assert_eq!(
                worked(&nested_unary_postfix("cbrt(", "-2", depth, "\u{b3}", depth)),
                -2.0,
                "negative cbrt depth {depth}"
            );
        }
        let cbrt_pow = format!(
            "({})^(3^200)",
            nested_unary_postfix("cbrt(", "2", 200, "", 0)
        );
        assert_eq!(worked(&cbrt_pow), 2.0);

        // Opaque finite base (unknown sign) still cancels through cbrt/cube pairs.
        let opaque = nested_unary_postfix("cbrt(", "sin(1) - 2", 150, "\u{b3}", 150);
        assert!(close(worked(&opaque), 1.0_f64.sin() - 2.0));

        // 5th roots overflow i128 at depth 55; 10th roots at depth 39.
        assert_eq!(
            worked(&nested_parenthesized_power("2", "1/5", "5", 80)),
            2.0
        );
        assert_eq!(
            worked(&nested_parenthesized_power("7", "1/10", "10", 60)),
            7.0
        );

        let mixed = format!(
            "{}5{}{}",
            "sqrt(cbrt(".repeat(100),
            "))".repeat(100),
            "\u{b2}\u{b3}".repeat(100)
        );
        assert_eq!(worked(&mixed), 5.0);
    }

    #[test]
    fn target_deep_root_zipper_stays_linear_in_work_checkpoints() {
        let depth = 4_000;
        let expr = read(&nested_unary_postfix("sqrt(", "2", depth, "\u{b2}", depth));
        // Quadratic sign re-proving would need ~8_000_000+ checkpoints; a linear
        // bottom-up pass stays well below 400_000.
        let answer = crate::work::with_checkpoints(400_000, || exact::value(&expr, Angle::Radians));
        assert_eq!(answer, 2.0);
    }

    #[test]
    fn target_large_cancelling_powers_and_quotients_avoid_overflow() {
        assert_worked(&[
            ("2^2000 / 2^1999", 2.0),
            ("2^2000 * 2^-2000", 1.0),
            ("(2^2000)^(1/2000)", 2.0),
            ("4^1000 / 2^2000", 1.0),
            ("(3^500 * 5^500) / 15^500", 1.0),
            ("(-2)^2000 / (-2)^1999", -2.0),
            ("((-2)^2000)^(1/2000)", 2.0),
            ("((-2)^2001)^(1/2001)", -2.0),
            ("1000000007^500 / 1000000007^499", 1_000_000_007.0),
            ("(2^500 + 2^500) / 2^501", 1.0),
            ("(3 * 2^2000 - 2^2000) / 2^2000", 2.0),
        ]);
    }

    #[test]
    fn target_large_cancelling_factorials_avoid_overflow() {
        assert_worked(&[
            ("1000! / 999!", 1_000.0),
            ("1000! / 1000!", 1.0),
            ("1000! / (998! * 2!)", 499_500.0),
            ("200! / 197!", 200.0 * 199.0 * 198.0),
            ("999! / 1000!", 0.001),
        ]);
    }

    #[test]
    fn target_exponential_and_logarithm_identities_cancel_before_overflow() {
        assert_worked(&[
            ("ln(exp(1000))", 1_000.0),
            ("ln(exp(-1000))", -1_000.0),
            ("exp(ln(5))", 5.0),
            ("ln(e^1000)", 1_000.0),
            ("log2(2^2000)", 2_000.0),
            ("log(10^500)", 500.0),
            ("log(3, 3^500)", 500.0),
            ("exp(1000) * exp(-1000)", 1.0),
            ("2^(log2(7))", 7.0),
            ("10^(log(7))", 7.0),
            ("3^(log(3, 7))", 7.0),
            ("ln(2^1000) / ln(2)", 1_000.0),
            ("ln(2 * exp(1000)) - ln(2)", 1_000.0),
            ("exp(2 * ln(3))", 9.0),
        ]);
        let roots200 = nested_unary_postfix("sqrt(", "2", 200, "", 0);
        assert_eq!(worked(&format!("log2({roots200}) * 2^200")), 1.0);
        assert!(close(worked("exp(1000) / exp(999)"), 1.0_f64.exp()));
        assert!(close(worked("exp(1000)^(1/1000)"), 1.0_f64.exp()));
    }

    #[test]
    fn target_algebraic_radical_trig_and_hyperbolic_cancellations() {
        assert_worked(&[
            // Bounded radical expansions that lose precision in f64 without rewriting.
            ("(1 + \u{221a}2)\u{b2} - 2 * \u{221a}2", 3.0),
            ("(\u{221a}3 + \u{221a}2) * (\u{221a}3 - \u{221a}2)", 1.0),
            ("(\u{221a}5 + 2)\u{b3} - (\u{221a}5 - 2)\u{b3}", 76.0),
            // Catastrophic cancellation and like-term collection with opaque terms.
            (
                "sin(1) + 1000000000000000000 - sin(1) - 1000000000000000000",
                0.0,
            ),
            ("3 * sin(1) + 2 * sin(1) - 5 * sin(1)", 0.0),
            ("sin(2) + sin(-2)", 0.0),
            ("cos(2) - cos(-2)", 0.0),
            ("sin(1)\u{b2} + cos(1)\u{b2}", 1.0),
            ("sin(1)\u{b2} + 3 + cos(1)\u{b2}", 4.0),
            ("5 * sin(2)\u{b2} + 7 + 5 * cos(2)\u{b2}", 12.0),
            ("cosh(1000)\u{b2} - sinh(1000)\u{b2}", 1.0),
            ("sqrt(sin(1)\u{b2} + 1)\u{b2} - sin(1)\u{b2}", 1.0),
            ("sqrt((-(2^500))\u{b2}) / 2^500", 1.0),
            ("abs(-exp(1000)) / exp(1000)", 1.0),
            ("hypot(2^1000, 0) / 2^1000", 1.0),
            ("hypot(sin(1), cos(1))\u{b2}", 1.0),
        ]);
    }

    #[test]
    fn target_constant_truth_and_solver_coefficients_benefit_from_optimizer() {
        let eq_roots = format!(
            "{} = 2",
            nested_unary_postfix("sqrt(", "2", 200, "\u{b2}", 200)
        );
        for input in [eq_roots.as_str(), "2^2000 / 2^1999 = 2"] {
            assert!(matches!(
                analyse(input).outcome,
                Outcome::Truth(Truth::True)
            ));
        }
        match analyse("x = 2^2000 / 2^1999").outcome {
            Outcome::Solved {
                solution: Solution::Certified { values, .. },
                ..
            } => assert_eq!(values, vec![2.0]),
            other => panic!("expected certified solution x = 2, got {other:?}"),
        }
    }

    #[test]
    fn baseline_power_caret_remains_right_associative_power_tower() {
        assert_worked(&[("2^3^2", 512.0), ("sqrt(sqrt(sqrt(2)))^2^2^2", 4.0)]);
        assert!(worked("sqrt(sqrt(sqrt(sqrt(2))))^2^2^2^2").is_infinite());
    }

    #[test]
    fn baseline_domain_violations_and_nans_are_never_cancelled_away() {
        for nan_input in [
            "sqrt(-1)\u{b2}",
            "sqrt(-2)\u{b2}",
            "sqrt(-4) * sqrt(-4)",
            "(-2)^(1/2) * (-2)^(1/2)",
            "exp(ln(-1))",
            "0 / 0",
            "sin(0) / sin(0)",
            "(1 - 1) / (1 - 1)",
            "(1/0) - (1/0)",
            "(1/0) / (1/0)",
            "0 * (1/0)",
            "0 * sqrt(-1)",
            "sqrt(-1) - sqrt(-1)",
            "sqrt(-1) / sqrt(-1)",
            "log(1, 1)",
            "(-1)! / (-1)!",
        ] {
            assert!(
                worked(nan_input).is_nan(),
                "{nan_input} must remain NaN, got {}",
                worked(nan_input)
            );
        }

        // Valid edge values whose naive rewrite would introduce NaN.
        assert!(close(worked("ln((-2)^2)"), 4.0_f64.ln()));
        assert_worked(&[
            ("ln(0^0)", 0.0),
            ("ln(1^(1/0))", 0.0),
            ("exp(ln(0))", 0.0),
            ("0^0", 1.0),
        ]);
        assert!(worked("0^(-1)").is_infinite());
        assert!(worked("log(1, 5)").is_infinite());
    }

    #[test]
    fn baseline_negative_bases_and_odd_roots_preserve_signs() {
        assert_worked(&[
            ("((-2)^2)^(1/2)", 2.0),
            ("sqrt((-3)^2)", 3.0),
            ("(-8)^(1/3)", -2.0),
            ("(-8)^(2/3)", 4.0),
            ("(-2)^3", -8.0),
            ("(-2)^2", 4.0),
            ("-2^2", -4.0),
            ("cbrt(-8)", -2.0),
            ("cbrt(-27)\u{b3}", -27.0),
            ("(-2)^(1/3) * (-2)^(1/3) * (-2)^(1/3)", -2.0),
        ]);
    }

    #[test]
    fn baseline_angle_modes_and_angle_unit_stay_sound() {
        for (input, angle, expected) in [
            ("sin(90)", Angle::Degrees, 1.0),
            ("sin(90)", Angle::Radians, 90.0_f64.sin()),
            ("sin(30)\u{b2} + cos(30)\u{b2}", Angle::Degrees, 1.0),
            ("sin(30)\u{b2} + cos(30)\u{b2}", Angle::Radians, 1.0),
            ("diff(sin(x), x, 0)", Angle::Radians, 1.0),
            (
                "diff(sin(x), x, 0)",
                Angle::Degrees,
                std::f64::consts::PI / 180.0,
            ),
        ] {
            assert!(
                close(worked_in(input, angle), expected),
                "{input} ({angle:?})"
            );
        }
    }

    #[test]
    fn baseline_variable_plots_solver_holes_and_complex_branches_stay_intact() {
        let sq = analyse("sqrt(x)\u{b2}");
        assert!(sq.sample(Point::at(-1.0, 0.0)).is_nan());
        assert!(close(sq.sample(Point::at(4.0, 0.0)), 4.0));

        let ratio = analyse("x / x");
        assert!(ratio.sample(Point::at(0.0, 0.0)).is_nan());
        assert_eq!(ratio.sample(Point::at(5.0, 0.0)), 1.0);

        assert!(matches!(
            analyse("x / x = 1").outcome,
            Outcome::Solved {
                solution: Solution::EveryDefinedValue,
                ..
            }
        ));

        // Complex branch cut must not collapse ln(exp(2*pi*i)) to 2*pi*i.
        for (input, expected_re) in [
            ("ln(exp(2 * pi * i))", 0.0),
            ("ln(exp(1 + 2 * pi * i))", 1.0),
        ] {
            let matches = |v: f64| {
                if expected_re == 0.0 {
                    v.abs() < 1e-12
                } else {
                    close(v, expected_re)
                }
            };
            match analyse(input).outcome {
                Outcome::Value(value) => assert!(matches(value), "{input}: {value}"),
                Outcome::Complex { re, im } => {
                    assert!(matches(re) && im.abs() < 1e-12, "{input}: ({re}, {im})");
                }
                other => panic!("expected principal branch value for {input}, got {other:?}"),
            }
        }
    }

    #[test]
    fn baseline_random_constant_expressions_agree_with_unsimplified_evaluator() {
        fn next(seed: &mut u64) -> usize {
            *seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (*seed >> 33) as usize
        }
        fn generated(seed: &mut u64, depth: usize) -> Expr {
            const LEAVES: [f64; 10] = [-4.0, -2.0, -1.0, -0.5, 0.0, 0.5, 1.0, 2.0, 3.0, 5.0];
            if depth == 0 {
                return num(LEAVES[next(seed) % LEAVES.len()]);
            }
            let left = generated(seed, depth - 1);
            match next(seed) % 14 {
                0 => neg(left),
                1 => call1(Function::Sqrt, left),
                2 => call1(Function::Cbrt, left),
                3 => call1(Function::Abs, left),
                4 => call1(Function::Ln, left),
                5 => call1(Function::Exp, call1(Function::Tanh, left)),
                6 => call1(Function::Sin, left),
                7 => call1(Function::Cos, left),
                8 => {
                    let exp = [-2.0, -1.0, 0.0, 0.5, 2.0, 3.0][next(seed) % 6];
                    pow(left, num(exp))
                }
                9 => bin(
                    BinaryOp::OddRootPower {
                        odd_numerator: next(seed) % 2 == 0,
                    },
                    left,
                    div(num(if next(seed) % 2 == 0 { 1.0 } else { 2.0 }), num(3.0)),
                ),
                other => bin(
                    [
                        BinaryOp::Add,
                        BinaryOp::Subtract,
                        BinaryOp::Multiply,
                        BinaryOp::Divide,
                    ][other - 10],
                    left,
                    generated(seed, depth - 1),
                ),
            }
        }

        fn eval_unsigned_zero(expr: &Expr) -> f64 {
            fn norm(value: f64) -> f64 {
                if value == 0.0 {
                    0.0
                } else {
                    value
                }
            }
            match expr {
                Expr::Number(value) | Expr::Decimal { value, .. } => norm(*value),
                Expr::Negate(inner) => norm(-eval_unsigned_zero(inner)),
                Expr::Binary { op, left, right } => {
                    let (a, b) = (eval_unsigned_zero(left), eval_unsigned_zero(right));
                    norm(match op {
                        BinaryOp::Add => a + b,
                        BinaryOp::Subtract => a - b,
                        BinaryOp::Multiply => a * b,
                        BinaryOp::Divide => a / b,
                        BinaryOp::Power => crate::eval::power(a, b),
                        BinaryOp::OddRootPower { odd_numerator } => {
                            crate::eval::odd_root_power(a, b, *odd_numerator)
                        }
                        BinaryOp::Remainder => a.rem_euclid(b),
                    })
                }
                Expr::Call {
                    function,
                    arguments,
                } => {
                    let values: Vec<f64> = arguments.iter().map(eval_unsigned_zero).collect();
                    let mut terms = 10_000;
                    norm(crate::eval::call(
                        *function,
                        &values,
                        Angle::Radians,
                        &mut terms,
                    ))
                }
                _ => evaluate(expr, Point::ORIGIN, Angle::Radians),
            }
        }

        let mut seed = 0x5eed_cafe_1234_5678_u64;
        let mut finite_cases = 0;
        let mut nan_cases = 0;
        for _ in 0..3_000 {
            let mut expr = generated(&mut seed, 4);
            crate::expr::classify_powers(&mut expr);
            let reference = eval_unsigned_zero(&expr);
            let actual = exact::value(&expr, Angle::Radians);
            if reference.is_nan() {
                assert!(
                    actual.is_nan(),
                    "{expr:?} evaluated to NaN in reference but {actual} after simplify"
                );
                nan_cases += 1;
            } else if reference.is_infinite() {
                assert!(
                    actual.is_infinite(),
                    "{expr:?}: reference={reference}, actual={actual}"
                );
            } else {
                finite_cases += 1;
                let tol = 1e-6 * reference.abs().max(actual.abs()).max(1.0);
                assert!(
                    (actual - reference).abs() <= tol,
                    "{expr:?}: reference={reference}, actual={actual}"
                );
            }
        }
        assert!(finite_cases > 500, "too few finite cases: {finite_cases}");
        assert!(nan_cases > 200, "too few NaN cases: {nan_cases}");
    }

    #[test]
    fn baseline_large_expansions_and_series_stay_bounded_and_accurate() {
        // Must not blow up expanding (1 + sqrt(2))^500.
        let (huge, floating) = (
            worked("(1 + \u{221a}2)^500"),
            eval_rad("(1 + \u{221a}2)^500"),
        );
        assert!(close(huge, floating) || (huge.is_infinite() && floating.is_infinite()));

        let wide = "(1 + \u{221a}2 + \u{221a}3 + \u{221a}5 + \u{221a}7 + \u{221a}11)^4";
        assert!(close(worked(wide), eval_rad(wide)));

        assert_worked(&[
            ("sum(n^3, n, 1, 100) - sum(n, n, 1, 100)\u{b2}", 0.0),
            ("prod(sqrt(2), n, 1, 10)", 32.0),
        ]);
    }
}
