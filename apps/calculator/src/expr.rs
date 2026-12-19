//! Parser and AST kept separate from crate::eval and crate::solve so one line can be evaluated,
//! solved, or plotted; errors carry byte spans.
//! Accepts written-math syntax (juxtaposition, bracketless calls, ×÷−√π²) and resolves ANS to the
//! full prior number rather than its 12-digit display.

use crate::derive::{self, By};

/// Closed two-variable set rather than user-defined names, because plots only have two axes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Var {
    X,
    Y,
}

impl Var {
    pub const fn name(self) -> &'static str {
        match self {
            Self::X => "x",
            Self::Y => "y",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Variables {
    pub x: bool,
    pub y: bool,
}

impl Variables {
    pub const NONE: Self = Self { x: false, y: false };

    pub const fn of(var: Var) -> Self {
        match var {
            Var::X => Self { x: true, y: false },
            Var::Y => Self { x: false, y: true },
        }
    }

    pub const fn union(self, other: Self) -> Self {
        Self {
            x: self.x || other.x,
            y: self.y || other.y,
        }
    }

    pub const fn count(self) -> usize {
        (self.x as usize) + (self.y as usize)
    }

    pub const fn is_empty(self) -> bool {
        !self.x && !self.y
    }

    pub const fn contains(self, var: Var) -> bool {
        match var {
            Var::X => self.x,
            Var::Y => self.y,
        }
    }

    pub const fn single(self) -> Option<Var> {
        match (self.x, self.y) {
            (true, false) => Some(Var::X),
            (false, true) => Some(Var::Y),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Subtract,
    Multiply,
    Divide,
    Power,
    /// A constant reduced rational exponent with an odd denominator.
    OddRootPower {
        odd_numerator: bool,
    },
    Remainder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Function {
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
    Sinh,
    Cosh,
    Tanh,
    Exp,
    Ln,
    Log,
    Log2,
    Sqrt,
    Cbrt,
    Abs,
    Re,
    Im,
    Arg,
    Conj,
    Sign,
    Floor,
    Ceil,
    Round,
    Min,
    Max,
    Modulo,
    Hypot,
    Gamma,
    Zeta,
    BesselJ,
    IsPrime,
    PrimePi,
    Mobius,
    Gcd,
    Lcm,
    /// Generated derivative of `hypot(a, b)`, taking `a, b, da, db`.
    HypotSlope,
    /// Generated componentwise midpoint, without overflowing the sum.
    Midpoint,
    /// Generated real component of `(num_re + i*num_im) / (den_re + i*den_im)`.
    /// Arguments are `den_re, den_im, num_re, num_im`.
    QuotientReal,
    /// Generated imaginary component, with the same argument order.
    QuotientImag,
}

impl Function {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sin => "sin",
            Self::Cos => "cos",
            Self::Tan => "tan",
            Self::Asin => "asin",
            Self::Acos => "acos",
            Self::Atan => "atan",
            Self::Atan2 => "atan2",
            Self::Sinh => "sinh",
            Self::Cosh => "cosh",
            Self::Tanh => "tanh",
            Self::Exp => "exp",
            Self::Ln => "ln",
            Self::Log => "log",
            Self::Log2 => "log2",
            Self::Sqrt => "sqrt",
            Self::Cbrt => "cbrt",
            Self::Abs => "abs",
            Self::Re => "re",
            Self::Im => "im",
            Self::Arg => "arg",
            Self::Conj => "conj",
            Self::Sign => "sign",
            Self::Floor => "floor",
            Self::Ceil => "ceil",
            Self::Round => "round",
            Self::Min => "min",
            Self::Max => "max",
            Self::Modulo => "mod",
            Self::Hypot => "hypot",
            Self::Gamma => "gamma",
            Self::Zeta => "zeta",
            Self::BesselJ => "besselj",
            Self::IsPrime => "isprime",
            Self::PrimePi => "primepi",
            Self::Mobius => "mu",
            Self::Gcd => "gcd",
            Self::Lcm => "lcm",
            Self::HypotSlope => "hypot_slope",
            Self::Midpoint => "midpoint",
            Self::QuotientReal => "quotient_re",
            Self::QuotientImag => "quotient_im",
        }
    }

    pub(crate) const fn arity(self) -> (usize, usize) {
        match self {
            // 1-arg log(v) is base-10; 2-arg log(b, v) takes (base, value).
            Self::Log => (1, 2),
            Self::Atan2 | Self::Modulo | Self::Hypot | Self::BesselJ | Self::Midpoint => (2, 2),
            Self::HypotSlope | Self::QuotientReal | Self::QuotientImag => (4, 4),
            Self::Min | Self::Max => (1, 8),
            Self::Gcd | Self::Lcm => (2, 8),
            _ => (1, 1),
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "sin" => Self::Sin,
            "cos" => Self::Cos,
            "tan" => Self::Tan,
            "asin" | "arcsin" => Self::Asin,
            "acos" | "arccos" => Self::Acos,
            "atan" | "arctan" => Self::Atan,
            "atan2" => Self::Atan2,
            "sinh" => Self::Sinh,
            "cosh" => Self::Cosh,
            "tanh" => Self::Tanh,
            "exp" => Self::Exp,
            "ln" => Self::Ln,
            "log" | "log10" => Self::Log,
            "log2" => Self::Log2,
            "sqrt" => Self::Sqrt,
            "cbrt" => Self::Cbrt,
            "abs" => Self::Abs,
            "re" => Self::Re,
            "im" => Self::Im,
            "arg" => Self::Arg,
            "conj" => Self::Conj,
            "sign" | "sgn" => Self::Sign,
            "floor" => Self::Floor,
            "ceil" => Self::Ceil,
            "round" => Self::Round,
            "min" => Self::Min,
            "max" => Self::Max,
            "mod" => Self::Modulo,
            "hypot" => Self::Hypot,
            "gamma" => Self::Gamma,
            "zeta" => Self::Zeta,
            "besselj" => Self::BesselJ,
            "isprime" => Self::IsPrime,
            "primepi" => Self::PrimePi,
            "mu" | "moebius" => Self::Mobius,
            "gcd" => Self::Gcd,
            "lcm" => Self::Lcm,
            _ => return None,
        })
    }
}

/// Bound-variable series forms; Integral shares Sum's scoping.
/// iterate(term, w, start, times) substitutes term into w iteratively; escape counts steps until
/// divergence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Series {
    Sum,
    Product,
    Integral,
    Iterate,
    Escape,
    /// family(term, n, from, to): evaluates term per integer step as multiple curves, or as a value
    /// list when it has no x or y.
    Family,
    /// orbit(term, w, start, times): discards the first half of iterations (transient) and yields
    /// all second-half values as dots over x/y or a cycle list.
    Orbit,
}

impl Series {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sum => "sum",
            Self::Product => "prod",
            Self::Integral => "int",
            Self::Iterate => "iterate",
            Self::Escape => "escape",
            Self::Family => "family",
            Self::Orbit => "orbit",
        }
    }

    const fn arguments(self) -> &'static str {
        match self {
            Self::Sum | Self::Product | Self::Family => "(term, n, from, to)",
            Self::Integral => "(term, u, from, to)",
            Self::Iterate | Self::Escape | Self::Orbit => "(term, w, start, times)",
        }
    }

    pub const fn empty(self) -> f64 {
        match self {
            Self::Sum
            | Self::Integral
            | Self::Iterate
            | Self::Escape
            | Self::Family
            | Self::Orbit => 0.0,
            Self::Product => 1.0,
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "sum" => Some(Self::Sum),
            "prod" | "product" => Some(Self::Product),
            "int" | "integral" => Some(Self::Integral),
            "iterate" => Some(Self::Iterate),
            "escape" => Some(Self::Escape),
            "family" => Some(Self::Family),
            "orbit" => Some(Self::Orbit),
            _ => None,
        }
    }
}

/// A name as it was written, with where in the line it starts and ends.
type Spanned = (String, usize, usize);

pub const FLOW_NAME: &str = "flow";

/// The most names one flow may move together: a double pendulum needs four,
/// and twice that is as many as a line can sensibly write a rate for.
pub const MOST_FLOWING: usize = 8;

/// flow(rate, (p, q), start, time): coupled continuous ODE or discrete iteration.
/// rates and of bind t at self.slot and names in following slots; start, from, and to evaluate in
/// the outer scope (so starting at (x, y) runs per pixel).
#[derive(Clone, Debug, PartialEq)]
pub struct Flow {
    pub motion: Motion,
    /// The slot `t` counts in; name `k` counts in `slot + 1 + k`.
    pub slot: usize,
    /// The names, as they were written, for saying where it ended.
    pub names: Vec<String>,
    pub rates: Vec<Expr>,
    pub start: Vec<Expr>,
    pub from: Expr,
    pub to: Expr,
    /// Output expressions evaluated at the end state (1 scalar, or 2 for plane coloring); defaults
    /// to the first 1-2 state names.
    pub of: Vec<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Flow,
    /// Discrete multi-variable iterate: rates gives each variable's next value per step, returning
    /// the final state.
    Iterate,
    /// Discrete multi-variable escape: returns smooth step count until divergence (like
    /// Series::Escape), or nothing when bounded.
    Escape,
}

impl Flow {
    pub fn parts(&self) -> impl Iterator<Item = &Expr> {
        self.rates
            .iter()
            .chain(&self.start)
            .chain([&self.from, &self.to])
            .chain(&self.of)
    }

    fn parts_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        self.rates
            .iter_mut()
            .chain(&mut self.start)
            .chain([&mut self.from, &mut self.to])
            .chain(&mut self.of)
    }

    pub fn bound_parts(&self) -> impl Iterator<Item = &Expr> {
        self.rates.iter().chain(&self.of)
    }

    pub fn outer_parts(&self) -> impl Iterator<Item = &Expr> {
        self.start.iter().chain([&self.from, &self.to])
    }

    pub fn bound(&self) -> usize {
        self.names.len() + 1
    }
}

/// Named mathematical constants preserved symbolically in the tree so algebraic
/// equivalence can distinguish exact `pi` or `e` from rounded decimal literals.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Constant {
    Pi,
    Tau,
    E,
    Phi,
}

impl Constant {
    pub const fn value(self) -> f64 {
        match self {
            Self::Pi => std::f64::consts::PI,
            Self::Tau => std::f64::consts::TAU,
            Self::E => std::f64::consts::E,
            Self::Phi => 1.618_033_988_749_895,
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "pi" => Self::Pi,
            "tau" => Self::Tau,
            "e" => Self::E,
            "phi" => Self::Phi,
            _ => return None,
        })
    }
}

pub enum Expr {
    Number(f64),
    /// Positive decimal literal whose exact digits * 10^exp10 differs from the shortest decimal of
    /// its rounded f64 value.
    /// Numeric evaluators read value directly; exact and symbolic engines read digits * 10^exp10.
    Decimal {
        value: f64,
        digits: Box<str>,
        exp10: i32,
    },
    Constant(Constant),
    Variable(Var),
    /// Radians per active angle unit (1 or pi/180), emitted only by derivatives because trig slopes
    /// depend on angle unit.
    AngleUnit,
    /// Imaginary unit i; expressions containing it are evaluated over complex numbers by
    /// crate::complex.
    Imaginary,
    /// Series/flow bound variable referenced by de Bruijn level (number of enclosing binders at the
    /// binding site), so inner binders see outer ones.
    Index(usize),
    Series {
        kind: Series,
        /// Which [`Expr::Index`] the term counts with.
        slot: usize,
        term: Box<Expr>,
        from: Box<Expr>,
        to: Box<Expr>,
    },
    Flow(Box<Flow>),
    Negate(Box<Expr>),
    Factorial(Box<Expr>),
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Call {
        function: Function,
        arguments: Vec<Expr>,
    },
}

impl Drop for Expr {
    fn drop(&mut self) {
        // Transfer the tree's existing child allocations while detaching it;
        // retaining the boxes avoids moving every full node into a new buffer.
        #[allow(clippy::vec_box)]
        fn detach(expr: &mut Expr, pending: &mut Vec<Box<Expr>>) {
            let mut take = |child: &mut Box<Expr>| {
                pending.push(std::mem::replace(child, Box::new(Expr::Number(0.0))))
            };
            match expr {
                Expr::Negate(inner) | Expr::Factorial(inner) => take(inner),
                Expr::Binary { left, right, .. } => {
                    take(left);
                    take(right);
                }
                Expr::Series { term, from, to, .. } => {
                    take(term);
                    take(from);
                    take(to);
                }
                Expr::Call { arguments, .. } => {
                    pending.extend(std::mem::take(arguments).into_iter().map(Box::new))
                }
                Expr::Flow(flow) => {
                    for parts in [&mut flow.rates, &mut flow.start, &mut flow.of] {
                        pending.extend(std::mem::take(parts).into_iter().map(Box::new));
                    }
                    for bound in [&mut flow.from, &mut flow.to] {
                        pending.push(Box::new(std::mem::replace(bound, Expr::Number(0.0))));
                    }
                }
                _ => {}
            }
        }
        let mut pending = Vec::new();
        detach(self, &mut pending);
        while let Some(mut child) = pending.pop() {
            detach(&mut child, &mut pending);
        }
    }
}
impl Clone for Expr {
    fn clone(&self) -> Self {
        crate::work::grow(|| match self {
            Self::Number(value) => Self::Number(*value),
            Self::Decimal {
                value,
                digits,
                exp10,
            } => Self::Decimal {
                value: *value,
                digits: digits.clone(),
                exp10: *exp10,
            },
            Self::Constant(constant) => Self::Constant(*constant),
            Self::Variable(var) => Self::Variable(*var),
            Self::AngleUnit => Self::AngleUnit,
            Self::Imaginary => Self::Imaginary,
            Self::Index(slot) => Self::Index(*slot),
            Self::Negate(inner) => Self::Negate(inner.clone()),
            Self::Factorial(inner) => Self::Factorial(inner.clone()),
            Self::Binary { op, left, right } => Self::Binary {
                op: *op,
                left: left.clone(),
                right: right.clone(),
            },
            Self::Series {
                kind,
                slot,
                term,
                from,
                to,
            } => Self::Series {
                kind: *kind,
                slot: *slot,
                term: term.clone(),
                from: from.clone(),
                to: to.clone(),
            },
            Self::Call {
                function,
                arguments,
            } => Self::Call {
                function: *function,
                arguments: arguments.clone(),
            },
            Self::Flow(flow) => Self::Flow(flow.clone()),
        })
    }
}
impl PartialEq for Expr {
    fn eq(&self, other: &Self) -> bool {
        crate::work::grow(|| match (self, other) {
            (Self::Number(a), Self::Number(b)) => a == b,
            (
                Self::Decimal {
                    value: av,
                    digits: ad,
                    exp10: ae,
                },
                Self::Decimal {
                    value: bv,
                    digits: bd,
                    exp10: be,
                },
            ) => av == bv && ad == bd && ae == be,
            (Self::Constant(a), Self::Constant(b)) => a == b,
            (Self::Variable(a), Self::Variable(b)) => a == b,
            (Self::Index(a), Self::Index(b)) => a == b,
            (Self::AngleUnit, Self::AngleUnit) | (Self::Imaginary, Self::Imaginary) => true,
            (Self::Negate(a), Self::Negate(b)) | (Self::Factorial(a), Self::Factorial(b)) => a == b,
            (
                Self::Binary {
                    op: a,
                    left: al,
                    right: ar,
                },
                Self::Binary {
                    op: b,
                    left: bl,
                    right: br,
                },
            ) => a == b && al == bl && ar == br,
            (
                Self::Series {
                    kind: a,
                    slot: ai,
                    term: at,
                    from: af,
                    to: au,
                },
                Self::Series {
                    kind: b,
                    slot: bi,
                    term: bt,
                    from: bf,
                    to: bu,
                },
            ) => a == b && ai == bi && at == bt && af == bf && au == bu,
            (
                Self::Call {
                    function: a,
                    arguments: aa,
                },
                Self::Call {
                    function: b,
                    arguments: ba,
                },
            ) => a == b && aa == ba,
            (Self::Flow(a), Self::Flow(b)) => a == b,
            _ => false,
        })
    }
}
impl std::fmt::Debug for Expr {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut text = String::new();
        self.debug_into(&mut text);
        formatter.write_str(&text)
    }
}

impl Expr {
    fn debug_into(&self, text: &mut String) {
        use std::fmt::Write;
        crate::work::grow(|| match self {
            Self::Number(value) => write!(text, "Number({value:?})").unwrap(),
            Self::Decimal {
                value,
                digits,
                exp10,
            } => write!(text, "Decimal({value:?}, {digits:?}e{exp10})").unwrap(),
            Self::Constant(constant) => write!(text, "Constant({constant:?})").unwrap(),
            Self::Variable(var) => write!(text, "Variable({var:?})").unwrap(),
            Self::Index(slot) => write!(text, "Index({slot})").unwrap(),
            Self::AngleUnit => text.push_str("AngleUnit"),
            Self::Imaginary => text.push_str("Imaginary"),
            Self::Negate(inner) | Self::Factorial(inner) => {
                text.push_str(if matches!(self, Self::Negate(_)) {
                    "Negate("
                } else {
                    "Factorial("
                });
                inner.debug_into(text);
                text.push(')');
            }
            Self::Binary { op, left, right } => {
                write!(text, "Binary {{ op: {op:?}, left: ").unwrap();
                left.debug_into(text);
                text.push_str(", right: ");
                right.debug_into(text);
                text.push_str(" }");
            }
            Self::Series {
                kind,
                slot,
                term,
                from,
                to,
            } => {
                write!(text, "Series {{ kind: {kind:?}, slot: {slot}, term: ").unwrap();
                term.debug_into(text);
                text.push_str(", from: ");
                from.debug_into(text);
                text.push_str(", to: ");
                to.debug_into(text);
                text.push_str(" }");
            }
            Self::Call {
                function,
                arguments,
            } => {
                write!(text, "Call {{ function: {function:?}, arguments: [").unwrap();
                for (i, argument) in arguments.iter().enumerate() {
                    if i != 0 {
                        text.push_str(", ");
                    }
                    argument.debug_into(text);
                }
                text.push_str("] }");
            }
            Self::Flow(flow) => {
                write!(
                    text,
                    "Flow {{ slot: {}, names: {:?}, parts: [",
                    flow.slot, flow.names
                )
                .unwrap();
                for (i, part) in flow.parts().enumerate() {
                    if i != 0 {
                        text.push_str(", ");
                    }
                    part.debug_into(text);
                }
                text.push_str("] }");
            }
        });
    }
}

impl Expr {
    pub fn variables(&self) -> Variables {
        crate::work::grow(|| match self {
            Self::Number(_)
            | Self::Decimal { .. }
            | Self::Constant(_)
            | Self::Index(_)
            | Self::AngleUnit
            | Self::Imaginary => Variables::NONE,
            Self::Variable(var) => Variables::of(*var),
            Self::Series { term, from, to, .. } => term
                .variables()
                .union(from.variables())
                .union(to.variables()),
            Self::Negate(inner) | Self::Factorial(inner) => inner.variables(),
            Self::Binary { left, right, .. } => left.variables().union(right.variables()),
            Self::Call { arguments, .. } => {
                arguments.iter().fold(Variables::NONE, |found, argument| {
                    found.union(argument.variables())
                })
            }
            Self::Flow(flow) => flow
                .parts()
                .fold(Variables::NONE, |found, part| found.union(part.variables())),
        })
    }

    pub fn is_complex(&self) -> bool {
        crate::work::grow(|| match self {
            Self::Imaginary => true,
            Self::Number(_)
            | Self::Decimal { .. }
            | Self::Constant(_)
            | Self::Variable(_)
            | Self::Index(_)
            | Self::AngleUnit => false,
            Self::Series { term, from, to, .. } => {
                term.is_complex() || from.is_complex() || to.is_complex()
            }
            Self::Negate(inner) | Self::Factorial(inner) => inner.is_complex(),
            Self::Binary { left, right, .. } => left.is_complex() || right.is_complex(),
            Self::Call { arguments, .. } => arguments.iter().any(Self::is_complex),
            Self::Flow(flow) => flow.parts().any(Self::is_complex),
        })
    }

    /// Smallest referenced Index slot; lets a plot hoist and evaluate closed sub-series (no outer
    /// slots) once instead of per pixel.
    pub fn outermost_index(&self) -> Option<usize> {
        crate::work::grow(|| match self {
            Self::Number(_)
            | Self::Decimal { .. }
            | Self::Constant(_)
            | Self::Variable(_)
            | Self::AngleUnit
            | Self::Imaginary => None,
            Self::Index(slot) => Some(*slot),
            Self::Series { term, from, to, .. } => [term, from, to]
                .into_iter()
                .filter_map(|part| part.outermost_index())
                .min(),
            Self::Negate(inner) | Self::Factorial(inner) => inner.outermost_index(),
            Self::Binary { left, right, .. } => {
                match (left.outermost_index(), right.outermost_index()) {
                    (Some(left), Some(right)) => Some(left.min(right)),
                    (left, right) => left.or(right),
                }
            }
            Self::Call { arguments, .. } => {
                arguments.iter().filter_map(Self::outermost_index).min()
            }
            Self::Flow(flow) => flow.parts().filter_map(Self::outermost_index).min(),
        })
    }

    pub fn has_flow(&self) -> bool {
        crate::work::grow(|| match self {
            Self::Number(_)
            | Self::Decimal { .. }
            | Self::Constant(_)
            | Self::Variable(_)
            | Self::Index(_)
            | Self::AngleUnit
            | Self::Imaginary => false,
            Self::Flow(_) => true,
            Self::Series { term, from, to, .. } => {
                term.has_flow() || from.has_flow() || to.has_flow()
            }
            Self::Negate(inner) | Self::Factorial(inner) => inner.has_flow(),
            Self::Binary { left, right, .. } => left.has_flow() || right.has_flow(),
            Self::Call { arguments, .. } => arguments.iter().any(Self::has_flow),
        })
    }

    pub fn reads_slot(&self, slot: usize) -> bool {
        crate::work::grow(|| match self {
            Self::Number(_)
            | Self::Decimal { .. }
            | Self::Constant(_)
            | Self::Variable(_)
            | Self::AngleUnit
            | Self::Imaginary => false,
            Self::Index(read) => *read == slot,
            Self::Series { term, from, to, .. } => [term, from, to]
                .into_iter()
                .any(|part| part.reads_slot(slot)),
            Self::Flow(flow) => flow.parts().any(|part| part.reads_slot(slot)),
            Self::Negate(inner) | Self::Factorial(inner) => inner.reads_slot(slot),
            Self::Binary { left, right, .. } => left.reads_slot(slot) || right.reads_slot(slot),
            Self::Call { arguments, .. } => arguments.iter().any(|part| part.reads_slot(slot)),
        })
    }

    /// Whether a counting slot is read outside the term that binds it.
    /// Unlike `outermost_index`, this asks whether the whole tree is closed.
    fn has_free_counting_index(&self) -> bool {
        struct Binding<'a> {
            slot: usize,
            outer: Option<&'a Binding<'a>>,
        }
        fn free(expr: &Expr, active: Option<&Binding<'_>>) -> bool {
            crate::work::grow(|| {
                crate::work::checkpoint();
                match expr {
                    Expr::Index(slot) => {
                        let mut binding = active;
                        while let Some(current) = binding {
                            crate::work::checkpoint();
                            if current.slot == *slot {
                                return false;
                            }
                            binding = current.outer;
                        }
                        true
                    }
                    Expr::Series {
                        slot,
                        term,
                        from,
                        to,
                        ..
                    } => {
                        // A series binds its slot only in its term, not its bounds.
                        free(from, active)
                            || free(to, active)
                            || free(
                                term,
                                Some(&Binding {
                                    slot: *slot,
                                    outer: active,
                                }),
                            )
                    }
                    Expr::Negate(inner) | Expr::Factorial(inner) => free(inner, active),
                    Expr::Binary { left, right, .. } => free(left, active) || free(right, active),
                    Expr::Call { arguments, .. } => {
                        arguments.iter().any(|argument| free(argument, active))
                    }
                    Expr::Flow(flow) => {
                        // A flow binds `t` and its names in its rate and its
                        // answer, and nowhere else.
                        if flow.outer_parts().any(|part| free(part, active)) {
                            return true;
                        }
                        fn binding<'a>(
                            slots: std::ops::Range<usize>,
                            outer: Option<&'a Binding<'a>>,
                            body: &dyn Fn(Option<&Binding<'_>>) -> bool,
                        ) -> bool {
                            let mut slots = slots;
                            match slots.next() {
                                None => body(outer),
                                Some(slot) => binding(slots, Some(&Binding { slot, outer }), body),
                            }
                        }
                        binding(flow.slot..flow.slot + flow.bound(), active, &|inner| {
                            flow.bound_parts().any(|part| free(part, inner))
                        })
                    }
                    Expr::Number(_)
                    | Expr::Decimal { .. }
                    | Expr::Constant(_)
                    | Expr::Variable(_)
                    | Expr::AngleUnit
                    | Expr::Imaginary => false,
                }
            })
        }
        free(self, None)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Statement {
    pub left: Expr,
    pub right: Option<Expr>,
}

impl Statement {
    pub fn variables(&self) -> Variables {
        crate::work::grow(|| {
            let left = self.left.variables();
            self.right
                .as_ref()
                .map_or(left, |right| left.union(right.variables()))
        })
    }

    pub const fn is_equation(&self) -> bool {
        self.right.is_some()
    }

    pub fn is_complex(&self) -> bool {
        crate::work::grow(|| {
            self.left.is_complex() || self.right.as_ref().is_some_and(Expr::is_complex)
        })
    }
}

const DERIVATIVE_NAMES: [&str; 2] = ["diff", "derivative"];

pub const PARAMETER_NAME: &str = "t";

/// Parametric curve (x(t), y(t)) over t from from to to.
/// Binds t at Expr::Index(0), so inner series count starting at slot 1.
#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    pub x: Expr,
    pub y: Expr,
    pub from: Expr,
    pub to: Expr,
}

/// 2D vector field (x, y) giving direction and speed across the plane for flow integral curves.
#[derive(Clone, Debug, PartialEq)]
pub struct Vectors {
    pub x: Expr,
    pub y: Expr,
    /// The points written after the field, `(y, −sin x), (2.5, 0)`, each of
    /// which a path through the flow starts from.
    pub starts: Vec<(Expr, Expr)>,
}

pub const MOST_STARTS: usize = 16;

/// 3D space curve binding t in slot 0 and x, y, z in slots 1..=3.
/// When flows is true, parts are velocities integrated from starts; otherwise parametric
/// coordinates in t.
#[derive(Clone, Debug, PartialEq)]
pub struct Space {
    pub parts: Vec<Expr>,
    pub flows: bool,
    /// Where a flow starts, each a point of three parts. A path has none.
    pub starts: Vec<Vec<Expr>>,
    pub from: Expr,
    pub to: Expr,
}

/// How long a flow through space runs when its line does not say.
pub const SPACE_FLOW_TIME: f64 = 50.0;

pub const SPACE_NAMES: [&str; 3] = ["x", "y", "z"];

/// 3d: shape reading x, y, z in slots 1..=3 (slot 0 unused).
/// Equations and bare expressions define zero-level surfaces; escape expressions define bounded
/// solids.
#[derive(Clone, Debug, PartialEq)]
pub struct Solid {
    pub statement: Statement,
    /// Half-extent from origin along each axis (3d(5): …, defaulting to SOLID_REACH).
    pub reach: Expr,
}

pub const SOLID_REACH: f64 = 2.0;

pub const SOLID_PREFIX: &str = "3d";

#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    Statement(Statement),
    Path(Path),
    Vectors(Vectors),
    Space(Space),
    Solid(Solid),
    Definition(Definition),
}

/// User definition (a = 3 or r(s) = ...) expanded eagerly at entry: ANS and prior definitions are
/// captured as of definition time, preventing recursion.
#[derive(Clone, Debug, PartialEq)]
pub struct Definition {
    pub name: String,
    pub parameters: Vec<String>,
    /// What the name stands for, with its parameters as the first slots of
    /// [`Expr::Index`] and every series inside it counting after them.
    pub body: Expr,
}

impl Definition {
    pub fn signature(&self) -> String {
        if self.parameters.is_empty() {
            self.name.clone()
        } else {
            format!("{}({})", self.name, self.parameters.join(", "))
        }
    }

    /// What the name stands for with these values for its parameters, put
    /// where `depth` counting names already stand around it.
    pub fn placed(&self, arguments: &[Expr], depth: usize) -> Expr {
        crate::work::grow(|| placed(&self.body, self.parameters.len(), arguments, depth, depth))
    }

    /// Count the result before cloning arguments, stopping just above the
    /// existing expansion limit. Relocating counting slots changes no sizes.
    fn placed_size(&self, arguments: &[Expr]) -> usize {
        fn count(
            expr: &Expr,
            parameters: usize,
            arguments: &[Expr],
            sizes: &mut [Option<usize>],
        ) -> usize {
            crate::work::grow(|| {
                crate::work::checkpoint();
                let cap = derive::LARGEST + 1;
                if let Expr::Index(slot) = expr {
                    if *slot < parameters {
                        return match sizes[*slot] {
                            Some(size) => size,
                            None => {
                                let size = arguments
                                    .get(*slot)
                                    .map_or(1, |argument| count(argument, 0, &[], &mut []));
                                sizes[*slot] = Some(size);
                                size
                            }
                        };
                    }
                }
                let mut total = 1_usize;
                let mut add = |part: &Expr| {
                    if total < cap {
                        total = total
                            .saturating_add(count(part, parameters, arguments, sizes))
                            .min(cap);
                    }
                };
                match expr {
                    Expr::Series { term, from, to, .. } => {
                        add(term);
                        add(from);
                        add(to);
                    }
                    Expr::Negate(inner) | Expr::Factorial(inner) => add(inner),
                    Expr::Binary { left, right, .. } => {
                        add(left);
                        add(right);
                    }
                    Expr::Call { arguments, .. } => {
                        for argument in arguments {
                            add(argument);
                        }
                    }
                    Expr::Flow(flow) => {
                        for part in flow.parts() {
                            add(part);
                        }
                    }
                    Expr::Number(_)
                    | Expr::Decimal { .. }
                    | Expr::Constant(_)
                    | Expr::Variable(_)
                    | Expr::Index(_)
                    | Expr::AngleUnit
                    | Expr::Imaginary => {}
                }
                total
            })
        }
        count(
            &self.body,
            self.parameters.len(),
            arguments,
            &mut vec![None; self.parameters.len()],
        )
    }
}

/// Parsed definition header: defined name, (param, start, end) spans, and the lexeme where its body
/// starts.
struct Head {
    name: String,
    parameters: Vec<(String, usize, usize)>,
    from: usize,
}

/// Instantiates a definition body by substituting arguments and shifting internal binder slots past
/// depth surrounding call-site binders to avoid capture.
fn placed(
    expr: &Expr,
    parameters: usize,
    arguments: &[Expr],
    depth: usize,
    insertion: usize,
) -> Expr {
    crate::work::grow(|| {
        let again = |part: &Expr| Box::new(placed(part, parameters, arguments, depth, insertion));
        let moved = |slot: usize| slot - parameters + depth;
        match expr {
            Expr::Index(slot) if *slot < parameters => arguments
                .get(*slot)
                .map(|argument| {
                    let mut argument = argument.clone();
                    relocate(
                        &mut argument,
                        depth,
                        isize::try_from(insertion - depth).expect("slot offset"),
                    );
                    argument
                })
                .unwrap_or(Expr::Number(f64::NAN)),
            Expr::Index(slot) => Expr::Index(moved(*slot)),
            Expr::Number(_)
            | Expr::Decimal { .. }
            | Expr::Constant(_)
            | Expr::Variable(_)
            | Expr::AngleUnit
            | Expr::Imaginary => expr.clone(),
            Expr::Series {
                kind,
                slot,
                term,
                from,
                to,
            } => Expr::Series {
                kind: *kind,
                slot: moved(*slot),
                term: Box::new(placed(term, parameters, arguments, depth, insertion + 1)),
                from: again(from),
                to: again(to),
            },
            Expr::Negate(inner) => Expr::Negate(again(inner)),
            Expr::Factorial(inner) => Expr::Factorial(again(inner)),
            Expr::Binary { op, left, right } => Expr::Binary {
                op: *op,
                left: again(left),
                right: again(right),
            },
            Expr::Call {
                function,
                arguments: inner,
            } => Expr::Call {
                function: *function,
                arguments: inner
                    .iter()
                    .map(|argument| placed(argument, parameters, arguments, depth, insertion))
                    .collect(),
            },
            Expr::Flow(flow) => {
                let within = |part: &Expr| {
                    placed(part, parameters, arguments, depth, insertion + flow.bound())
                };
                let around = |part: &Expr| placed(part, parameters, arguments, depth, insertion);
                Expr::Flow(Box::new(Flow {
                    motion: flow.motion,
                    slot: moved(flow.slot),
                    names: flow.names.clone(),
                    rates: flow.rates.iter().map(within).collect(),
                    start: flow.start.iter().map(around).collect(),
                    from: around(&flow.from),
                    to: around(&flow.to),
                    of: flow.of.iter().map(within).collect(),
                }))
            }
        }
    })
}

/// Move an argument's own counting slots past the definition's binders at
/// its insertion point. Indices below the invocation depth belong to the
/// caller and must keep referring to its surrounding series.
pub(crate) fn relocate(expr: &mut Expr, depth: usize, shift: isize) {
    crate::work::grow(|| {
        if shift == 0 {
            return;
        }
        match expr {
            Expr::Index(slot) => {
                if *slot >= depth {
                    *slot = slot.checked_add_signed(shift).expect("relocated slot");
                }
            }
            Expr::Series {
                slot,
                term,
                from,
                to,
                ..
            } => {
                if *slot >= depth {
                    *slot = slot.checked_add_signed(shift).expect("relocated slot");
                }
                relocate(term, depth, shift);
                relocate(from, depth, shift);
                relocate(to, depth, shift);
            }
            Expr::Negate(inner) | Expr::Factorial(inner) => relocate(inner, depth, shift),
            Expr::Binary { left, right, .. } => {
                relocate(left, depth, shift);
                relocate(right, depth, shift);
            }
            Expr::Call { arguments, .. } => {
                for argument in arguments {
                    crate::work::checkpoint();
                    relocate(argument, depth, shift);
                }
            }
            Expr::Flow(flow) => {
                if flow.slot >= depth {
                    flow.slot = flow.slot.checked_add_signed(shift).expect("relocated slot");
                }
                for part in flow.parts_mut() {
                    crate::work::checkpoint();
                    relocate(part, depth, shift);
                }
            }
            Expr::Number(_)
            | Expr::Decimal { .. }
            | Expr::Constant(_)
            | Expr::Variable(_)
            | Expr::AngleUnit
            | Expr::Imaginary => {}
        }
    })
}

/// Parse failure with a byte-offset range (start..end) into the input text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub message: crate::locale::Error,
    pub start: usize,
    pub end: usize,
}

impl ParseError {
    fn new(message: impl Into<crate::locale::Error>, start: usize, end: usize) -> Self {
        Self {
            message: message.into(),
            start,
            end: end.max(start),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Number(f64),
    /// Typed decimal literal whose exact value differs from `f64`'s shortest decimal
    /// (e.g. `18446744073709551616`, `9007199254740993`, `1.00000000000000001`, `1e-400`,
    /// `2.2250738585072013830902327173324e-308`).
    ExactDecimal {
        value: f64,
        digits: Box<str>,
        exp10: i32,
    },
    /// Extremely long or extreme-exponent literal truncated to `f64` beyond exact AST budget.
    LossyNumber(f64),
    Name(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    Bang,
    Open,
    Close,
    Comma,
    Equals,
    /// `<`, `<=` or `≤`, which only say where a path's `t` runs between. A
    /// curve is drawn through its ends either way.
    AtMost,
    /// A raised digit, which is the power it stands for: `x²`.
    Superscript(u32),
}

impl Token {
    /// Whether this token can begin a value, which is what decides where two
    /// things written next to each other mean a multiplication.
    const fn starts_a_value(&self) -> bool {
        matches!(
            self,
            Self::Number(_)
                | Self::ExactDecimal { .. }
                | Self::LossyNumber(_)
                | Self::Name(_)
                | Self::Open
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Lexeme {
    token: Token,
    start: usize,
    end: usize,
}

fn constant(name: &str) -> Option<Expr> {
    if let Some(symbol) = Constant::from_name(name) {
        return Some(Expr::Constant(symbol));
    }
    match name {
        "inf" | "infinity" => Some(Expr::Number(f64::INFINITY)),
        _ => None,
    }
}

/// A proven elementary exponential on the unit circle, in either angle mode.
/// Only symbolic `e`, `pi`, and `tau` participate; rounded decimal literals
/// never prove an exact exponential identity.
pub(crate) fn exact_complex_identity(expr: &Expr) -> Option<(f64, f64)> {
    let phase: &Expr = match expr {
        Expr::Binary {
            op: BinaryOp::Power,
            left,
            right,
        } if matches!(&**left, Expr::Constant(Constant::E)) => right,
        Expr::Call {
            function: Function::Exp,
            arguments,
        } if arguments.len() == 1 => &arguments[0],
        _ => return None,
    };

    // Keep this a bounded structural proof, not a second numerical evaluator:
    // one pi (or tau), one i, and small exact rational factors. In particular,
    // adding a small component to the exponential is never part of its proof.
    const MOST_FACTOR: i32 = 16;
    struct Phase {
        numerator: i32,
        denominator: i32,
        pi: bool,
        imaginary: bool,
    }
    impl Phase {
        fn reduced(mut self) -> Option<Self> {
            if self.denominator == 0 {
                return None;
            }
            if self.denominator < 0 {
                self.numerator = -self.numerator;
                self.denominator = -self.denominator;
            }
            let (mut a, mut b) = (self.numerator.abs(), self.denominator);
            while b != 0 {
                (a, b) = (b, a % b);
            }
            self.numerator /= a;
            self.denominator /= a;
            (self.numerator.abs() <= MOST_FACTOR && self.denominator <= MOST_FACTOR).then_some(self)
        }
    }
    fn factors(expr: &Expr, remaining: &mut u8) -> Option<Phase> {
        *remaining = remaining.checked_sub(1)?;
        let scalar = |numerator, pi, imaginary| Phase {
            numerator,
            denominator: 1,
            pi,
            imaginary,
        };
        match expr {
            Expr::Imaginary => Some(scalar(1, false, true)),
            Expr::Constant(Constant::Pi) => Some(scalar(1, true, false)),
            Expr::Constant(Constant::Tau) => Some(scalar(2, true, false)),
            Expr::Number(value)
                if value.abs() <= f64::from(MOST_FACTOR) && value.fract() == 0.0 =>
            {
                Some(scalar(*value as i32, false, false))
            }
            Expr::Negate(inner) => {
                let mut phase = factors(inner, remaining)?;
                phase.numerator = -phase.numerator;
                Some(phase)
            }
            Expr::Binary { op, left, right }
                if matches!(op, BinaryOp::Multiply | BinaryOp::Divide) =>
            {
                let left = factors(left, remaining)?;
                let right = factors(right, remaining)?;
                if *op == BinaryOp::Divide {
                    if right.pi || right.imaginary {
                        return None;
                    }
                    Phase {
                        numerator: left.numerator * right.denominator,
                        denominator: left.denominator * right.numerator,
                        pi: left.pi,
                        imaginary: left.imaginary,
                    }
                    .reduced()
                } else {
                    if (left.pi && right.pi) || (left.imaginary && right.imaginary) {
                        return None;
                    }
                    Phase {
                        numerator: left.numerator * right.numerator,
                        denominator: left.denominator * right.denominator,
                        pi: left.pi || right.pi,
                        imaginary: left.imaginary || right.imaginary,
                    }
                    .reduced()
                }
            }
            _ => None,
        }
    }

    let phase = factors(phase, &mut 24)?;
    let quarters = 2 * phase.numerator;
    if !phase.pi || !phase.imaginary || quarters % phase.denominator != 0 {
        return None;
    }
    let quarters = quarters / phase.denominator;
    if quarters.abs() > MOST_FACTOR {
        return None;
    }
    Some(match quarters.rem_euclid(4) {
        0 => (1.0, 0.0),
        1 => (0.0, 1.0),
        2 => (-1.0, 0.0),
        _ => (0.0, -1.0),
    })
}

/// `z` represents the complex plane `x + iy`. Neither `i` nor `z` is refused as a counting name;
/// inner series shadow them intentionally.
fn value_name(name: &str) -> Option<Expr> {
    match name {
        "x" => Some(Expr::Variable(Var::X)),
        "y" => Some(Expr::Variable(Var::Y)),
        "i" => Some(Expr::Imaginary),
        "z" => Some(Expr::Binary {
            op: BinaryOp::Add,
            left: Box::new(Expr::Variable(Var::X)),
            right: Box::new(Expr::Binary {
                op: BinaryOp::Multiply,
                left: Box::new(Expr::Variable(Var::Y)),
                right: Box::new(Expr::Imaginary),
            }),
        }),
        _ => constant(name),
    }
}

fn is_minus(character: char) -> bool {
    matches!(character, '-' | '\u{2212}' | '\u{2013}')
}

fn scan(input: &str) -> Result<Vec<Lexeme>, ParseError> {
    let mut lexemes = Vec::new();
    let mut characters = input.char_indices().peekable();
    while let Some((offset, character)) = characters.next() {
        crate::work::checkpoint();
        let end = offset + character.len_utf8();
        let single = |token| {
            Ok(Some(Lexeme {
                token,
                start: offset,
                end,
            }))
        };
        let lexeme = match character {
            character if character.is_whitespace() => Ok(None),
            '+' => single(Token::Plus),
            character if is_minus(character) => single(Token::Minus),
            '*' | '\u{00d7}' | '\u{22c5}' | '\u{00b7}' => single(Token::Star),
            '/' | '\u{00f7}' | '\u{2215}' => single(Token::Slash),
            '%' => single(Token::Percent),
            '^' => single(Token::Caret),
            '!' => single(Token::Bang),
            '(' | '[' | '{' => single(Token::Open),
            ')' | ']' | '}' => single(Token::Close),
            ',' | ';' => single(Token::Comma),
            '=' => single(Token::Equals),
            '<' | '\u{2264}' => {
                let end = if character == '<' && input[end..].starts_with('=') {
                    end + 1
                } else {
                    end
                };
                Ok(Some(Lexeme {
                    token: Token::AtMost,
                    start: offset,
                    end,
                }))
            }
            '\u{00b2}' => single(Token::Superscript(2)),
            '\u{00b3}' => single(Token::Superscript(3)),
            '\u{221a}' => single(Token::Name("sqrt".to_owned())),
            '\u{03c0}' => single(Token::Name("pi".to_owned())),
            '\u{03c4}' => single(Token::Name("tau".to_owned())),
            '\u{03c6}' | '\u{03d5}' => single(Token::Name("phi".to_owned())),
            '\u{221e}' => single(Token::Name("inf".to_owned())),
            // Capital sigma and pi are the series' own signs. Read as names
            // they would swallow the digits written straight after them.
            '\u{3a3}' => single(Token::Name("sum".to_owned())),
            '\u{3a0}' => single(Token::Name("prod".to_owned())),
            '\u{222b}' => single(Token::Name("int".to_owned())),
            character if character.is_ascii_digit() || character == '.' => {
                scan_number(input, offset).map(Some)
            }
            character if character.is_alphabetic() => Ok(Some(scan_name(input, offset))),
            character => Err(ParseError::new(
                crate::locale::error(
                    "{character} is not something a calculation can contain",
                    &[("character", &(character).to_string())],
                ),
                offset,
                end,
            )),
        }?;
        if let Some(lexeme) = lexeme {
            while characters
                .peek()
                .is_some_and(|(next, _)| *next < lexeme.end)
            {
                characters.next();
            }
            lexemes.push(lexeme);
        }
    }
    Ok(lexemes)
}

/// Parses a number with optional decimal point and exponent. `e` starts an exponent only when
/// digits follow, so `2e` means `2 * e` rather than an incomplete exponent.
fn scan_number(input: &str, start: usize) -> Result<Lexeme, ParseError> {
    let bytes = input.as_bytes();
    let mut end = start;
    let mut seen_point = false;
    while end < bytes.len() {
        crate::work::checkpoint();
        match bytes[end] {
            b'0'..=b'9' => end += 1,
            b'.' if !seen_point => {
                seen_point = true;
                end += 1;
            }
            _ => break,
        }
    }
    let mut unicode_minus = None;
    if end < bytes.len() && (bytes[end] == b'e' || bytes[end] == b'E') {
        let mut exponent = end + 1;
        let mut sign = None;
        if let Some(character) = input[exponent..].chars().next() {
            if character == '+' || is_minus(character) {
                let after = exponent + character.len_utf8();
                if !character.is_ascii() {
                    sign = Some((exponent, after));
                }
                exponent = after;
            }
        }
        let digits = exponent;
        while exponent < bytes.len() && bytes[exponent].is_ascii_digit() {
            crate::work::checkpoint();
            exponent += 1;
        }
        if exponent > digits {
            end = exponent;
            unicode_minus = sign;
        }
    }
    let text = &input[start..end];
    // Borrow ASCII literals; only a valid Unicode-signed exponent needs a
    // temporary parse view. All spans still refer to the original bytes.
    let normalized = unicode_minus.map(|(sign_start, sign_end)| {
        let mut numeric = String::with_capacity(text.len() - (sign_end - sign_start) + 1);
        numeric.push_str(&input[start..sign_start]);
        numeric.push('-');
        numeric.push_str(&input[sign_end..end]);
        numeric
    });
    let numeric = normalized.as_deref().unwrap_or(text);
    let value = numeric.parse::<f64>().map_err(|_| {
        ParseError::new(
            if text.len() > 4096 {
                crate::locale::error_with_detail(
                    crate::locale::owned("This text is not a number.", &[], None),
                    format!("{text} is not a number", text = text),
                    (text).to_string(),
                )
            } else {
                crate::locale::error("{text} is not a number", &[("text", text)])
            },
            start,
            end,
        )
    })?;
    let token = classify_scanned_number(numeric, value);
    Ok(Lexeme { token, start, end })
}

/// Canonicalize a non-negative ASCII decimal literal (`digits[.frac][e[+-]exp]`)
/// into `(significant_digits_without_leading_or_trailing_zeros, base10_exponent)`.
fn canonical_decimal(text: &str) -> Option<(String, i64)> {
    let (mantissa, exp_part) = match text.find(['e', 'E']) {
        Some(idx) => (&text[..idx], Some(&text[idx + 1..])),
        None => (text, None),
    };
    let explicit_exp = match exp_part {
        Some(s) => s.parse::<i64>().ok()?,
        None => 0_i64,
    };
    let (int_part, frac_part) = match mantissa.find('.') {
        Some(idx) => (&mantissa[..idx], &mantissa[idx + 1..]),
        None => (mantissa, ""),
    };
    let mut digits = String::with_capacity(int_part.len() + frac_part.len());
    digits.push_str(int_part);
    digits.push_str(frac_part);
    let trimmed_start = digits.trim_start_matches('0');
    if trimmed_start.is_empty() {
        return Some(("0".to_owned(), 0));
    }
    let trimmed = trimmed_start.trim_end_matches('0');
    let trailing_zeros = (trimmed_start.len() - trimmed.len()) as i64;
    let frac_len = frac_part.len() as i64;
    let exp10 = explicit_exp
        .checked_sub(frac_len)?
        .checked_add(trailing_zeros)?;
    Some((trimmed.to_owned(), exp10))
}

fn classify_scanned_number(numeric: &str, value: f64) -> Token {
    if !value.is_finite() {
        return Token::Number(value);
    }
    let Some((digits, exp10)) = canonical_decimal(numeric) else {
        return Token::LossyNumber(value);
    };
    let f64_str = format!("{value:e}");
    if canonical_decimal(&f64_str).is_some_and(|(fd, fe)| fd == digits && fe == exp10) {
        return Token::Number(value);
    }
    if digits != "0" && digits.len() <= 200 && (-1000..=1000).contains(&exp10) {
        Token::ExactDecimal {
            value,
            digits: digits.into_boxed_str(),
            exp10: exp10 as i32,
        }
    } else {
        Token::LossyNumber(value)
    }
}

fn scan_name(input: &str, start: usize) -> Lexeme {
    let mut end = start;
    for (offset, character) in input[start..].char_indices() {
        crate::work::checkpoint();
        if character.is_alphanumeric() && !matches!(character, '\u{00b2}' | '\u{00b3}') {
            end = start + offset + character.len_utf8();
        } else {
            break;
        }
    }
    Lexeme {
        token: Token::Name(input[start..end].to_ascii_lowercase()),
        start,
        end,
    }
}

pub const ANSWER_NAME: &str = "ANS";

/// Maximum AST nodes one line may expand into across all definitions and derivatives; caps total
/// memory even when each individual use fits [`derive::LARGEST`].
pub const LINE_EXPANSION: usize = 1_000_000;

/// Previous line's `ANS`: holds the `f64` value and optionally its simplified, angle-frozen
/// closed-form AST so chained identities (e.g. `sqrt(2)` -> `ANS^2 = 2`) stay exact.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub value: f64,
    pub expr: Option<Expr>,
    /// Whether `value` (when `expr` is `None`) is exact rather than a machine-rounded `f64`.
    pub exact: bool,
}

impl Answer {
    pub fn from_value(value: f64) -> Self {
        let exact =
            value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_992.0;
        Self {
            value,
            expr: None,
            exact,
        }
    }

    pub const fn symbolic(value: f64, expr: Option<Expr>, exact: bool) -> Self {
        Self { value, expr, exact }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadFlags {
    pub used_approx_answer: bool,
    /// Whether a typed literal exceeded exact decimal AST bounds and was truncated to `f64`.
    pub used_lossy_literal: bool,
}

struct Reader<'a> {
    lexemes: &'a [Lexeme],
    index: usize,
    length: usize,
    /// How many parts names, letters and derivatives copied into the line so
    /// far, out of [`LINE_EXPANSION`].
    expanded: usize,
    answer: Option<&'a Answer>,
    flags: ReadFlags,
    /// The counting names of the series being read, outermost first, so the
    /// place of one in this list is the slot its [`Expr::Index`] reads.
    bound: Vec<String>,
    definitions: &'a [Definition],
}

impl Reader<'_> {
    fn peek(&self) -> Option<&Token> {
        self.lexemes.get(self.index).map(|lexeme| &lexeme.token)
    }

    fn advance(&mut self) -> Option<&Lexeme> {
        let lexeme = self.lexemes.get(self.index);
        if lexeme.is_some() {
            self.index += 1;
        }
        lexeme
    }

    fn accept(&mut self, token: &Token) -> bool {
        if self.peek() == Some(token) {
            self.index += 1;
            return true;
        }
        false
    }

    /// Where the reader stands, as a span into the typed line. Past the end it
    /// is the empty span after the last character, so a line that stops early
    /// is marked at the place the missing part belongs.
    fn span(&self) -> (usize, usize) {
        self.lexemes.get(self.index).map_or_else(
            || {
                let end = self.lexemes.last().map_or(self.length, |lexeme| lexeme.end);
                (end, end)
            },
            |lexeme| (lexeme.start, lexeme.end),
        )
    }

    fn fail<T>(&self, message: impl Into<crate::locale::Error>) -> Result<T, ParseError> {
        let (start, end) = self.span();
        Err(ParseError::new(message, start, end))
    }

    fn expand(&mut self, parts: usize) -> bool {
        match self.expanded.checked_add(parts) {
            Some(total) if total <= LINE_EXPANSION => {
                self.expanded = total;
                true
            }
            _ => false,
        }
    }

    /// Put a defined name with these values in place, when it fits both
    /// [`derive::LARGEST`] for one use and what is left of the line.
    fn place(
        &mut self,
        definition: &Definition,
        arguments: &[Expr],
        start: usize,
        end: usize,
    ) -> Result<Expr, ParseError> {
        let parts = definition.placed_size(arguments);
        if parts > derive::LARGEST || !self.expand(parts) {
            return Err(ParseError::new(
                grows_too_large(&definition.name),
                start,
                end,
            ));
        }
        Ok(definition.placed(arguments, self.bound.len()))
    }

    fn expression(&mut self) -> Result<Expr, ParseError> {
        crate::work::grow(|| {
            let mut left = self.term()?;
            loop {
                crate::work::checkpoint();
                let op = match self.peek() {
                    Some(Token::Plus) => BinaryOp::Add,
                    Some(Token::Minus) => BinaryOp::Subtract,
                    _ => return Ok(left),
                };
                self.index += 1;
                let right = self.term()?;
                left = Expr::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                };
            }
        })
    }

    /// Multiplication, division, remainder — and two things written next to
    /// each other, which is the same multiplication written the way it is
    /// written on paper.
    fn term(&mut self) -> Result<Expr, ParseError> {
        crate::work::grow(|| {
            let mut left = self.unary()?;
            loop {
                crate::work::checkpoint();
                let (op, implicit) = match self.peek() {
                    Some(Token::Star) => (BinaryOp::Multiply, false),
                    Some(Token::Slash) => (BinaryOp::Divide, false),
                    Some(Token::Percent) => (BinaryOp::Remainder, false),
                    Some(token) if token.starts_a_value() => (BinaryOp::Multiply, true),
                    _ => return Ok(left),
                };
                if !implicit {
                    self.index += 1;
                }
                // A written multiplication takes a power rather than a unary, so
                // `2 -3` stays a subtraction rather than becoming a product with a
                // negative number, which is what the minus sign means there.
                let right = if implicit {
                    self.power()?
                } else {
                    self.unary()?
                };
                left = Expr::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                };
            }
        })
    }

    fn unary(&mut self) -> Result<Expr, ParseError> {
        crate::work::grow(|| {
            if self.accept(&Token::Minus) {
                return Ok(Expr::Negate(Box::new(self.unary()?)));
            }
            if self.accept(&Token::Plus) {
                return self.unary();
            }
            self.power()
        })
    }

    /// Powers group to the right and take a unary on their right-hand side, so
    /// `2^3^2` is two to the ninth and `2^-1` is a half.
    fn power(&mut self) -> Result<Expr, ParseError> {
        crate::work::grow(|| {
            let base = self.postfix()?;
            if self.accept(&Token::Caret) {
                let exponent = self.unary()?;
                return Ok(Expr::Binary {
                    op: BinaryOp::Power,
                    left: Box::new(base),
                    right: Box::new(exponent),
                });
            }
            Ok(base)
        })
    }

    fn postfix(&mut self) -> Result<Expr, ParseError> {
        crate::work::grow(|| {
            let mut value = self.primary()?;
            loop {
                crate::work::checkpoint();
                match self.peek() {
                    Some(Token::Bang) => {
                        self.index += 1;
                        value = Expr::Factorial(Box::new(value));
                    }
                    Some(Token::Superscript(power)) => {
                        let power = f64::from(*power);
                        self.index += 1;
                        value = Expr::Binary {
                            op: BinaryOp::Power,
                            left: Box::new(value),
                            right: Box::new(Expr::Number(power)),
                        };
                    }
                    _ => return Ok(value),
                }
            }
        })
    }

    fn primary(&mut self) -> Result<Expr, ParseError> {
        crate::work::grow(|| {
            let Some(lexeme) = self.advance().cloned() else {
                return self.fail(crate::locale::error(
                    "The calculation stops before it says what to work out",
                    &[],
                ));
            };
            match lexeme.token {
                Token::Number(value) => Ok(Expr::Number(value)),
                Token::ExactDecimal {
                    value,
                    digits,
                    exp10,
                } => Ok(Expr::Decimal {
                    value,
                    digits,
                    exp10,
                }),
                Token::LossyNumber(value) => {
                    self.flags.used_lossy_literal = true;
                    Ok(Expr::Number(value))
                }
                Token::Name(name) => self.name(&name, lexeme.start, lexeme.end),
                Token::Open => {
                    let inner = self.expression()?;
                    if !self.accept(&Token::Close) {
                        return self.fail(crate::locale::error(
                            "A bracket was opened and never closed",
                            &[],
                        ));
                    }
                    Ok(inner)
                }
                Token::Close => {
                    self.index -= 1;
                    self.fail(crate::locale::error(
                        "A bracket was closed that was never opened",
                        &[],
                    ))
                }
                Token::Equals => {
                    self.index -= 1;
                    self.fail(crate::locale::error(
                        "An = needs a calculation on both sides of it",
                        &[],
                    ))
                }
                Token::AtMost => {
                    self.index -= 1;
                    self.fail(crate::locale::error(
                        "< only says where t runs, after a path: (cos t, sin t), 0 <= t <= pi",
                        &[],
                    ))
                }
                Token::Plus
                | Token::Minus
                | Token::Star
                | Token::Slash
                | Token::Percent
                | Token::Caret
                | Token::Bang
                | Token::Comma
                | Token::Superscript(_) => {
                    self.index -= 1;
                    self.fail(crate::locale::error(
                        "Two signs in a row, with nothing between them",
                        &[],
                    ))
                }
            }
        })
    }

    fn name(&mut self, name: &str, start: usize, end: usize) -> Result<Expr, ParseError> {
        crate::work::grow(|| {
            if let Some(slot) = self.local_slot(name) {
                return Ok(Expr::Index(slot));
            }
            if let Some(kind) = Series::from_name(name) {
                return self.series(kind, start, end);
            }
            if name == FLOW_NAME {
                return self.flow(start, end);
            }
            if DERIVATIVE_NAMES.contains(&name) {
                return self.derivative(start, end);
            }
            if let Some(function) = Function::from_name(name) {
                return self.call(function, start, end);
            }
            if name.eq_ignore_ascii_case(ANSWER_NAME) {
                let Some(answer) = self.answer else {
                    return Err(ParseError::new(
                        crate::locale::error(
                            "{ANSWER_NAME} is the answer before this line, and there is not one yet",
                            &[("ANSWER_NAME", ANSWER_NAME)],
                        ),
                        start,
                        end,
                    ));
                };
                if let Some(expr) = &answer.expr {
                    let parts = derive::parts_up_to(expr, LINE_EXPANSION + 1);
                    if self.expand(parts) {
                        return Ok(expr.clone());
                    }
                    // Exceeding the line expansion budget falls back to the scalar value
                    // rather than failing a normal `ANS` repetition.
                    self.flags.used_approx_answer = true;
                } else if !answer.exact {
                    self.flags.used_approx_answer = true;
                }
                return Ok(Expr::Number(answer.value));
            }
            if let Some(value) = value_name(name) {
                return Ok(value);
            }
            let definitions = self.definitions;
            if let Some(definition) = definitions.iter().find(|defined| defined.name == name) {
                return self.defined(definition, start, end);
            }
            if let Some(letters) = written_together(name, &self.bound, self.definitions) {
                return self.written_together(letters, start, end);
            }
            if name == PARAMETER_NAME {
                return Err(ParseError::new(
                    crate::locale::error(
                        "t only means something inside a path, written as a point: (cos t, sin t)",
                        &[],
                    ),
                    start,
                    end,
                ));
            }
            Err(ParseError::new(
                if name.len() > 4096 {
                    crate::locale::error_with_detail(
                        crate::locale::owned(
                            "This calculator does not know the following name.",
                            &[],
                            None,
                        ),
                        format!("{name} is not a name this calculator knows", name = name),
                        (name).to_string(),
                    )
                } else {
                    crate::locale::error(
                        "{name} is not a name this calculator knows",
                        &[("name", name)],
                    )
                },
                start,
                end,
            ))
        })
    }

    fn local_slot(&self, name: &str) -> Option<usize> {
        self.bound.iter().rposition(|bound| bound == name)
    }

    /// Parses `sum(term, n, from, to)`: looks ahead past `term` for the counting name `n` first,
    /// binding it only while parsing `term` (not `from` or `to`).
    fn series(&mut self, kind: Series, start: usize, end: usize) -> Result<Expr, ParseError> {
        crate::work::grow(|| {
            let written = kind.name();
            let shape = || {
                ParseError::new(
                    crate::locale::error(
                        "{written} is written {written}{arguments}",
                        &[("written", written), ("arguments", kind.arguments())],
                    ),
                    start,
                    end,
                )
            };
            // Several names counted together, written as a point, are an
            // iteration of all of them at once.
            if matches!(kind, Series::Iterate | Series::Escape) && self.peek() == Some(&Token::Open)
            {
                self.index += 1;
                let several = self.flowing_names().is_some_and(|(_, lexemes)| lexemes > 1);
                self.index -= 1;
                if several {
                    let motion = if kind == Series::Iterate {
                        Motion::Iterate
                    } else {
                        Motion::Escape
                    };
                    return self.moving(motion, start, end);
                }
            }
            if !self.accept(&Token::Open) {
                return Err(shape());
            }
            let (name, name_start, name_end) = self.counting_name().ok_or_else(shape)?;
            if let Some(message) = refused_counting_name(kind, &name) {
                return Err(ParseError::new(message, name_start, name_end));
            }
            let slot = self.bound.len();
            self.bound.push(name);
            let term = self.expression();
            self.bound.pop();
            let term = term?;
            if !self.accept(&Token::Comma) || self.advance().is_none() {
                return Err(shape());
            }
            if !self.accept(&Token::Comma) {
                return self.fail(crate::locale::error(
                    "{written} needs where to start counting after the counting name",
                    &[("written", written)],
                ));
            }
            let from = self.expression()?;
            if !self.accept(&Token::Comma) {
                return self.fail(crate::locale::error(
                    "{written} needs where to stop counting after where to start",
                    &[("written", written)],
                ));
            }
            let to = self.expression()?;
            if !self.accept(&Token::Close) {
                return self.fail(crate::locale::error(
                    "A bracket was opened and never closed",
                    &[],
                ));
            }
            Ok(Expr::Series {
                kind,
                slot,
                term: Box::new(term),
                from: Box::new(from),
                to: Box::new(to),
            })
        })
    }

    /// Parses `flow(rate, vars, start, time[, output])`; looks ahead past `rate` for `vars` first,
    /// requiring `rate` and `start` tuple arity to match `vars`.
    fn flow(&mut self, start: usize, end: usize) -> Result<Expr, ParseError> {
        self.moving(Motion::Flow, start, end)
    }

    /// Parses `flow` or multi-variable `iterate((next...), (vars...), (start...), count)`, using
    /// lookahead to bind `vars` before parsing `rates`.
    fn moving(&mut self, motion: Motion, start: usize, end: usize) -> Result<Expr, ParseError> {
        crate::work::grow(|| {
            let shape = || {
                ParseError::new(
                    match motion {
                        Motion::Flow => crate::locale::error(
                            "flow is written flow(rate, (p, q), start, time): how fast each name changes, the names, where they start and for how long",
                            &[],
                        ),
                        Motion::Iterate | Motion::Escape => crate::locale::error(
                            "{written} of several names is written {written}((next a, next b), (a, b), start, times): what each name becomes in one step, the names, where they start and how many steps",
                            &[(
                                "written",
                                if motion == Motion::Iterate { "iterate" } else { "escape" },
                            )],
                        ),
                    },
                    start,
                    end,
                )
            };
            if !self.accept(&Token::Open) {
                return Err(shape());
            }
            let (names, skipped) = self.flowing_names().ok_or_else(shape)?;
            if names.len() > MOST_FLOWING {
                let (_, first, _) = &names[0];
                let (_, _, last) = names.last().expect("more than eight");
                return Err(ParseError::new(
                    crate::locale::error("A flow moves at most eight names together", &[]),
                    *first,
                    *last,
                ));
            }
            for (index, (name, name_start, name_end)) in names.iter().enumerate() {
                if let Some(message) = refused_name(name, "name what flows something such as p") {
                    return Err(ParseError::new(message, *name_start, *name_end));
                }
                if name == PARAMETER_NAME {
                    return Err(ParseError::new(
                        crate::locale::error(
                            "t is the time a flow has run for, so name what flows something such as p",
                            &[],
                        ),
                        *name_start,
                        *name_end,
                    ));
                }
                if names[..index].iter().any(|(earlier, _, _)| earlier == name) {
                    return Err(ParseError::new(
                        crate::locale::error(
                            "{name} is named twice in the same flow",
                            &[("name", name)],
                        ),
                        *name_start,
                        *name_end,
                    ));
                }
            }
            let names: Vec<String> = names.into_iter().map(|(name, _, _)| name).collect();
            let count = names.len();
            let slot = self.bound.len();
            self.bound.push(PARAMETER_NAME.to_owned());
            self.bound.extend(names.iter().cloned());
            let rates = self.parts_of(
                count,
                "The rate of a flow has a part for each of its names, written as a point: (q, -p)",
            );
            self.bound.truncate(slot);
            let rates = rates?;
            if !self.accept(&Token::Comma) {
                return Err(shape());
            }
            self.index += skipped;
            if !self.accept(&Token::Comma) {
                return self.fail(crate::locale::error(
                    "A flow needs where its names start after them",
                    &[],
                ));
            }
            let starts = self.parts_of(
                count,
                "Where a flow starts has a part for each of its names, written as a point: (1, 0)",
            )?;
            if !self.accept(&Token::Comma) {
                return self.fail(crate::locale::error(
                    "A flow needs how long it runs for after where it starts",
                    &[],
                ));
            }
            let to = self.expression()?;
            let of = if self.accept(&Token::Comma) {
                self.bound.push(PARAMETER_NAME.to_owned());
                self.bound.extend(names.iter().cloned());
                let pair = self.peek() == Some(&Token::Open) && {
                    self.index += 1;
                    let two = self.arguments_ahead() == 2;
                    self.index -= 1;
                    two
                };
                let of = if pair {
                    self.parts_of(
                        2,
                        "What a flow answers is one value, or two written as a point: (p, q)",
                    )
                } else {
                    self.expression().map(|of| vec![of])
                };
                self.bound.truncate(slot);
                of?
            } else {
                (0..count.min(2))
                    .map(|name| Expr::Index(slot + 1 + name))
                    .collect()
            };
            if !self.accept(&Token::Close) {
                return self.fail(crate::locale::error(
                    "A bracket was opened and never closed",
                    &[],
                ));
            }
            Ok(Expr::Flow(Box::new(Flow {
                motion,
                slot,
                names,
                rates,
                start: starts,
                from: Expr::Number(0.0),
                to,
                of,
            })))
        })
    }

    /// The names a flow moves, written after the first comma at this
    /// bracket's own depth: one name, or a point of them, `(p, q)`. Answers
    /// them with where each was written, and how many lexemes they take.
    fn flowing_names(&self) -> Option<(Vec<Spanned>, usize)> {
        let mut depth = 0_usize;
        let mut comma = None;
        for (offset, lexeme) in self.lexemes[self.index..].iter().enumerate() {
            crate::work::checkpoint();
            match lexeme.token {
                Token::Open => depth += 1,
                Token::Close => depth = depth.checked_sub(1)?,
                Token::Comma if depth == 0 => {
                    comma = Some(self.index + offset + 1);
                    break;
                }
                _ => {}
            }
        }
        let first = comma?;
        let name = |lexeme: &Lexeme| match &lexeme.token {
            Token::Name(name) => Some((name.clone(), lexeme.start, lexeme.end)),
            _ => None,
        };
        let lexeme = self.lexemes.get(first)?;
        if let Some(single) = name(lexeme) {
            return Some((vec![single], 1));
        }
        if lexeme.token != Token::Open {
            return None;
        }
        let mut names = Vec::new();
        let mut at = first + 1;
        loop {
            crate::work::checkpoint();
            names.push(name(self.lexemes.get(at)?)?);
            match self.lexemes.get(at + 1)?.token {
                Token::Comma => at += 2,
                Token::Close => return Some((names, at + 2 - first)),
                _ => return None,
            }
        }
    }

    /// One value when `count` is one, or a point of `count` parts.
    fn parts_of(&mut self, count: usize, shape: &'static str) -> Result<Vec<Expr>, ParseError> {
        crate::work::grow(|| {
            if count == 1 {
                return Ok(vec![self.expression()?]);
            }
            let (start, _) = self.span();
            if !self.accept(&Token::Open) {
                return self.fail(crate::locale::error(shape, &[]));
            }
            let mut parts = Vec::with_capacity(count);
            for index in 0..count {
                if index > 0 && !self.accept(&Token::Comma) {
                    let (_, end) = self.span();
                    return Err(ParseError::new(
                        crate::locale::error(shape, &[]),
                        start,
                        end,
                    ));
                }
                parts.push(self.expression()?);
            }
            if !self.accept(&Token::Close) {
                let (_, end) = self.span();
                return Err(ParseError::new(
                    crate::locale::error(shape, &[]),
                    start,
                    end,
                ));
            }
            Ok(parts)
        })
    }

    /// Parses `diff(term, var)` or `diff(term, var, at)` and differentiates symbolically during
    /// parsing so downstream AST stages never handle a derivative node.
    fn derivative(&mut self, start: usize, end: usize) -> Result<Expr, ParseError> {
        crate::work::grow(|| {
            let shape = || {
                ParseError::new(
                "diff is written diff(term, x), or diff(term, u, at) for its slope at one place",
                start,
                end,
            )
            };
            if !self.accept(&Token::Open) {
                return Err(shape());
            }
            let (name, name_start, name_end) = self.counting_name().ok_or_else(shape)?;
            let at_a_point = match self.arguments_ahead() {
                2 => false,
                3 => true,
                _ => return Err(shape()),
            };
            // At a point, a name that is not drawn along an axis is the
            // derivative's own, whatever it means around it.
            let own = at_a_point && !matches!(name.as_str(), "x" | "y");
            let by = if own {
                if let Some(message) = refused_name(&name, "differentiate by a name such as u") {
                    return Err(ParseError::new(message, name_start, name_end));
                }
                self.bound.push(name.clone());
                By::Index(self.bound.len() - 1)
            } else if let Some(slot) = self.local_slot(&name) {
                By::Index(slot)
            } else {
                match name.as_str() {
                    "x" => By::Axis(Var::X),
                    "y" => By::Axis(Var::Y),
                    _ => {
                        return Err(ParseError::new(
                            if name.len() > 4096 {
                                crate::locale::error_with_detail(crate::locale::owned("This name cannot be differentiated here. Use x or y, or specify a point with diff(term, name, at).", &[], None), format!("{name} means nothing here to differentiate by: name x or y, or say where with diff(term, {name}, at)", name = name), (name).to_string())
                            } else {
                                crate::locale::error("{name} means nothing here to differentiate by: name x or y, or say where with diff(term, {name}, at)", &[("name", &(name).to_string())])
                            },
                            name_start,
                            name_end,
                        ))
                    }
                }
            };
            let term = self.expression();
            if own {
                self.bound.pop();
            }
            let term = term?;
            if !self.accept(&Token::Comma) || self.advance().is_none() {
                return Err(shape());
            }
            let at = if at_a_point {
                if !self.accept(&Token::Comma) {
                    return Err(shape());
                }
                Some(self.expression()?)
            } else {
                None
            };
            if !self.accept(&Token::Close) {
                return self.fail(crate::locale::error(
                    "A bracket was opened and never closed",
                    &[],
                ));
            }
            let slope = derive::derivative(&term, by)
                .map_err(|message| ParseError::new(message, start, end))?;
            let too_large = || {
                ParseError::new(
                    crate::locale::error("This derivative grows too large to work out", &[]),
                    start,
                    end,
                )
            };
            match at {
                Some(at) => {
                    let mut left = LINE_EXPANSION - self.expanded;
                    let slope = derive::substitute_within(
                        &slope,
                        by,
                        &at,
                        derive::Substitution {
                            source_depth: self.bound.len(),
                            destination_depth: self.bound.len(),
                            eliminated: own.then_some(self.bound.len()),
                        },
                        &mut left,
                    )
                    .ok_or_else(too_large)?;
                    self.expanded = LINE_EXPANSION - left;
                    Ok(slope)
                }
                None if self.expand(derive::parts_up_to(&slope, derive::LARGEST + 1)) => Ok(slope),
                None => Err(too_large()),
            }
        })
    }

    fn arguments_ahead(&self) -> usize {
        let mut depth = 0_usize;
        let mut count = 1;
        for lexeme in &self.lexemes[self.index..] {
            crate::work::checkpoint();
            match lexeme.token {
                Token::Open => depth += 1,
                Token::Close if depth == 0 => return count,
                Token::Close => depth -= 1,
                Token::Comma if depth == 0 => count += 1,
                _ => {}
            }
        }
        count
    }

    fn counting_name(&self) -> Option<(String, usize, usize)> {
        let mut depth = 0_usize;
        for (offset, lexeme) in self.lexemes[self.index..].iter().enumerate() {
            crate::work::checkpoint();
            match lexeme.token {
                Token::Open => depth += 1,
                Token::Close => depth = depth.checked_sub(1)?,
                Token::Comma if depth == 0 => {
                    let after = self.lexemes.get(self.index + offset + 1)?;
                    let Token::Name(name) = &after.token else {
                        return None;
                    };
                    return Some((name.clone(), after.start, after.end));
                }
                _ => {}
            }
        }
        None
    }

    /// A name an earlier line defined, with the values it takes: bracketed,
    /// or the one value written straight after it, as a function is.
    fn defined(
        &mut self,
        definition: &Definition,
        start: usize,
        end: usize,
    ) -> Result<Expr, ParseError> {
        crate::work::grow(|| {
            let wanted = definition.parameters.len();
            let mut arguments = Vec::new();
            if wanted > 0 {
                if self.accept(&Token::Open) {
                    loop {
                        crate::work::checkpoint();
                        arguments.push(self.expression()?);
                        if self.accept(&Token::Comma) {
                            continue;
                        }
                        if self.accept(&Token::Close) {
                            break;
                        }
                        return self.fail(crate::locale::error(
                            "A bracket was opened and never closed",
                            &[],
                        ));
                    }
                } else if self.peek().is_some_and(Token::starts_a_value)
                    || self.peek() == Some(&Token::Minus)
                {
                    arguments.push(self.unary()?);
                }
            }
            if arguments.len() != wanted {
                return Err(ParseError::new(
                    {
                        let signature = definition.signature();
                        if signature.len() > 4096 {
                            let english = if wanted == 1 {
                                format!("{signature} takes 1 value, not {}", arguments.len())
                            } else {
                                format!(
                                    "{signature} takes {wanted} values, not {}",
                                    arguments.len()
                                )
                            };
                            crate::locale::error_with_detail(
                                crate::locale::owned(
                                    "definition.values_required",
                                    &[("given", &arguments.len().to_string())],
                                    Some(wanted as u64),
                                ),
                                english,
                                signature,
                            )
                        } else {
                            crate::locale::error_plural(
                                "{name} takes values",
                                wanted as u64,
                                &[
                                    ("name", &definition.signature()),
                                    ("given", &arguments.len().to_string()),
                                ],
                            )
                        }
                    },
                    start,
                    end,
                ));
            }
            self.place(definition, &arguments, start, end)
        })
    }

    /// A name written together from known one-letter names, as their
    /// product, each defined letter paid for as [`Reader::place`] pays.
    fn written_together(
        &mut self,
        letters: Vec<Letter<'_>>,
        start: usize,
        end: usize,
    ) -> Result<Expr, ParseError> {
        let mut product: Option<Expr> = None;
        for letter in letters {
            crate::work::checkpoint();
            let single = match letter {
                Letter::Slot(slot) => Expr::Index(slot),
                Letter::Value(character) => {
                    value_name(character.encode_utf8(&mut [0_u8; 4])).expect("a known value")
                }
                Letter::Defined(definition) => self.place(definition, &[], start, end)?,
            };
            product = Some(match product {
                None => single,
                Some(left) => Expr::Binary {
                    op: BinaryOp::Multiply,
                    left: Box::new(left),
                    right: Box::new(single),
                },
            });
        }
        Ok(product.expect("a name of two letters or more"))
    }

    /// Whether a name already means something where the line starts: then a
    /// line beginning with it is a calculation, never a definition of it.
    fn means_something(&self, name: &str) -> bool {
        Series::from_name(name).is_some()
            || name == FLOW_NAME
            || DERIVATIVE_NAMES.contains(&name)
            || Function::from_name(name).is_some()
            || name.eq_ignore_ascii_case(ANSWER_NAME)
            || value_name(name).is_some()
            || name == PARAMETER_NAME
            || written_together(name, &self.bound, self.definitions).is_some()
    }

    /// `a = …` or `f(x, y) = …` at the start of a line whose name means
    /// nothing yet, or something an earlier line defined.
    fn definition_head(&self) -> Option<Head> {
        let Some(Token::Name(name)) = self.lexemes.first().map(|lexeme| &lexeme.token) else {
            return None;
        };
        let redefined = self.definitions.iter().any(|defined| defined.name == *name);
        if !redefined && self.means_something(name) {
            return None;
        }
        let token = |index: usize| self.lexemes.get(index).map(|lexeme| &lexeme.token);
        if token(1) == Some(&Token::Equals) {
            return Some(Head {
                name: name.clone(),
                parameters: Vec::new(),
                from: 2,
            });
        }
        if token(1) != Some(&Token::Open) {
            return None;
        }
        let mut parameters = Vec::new();
        let mut index = 2;
        loop {
            crate::work::checkpoint();
            let lexeme = self.lexemes.get(index)?;
            let Token::Name(parameter) = &lexeme.token else {
                return None;
            };
            parameters.push((parameter.clone(), lexeme.start, lexeme.end));
            match token(index + 1)? {
                Token::Comma => index += 2,
                Token::Close if token(index + 2) == Some(&Token::Equals) => {
                    return Some(Head {
                        name: name.clone(),
                        parameters,
                        from: index + 3,
                    });
                }
                _ => return None,
            }
        }
    }

    fn definition(&mut self, head: Head) -> Result<Definition, ParseError> {
        crate::work::grow(|| {
            let Head {
                name,
                parameters,
                from,
            } = head;
            for (index, (parameter, start, end)) in parameters.iter().enumerate() {
                crate::work::checkpoint();
                let named_twice = parameters[..index]
                    .iter()
                    .any(|(earlier, _, _)| earlier == parameter);
                let refused = if named_twice {
                    Some(if parameter.len() > 4096 {
                        crate::locale::error_with_detail(
                            crate::locale::owned("A parameter is named twice.", &[], None),
                            format!("{parameter} is named twice", parameter = parameter),
                            (parameter).to_string(),
                        )
                    } else {
                        crate::locale::error(
                            "{parameter} is named twice",
                            &[("parameter", &(parameter).to_string())],
                        )
                    })
                } else if matches!(parameter.as_str(), "x" | "y") {
                    // The plotted names are what a function's values are most
                    // often called, and inside the definition they mean them.
                    None
                } else {
                    refused_name(parameter, "call the value something else such as u")
                };
                if let Some(message) = refused {
                    return Err(ParseError::new(message, *start, *end));
                }
            }
            self.index = from;
            let parameters: Vec<String> = parameters
                .into_iter()
                .map(|(parameter, _, _)| parameter)
                .collect();
            self.bound.extend(parameters.iter().cloned());
            let body = self.expression();
            self.bound.clear();
            let body = body?;
            if self.peek() == Some(&Token::Equals) {
                return self.fail(if name.len() > 4096 {
                    crate::locale::error_with_detail(
                        crate::locale::owned(
                            "A definition needs one meaning after one =.",
                            &[],
                            None,
                        ),
                        format!("{name} is given one meaning, after one =", name = name),
                        (name).to_string(),
                    )
                } else {
                    crate::locale::error(
                        "{name} is given one meaning, after one =",
                        &[("name", &(name).to_string())],
                    )
                });
            }
            if self.index < self.lexemes.len() {
                return self.fail(crate::locale::error(
                    "This part does not belong to the definition before it",
                    &[],
                ));
            }
            Ok(Definition {
                name,
                parameters,
                body,
            })
        })
    }

    fn starts(&mut self) -> Result<Vec<(Expr, Expr)>, ParseError> {
        crate::work::grow(|| {
            let written =
            "After a field of arrows come the points its paths start from: (y, -sin x), (2.5, 0)";
            let mut starts = Vec::new();
            while self.peek().is_some() {
                crate::work::checkpoint();
                if !self.accept(&Token::Comma) || !self.accept(&Token::Open) {
                    return self.fail(crate::locale::error(written, &[]));
                }
                let from = self.span().0;
                let across = self.expression()?;
                if !self.accept(&Token::Comma) {
                    return self.fail(crate::locale::error(written, &[]));
                }
                let up = self.expression()?;
                if !self.accept(&Token::Close) {
                    return self.fail(crate::locale::error(written, &[]));
                }
                let fixed =
                    |part: &Expr| part.variables().is_empty() && !part.has_free_counting_index();
                if !fixed(&across) || !fixed(&up) {
                    let end = self
                        .lexemes
                        .get(self.index.saturating_sub(1))
                        .map_or(from, |lexeme| lexeme.end);
                    return Err(ParseError::new(
                        crate::locale::error(
                            "A path starts at one place, so its starting point is two numbers",
                            &[],
                        ),
                        from.saturating_sub(1),
                        end,
                    ));
                }
                starts.push((across, up));
                if starts.len() > MOST_STARTS {
                    return self.fail(crate::locale::error(
                        "A field of arrows has at most {MOST_STARTS} paths started through it",
                        &[("MOST_STARTS", &(MOST_STARTS).to_string())],
                    ));
                }
            }
            Ok(starts)
        })
    }

    fn call(&mut self, function: Function, start: usize, end: usize) -> Result<Expr, ParseError> {
        crate::work::grow(|| {
            let (fewest, most) = function.arity();
            let arguments = if self.accept(&Token::Open) {
                let mut arguments = Vec::new();
                if !self.accept(&Token::Close) {
                    loop {
                        crate::work::checkpoint();
                        arguments.push(self.expression()?);
                        if self.accept(&Token::Comma) {
                            continue;
                        }
                        if self.accept(&Token::Close) {
                            break;
                        }
                        return self.fail(crate::locale::error(
                            "A bracket was opened and never closed",
                            &[],
                        ));
                    }
                }
                arguments
            } else {
                // `sin x`, `√9`: the function takes what stands directly after it,
                // which is why `sin x + 1` adds one to the sine rather than taking
                // the sine of `x + 1`.
                if !self.peek().is_some_and(Token::starts_a_value)
                    && self.peek() != Some(&Token::Minus)
                {
                    return Err(ParseError::new(
                        crate::locale::error(
                            "{name} has nothing to work on",
                            &[("name", function.name())],
                        ),
                        start,
                        end,
                    ));
                }
                vec![self.unary()?]
            };
            if arguments.len() < fewest || arguments.len() > most {
                return Err(ParseError::new(
                    arity_message(function, fewest, most, arguments.len()),
                    start,
                    end,
                ));
            }
            Ok(Expr::Call {
                function,
                arguments,
            })
        })
    }
}

/// Splits a name into known 1-letter symbols for implicit multiplication (`xy` -> `x * y`); longer
/// unknown names are excluded so typos fail instead of plotting, without copying ASTs.
fn written_together<'a>(
    name: &str,
    bound: &[String],
    definitions: &'a [Definition],
) -> Option<Vec<Letter<'a>>> {
    if name.chars().count() < 2 {
        return None;
    }
    name.chars()
        .map(|character| {
            crate::work::checkpoint();
            let mut letter = [0_u8; 4];
            let letter: &str = character.encode_utf8(&mut letter);
            if let Some(slot) = bound.iter().rposition(|bound| bound == letter) {
                return Some(Letter::Slot(slot));
            }
            if value_name(letter).is_some() {
                return Some(Letter::Value(character));
            }
            definitions
                .iter()
                .find(|defined| defined.name == letter && defined.parameters.is_empty())
                .map(Letter::Defined)
        })
        .collect()
}

enum Letter<'a> {
    Slot(usize),
    Value(char),
    Defined(&'a Definition),
}

fn grows_too_large(name: &str) -> crate::locale::Error {
    if name.len() > 4096 {
        crate::locale::error_with_detail(
            crate::locale::owned(
                "This definition grows too large to work out here.",
                &[],
                None,
            ),
            format!("{name} grows too large to work out here"),
            name.to_string(),
        )
    } else {
        crate::locale::error("{name} grows too large to work out here", &[("name", name)])
    }
}

fn refused_counting_name(kind: Series, name: &str) -> Option<crate::locale::Error> {
    let instead = match kind {
        Series::Integral => "integrate over a name such as u",
        Series::Iterate | Series::Escape | Series::Orbit => {
            "call the value so far something such as w"
        }
        Series::Sum | Series::Product | Series::Family => "count with a name such as n or k",
    };
    refused_name(name, instead)
}
fn refused_name(name: &str, instead: &str) -> Option<crate::locale::Error> {
    let axis = matches!(name, "x" | "y");
    let taken = Function::from_name(name).is_some()
        || Series::from_name(name).is_some()
        || name == FLOW_NAME
        || DERIVATIVE_NAMES.contains(&name)
        || constant(name).is_some()
        || name.eq_ignore_ascii_case(ANSWER_NAME);
    if !axis && !taken {
        return None;
    }
    let key = match instead {
        "integrate over a name such as u" => {
            if axis {
                "{name} is drawn along an axis, so integrate over a name such as u"
            } else {
                "{name} already means something, so integrate over a name such as u"
            }
        }
        "call the value so far something such as w" => {
            if axis {
                "{name} is drawn along an axis, so call the value so far something such as w"
            } else {
                "{name} already means something, so call the value so far something such as w"
            }
        }
        "count with a name such as n or k" => {
            if axis {
                "{name} is drawn along an axis, so count with a name such as n or k"
            } else {
                "{name} already means something, so count with a name such as n or k"
            }
        }
        "differentiate by a name such as u" => {
            if axis {
                "{name} is drawn along an axis, so differentiate by a name such as u"
            } else {
                "{name} already means something, so differentiate by a name such as u"
            }
        }
        "call the value something else such as u" => {
            if axis {
                "{name} is drawn along an axis, so call the value something else such as u"
            } else {
                "{name} already means something, so call the value something else such as u"
            }
        }
        "name what flows something such as p" => {
            if axis {
                "{name} is drawn along an axis, so name what flows something such as p"
            } else {
                "{name} already means something, so name what flows something such as p"
            }
        }
        _ => unreachable!("owned name refusal context"),
    };
    Some(crate::locale::error(key, &[("name", name)]))
}

fn arity_message(
    function: Function,
    fewest: usize,
    most: usize,
    given: usize,
) -> crate::locale::Error {
    if fewest == most {
        return crate::locale::error_plural(
            "{name} takes values",
            fewest as u64,
            &[("name", function.name()), ("given", &given.to_string())],
        );
    }
    crate::locale::error(
        "{name} takes {fewest} to {most} values, not {given}",
        &[
            ("name", function.name()),
            ("fewest", &fewest.to_string()),
            ("most", &most.to_string()),
            ("given", &given.to_string()),
        ],
    )
}

#[cfg(test)]
pub fn parse(input: &str, answer: Option<f64>) -> Result<Statement, ParseError> {
    match read_line(input, answer, &[])? {
        Line::Statement(statement) => Ok(statement),
        Line::Path(_)
        | Line::Vectors(_)
        | Line::Space(_)
        | Line::Solid(_)
        | Line::Definition(_) => Err(ParseError::new(
            crate::locale::error("This is not a calculation", &[]),
            0,
            input.len(),
        )),
    }
}

#[cfg(test)]
pub fn read_line(
    input: &str,
    answer: Option<f64>,
    definitions: &[Definition],
) -> Result<Line, ParseError> {
    let answer = answer.map(Answer::from_value);
    read_line_with_answer(input, answer.as_ref(), definitions)
}

#[cfg(test)]
pub fn read_line_with_answer(
    input: &str,
    answer: Option<&Answer>,
    definitions: &[Definition],
) -> Result<Line, ParseError> {
    read_line_with_answer_info(input, answer, definitions).map(|(line, _)| line)
}

pub fn read_line_with_answer_info(
    input: &str,
    answer: Option<&Answer>,
    definitions: &[Definition],
) -> Result<(Line, ReadFlags), ParseError> {
    let (mut line, flags) = read_unclassified(input, answer, definitions)?;
    match &mut line {
        Line::Statement(statement) => {
            classify_powers(&mut statement.left);
            if let Some(right) = &mut statement.right {
                classify_powers(right);
            }
        }
        Line::Definition(definition) => classify_powers(&mut definition.body),
        Line::Path(path) => {
            for expr in [&mut path.x, &mut path.y, &mut path.from, &mut path.to] {
                classify_powers(expr);
            }
        }
        Line::Vectors(vectors) => {
            classify_powers(&mut vectors.x);
            classify_powers(&mut vectors.y);
            for (x, y) in &mut vectors.starts {
                crate::work::checkpoint();
                classify_powers(x);
                classify_powers(y);
            }
        }
        Line::Solid(solid) => {
            classify_powers(&mut solid.statement.left);
            if let Some(right) = &mut solid.statement.right {
                classify_powers(right);
            }
            classify_powers(&mut solid.reach);
        }
        Line::Space(space) => {
            for expr in space
                .parts
                .iter_mut()
                .chain(space.starts.iter_mut().flatten())
                .chain([&mut space.from, &mut space.to])
            {
                crate::work::checkpoint();
                classify_powers(expr);
            }
        }
    }
    Ok((line, flags))
}

/// Carry exact odd-root parity into every evaluator once, after expansion.
pub(crate) fn classify_powers(expr: &mut Expr) {
    crate::work::grow(|| match expr {
        Expr::Binary { op, left, right } => {
            classify_powers(left);
            classify_powers(right);
            if matches!(op, BinaryOp::Power | BinaryOp::OddRootPower { .. }) {
                *op = crate::exact::odd_root_parity(right)
                    .map_or(BinaryOp::Power, |odd_numerator| BinaryOp::OddRootPower {
                        odd_numerator,
                    });
            }
        }
        Expr::Negate(inner) | Expr::Factorial(inner) => classify_powers(inner),
        Expr::Call { arguments, .. } => {
            for argument in arguments {
                classify_powers(argument);
            }
        }
        Expr::Series { term, from, to, .. } => {
            classify_powers(term);
            classify_powers(from);
            classify_powers(to);
        }
        Expr::Flow(flow) => {
            for part in flow.parts_mut() {
                classify_powers(part);
            }
        }
        _ => {}
    });
}

/// Where what follows `3d:` or `3d(reach):` starts, and the reach, when a
/// line is written as a shape in space.
fn solid_head(input: &str) -> Option<(usize, Option<(usize, usize)>)> {
    let rest = input.trim_start().strip_prefix(SOLID_PREFIX)?;
    let at = input.len() - rest.len();
    if rest.starts_with(':') {
        return Some((at + 1, None));
    }
    let inside = rest.strip_prefix('(')?;
    let close = inside.find(')')?;
    inside[close + 1..]
        .starts_with(':')
        .then_some((at + 1 + close + 2, Some((at + 1, at + 1 + close))))
}

/// A shape in space: what follows its prefix read with `x`, `y` and `z`
/// as the three coordinates of space.
fn read_solid(
    input: &str,
    (body, reach): (usize, Option<(usize, usize)>),
    answer: Option<&Answer>,
    definitions: &[Definition],
) -> Result<(Line, ReadFlags), ParseError> {
    let lexed = |from: usize, to: usize| -> Result<Vec<Lexeme>, ParseError> {
        let shift = |mut error: ParseError| {
            error.start += from;
            error.end += from;
            error
        };
        let mut lexemes = scan(&input[from..to]).map_err(shift)?;
        for lexeme in &mut lexemes {
            lexeme.start += from;
            lexeme.end += from;
        }
        Ok(lexemes)
    };
    // The reach and the shape are one line, and share its allowance.
    let mut expanded = 0;
    let mut flags = ReadFlags::default();
    let reach = match reach {
        None => Expr::Number(SOLID_REACH),
        Some((from, to)) => {
            let lexemes = lexed(from, to)?;
            let mut reader = Reader {
                lexemes: &lexemes,
                index: 0,
                length: to,
                expanded: 0,
                answer,
                flags: ReadFlags::default(),
                bound: Vec::new(),
                definitions,
            };
            let reach = reader.expression()?;
            expanded = reader.expanded;
            flags.used_approx_answer |= reader.flags.used_approx_answer;
            flags.used_lossy_literal |= reader.flags.used_lossy_literal;
            if reader.index < lexemes.len() {
                return reader.fail(crate::locale::error(
                    "How far a shape in space reaches is one number: 3d(5): x^2 + y^2 + z^2 = 9",
                    &[],
                ));
            }
            reach
        }
    };
    let lexemes = lexed(body, input.len())?;
    if lexemes.is_empty() {
        return Err(ParseError::new(
            crate::locale::error(
                "A shape in space is written after 3d: as an equation in x, y and z: 3d: x^2 + y^2 + z^2 = 4",
                &[],
            ),
            body,
            input.len(),
        ));
    }
    let mut reader = Reader {
        lexemes: &lexemes,
        index: 0,
        length: input.len(),
        expanded,
        answer,
        flags,
        bound: std::iter::once(PARAMETER_NAME)
            .chain(SPACE_NAMES)
            .map(str::to_owned)
            .collect(),
        definitions,
    };
    let left = reader.expression()?;
    let right = if reader.accept(&Token::Equals) {
        Some(reader.expression()?)
    } else {
        None
    };
    if reader.index < lexemes.len() {
        return reader.fail(crate::locale::error(
            "This part does not belong to the shape before it",
            &[],
        ));
    }
    let statement = Statement { left, right };
    // The slot before x is no name of space; a shape that reads it read `t`.
    if statement.left.reads_slot(0)
        || statement
            .right
            .as_ref()
            .is_some_and(|right| right.reads_slot(0))
    {
        return Err(ParseError::new(
            crate::locale::error(
                "A shape in space is drawn over x, y and z, and has no t",
                &[],
            ),
            body,
            input.len(),
        ));
    }
    Ok((Line::Solid(Solid { statement, reach }), reader.flags))
}

fn read_unclassified(
    input: &str,
    answer: Option<&Answer>,
    definitions: &[Definition],
) -> Result<(Line, ReadFlags), ParseError> {
    if let Some(head) = solid_head(input) {
        return read_solid(input, head, answer, definitions);
    }
    let lexemes = scan(input)?;
    if lexemes.is_empty() {
        return Err(ParseError::new(
            crate::locale::error("There is nothing here to work out", &[]),
            0,
            input.len(),
        ));
    }
    let mut reader = Reader {
        lexemes: &lexemes,
        index: 0,
        length: input.len(),
        expanded: 0,
        answer,
        flags: ReadFlags::default(),
        bound: Vec::new(),
        definitions,
    };
    if let Some(head) = reader.definition_head() {
        return reader
            .definition(head)
            .map(|def| (Line::Definition(def), reader.flags));
    }
    if is_a_point(&lexemes) {
        return reader.point().map(|line| (line, reader.flags));
    }
    let left = reader.expression()?;
    let right = if reader.accept(&Token::Equals) {
        let right = reader.expression()?;
        if reader.peek() == Some(&Token::Equals) {
            return reader.fail(crate::locale::error(
                "One = is all a calculation can have",
                &[],
            ));
        }
        Some(right)
    } else {
        None
    };
    if reader.index < lexemes.len() {
        return reader.fail(crate::locale::error(
            "This part does not belong to the calculation before it",
            &[],
        ));
    }
    Ok((Line::Statement(Statement { left, right }), reader.flags))
}

/// Whether a line is written as a point: it opens a bracket that holds a comma
/// of its own, and nothing but the range of `t` follows where it closes.
fn is_a_point(lexemes: &[Lexeme]) -> bool {
    if lexemes.first().map(|lexeme| &lexeme.token) != Some(&Token::Open) {
        return false;
    }
    let mut depth = 0_usize;
    let mut comma = false;
    for (index, lexeme) in lexemes.iter().enumerate() {
        crate::work::checkpoint();
        match lexeme.token {
            Token::Open => depth += 1,
            Token::Close => {
                depth -= 1;
                if depth == 0 {
                    return comma
                        && matches!(
                            lexemes.get(index + 1).map(|lexeme| &lexeme.token),
                            None | Some(Token::Comma)
                        );
                }
            }
            Token::Comma if depth == 1 => comma = true,
            _ => {}
        }
    }
    false
}

impl Reader<'_> {
    /// Parses a 2-part point: a parametric path in `t` (defaulting `t` to one circle turn when
    /// omitted) or a vector field in `x, y`.
    fn point(&mut self) -> Result<Line, ParseError> {
        crate::work::grow(|| {
            let start = self.span().0;
            self.index += 1;
            match self.arguments_ahead() {
                2 => {}
                3 => return self.space(start),
                _ => return self.fail(crate::locale::error(
                    "A point has two parts, or three for a curve through space: (cos t, sin t, t)",
                    &[],
                )),
            }
            self.bound.push(PARAMETER_NAME.to_owned());
            let parts = self.expression().and_then(|x| {
                if !self.accept(&Token::Comma) {
                    return self.fail(crate::locale::error(
                        "A path is written as a point: (cos t, sin t)",
                        &[],
                    ));
                }
                Ok((x, self.expression()?))
            });
            self.bound.pop();
            let (x, y) = parts?;
            if !self.accept(&Token::Close) {
                return self.fail(crate::locale::error(
                    "A path has two parts, across and up: (cos t, sin t)",
                    &[],
                ));
            }
            let end = self
                .lexemes
                .get(self.index.saturating_sub(1))
                .map_or(start, |lexeme| lexeme.end);
            let plane = !x.variables().union(y.variables()).is_empty();
            if plane {
                // Every counting name inside a part counts after `t`, so the
                // outermost one a part reads is `t`'s slot exactly when it moves
                // with `t`.
                if x.outermost_index() == Some(0) || y.outermost_index() == Some(0) {
                    return Err(ParseError::new(
                    crate::locale::error("A field of arrows is drawn over x and y, and a path along t: a point uses one or the other", &[]),
                    start,
                    end,
                ));
                }
                let starts = self.starts()?;
                return Ok(Line::Vectors(Vectors { x, y, starts }));
            }
            if self.peek().is_none() {
                return Ok(Line::Path(Path {
                    x,
                    y,
                    from: Expr::Number(0.0),
                    to: Expr::Number(std::f64::consts::TAU),
                }));
            }
            let range = "Where t runs is written after the path: (cos t, sin t), 0 <= t <= pi";
            if !self.accept(&Token::Comma) {
                return self.fail(crate::locale::error(range, &[]));
            }
            let from = self.expression()?;
            if !self.accept(&Token::AtMost) {
                return self.fail(crate::locale::error(range, &[]));
            }
            if self.peek() != Some(&Token::Name(PARAMETER_NAME.to_owned())) {
                return self.fail(crate::locale::error(range, &[]));
            }
            self.index += 1;
            if !self.accept(&Token::AtMost) {
                return self.fail(crate::locale::error(range, &[]));
            }
            let to = self.expression()?;
            if self.index < self.lexemes.len() {
                return self.fail(crate::locale::error(
                    "This part does not belong to the path before it",
                    &[],
                ));
            }
            Ok(Line::Path(Path { x, y, from, to }))
        })
    }

    /// Parses a 3-part tuple with opening bracket already consumed: a 3D flow in `x/y/z` with `,
    /// start`, or a 3D path in `t`; either accepts an optional `t` range.
    fn space(&mut self, start: usize) -> Result<Line, ParseError> {
        crate::work::grow(|| {
            self.index -= 1;
            self.bound.push(PARAMETER_NAME.to_owned());
            self.bound
                .extend(SPACE_NAMES.iter().map(|name| (*name).to_owned()));
            let parts = self.parts_of(
                3,
                "A curve through space has three parts: (cos t, sin t, t)",
            );
            self.bound.clear();
            let parts = parts?;
            let end = self
                .lexemes
                .get(self.index.saturating_sub(1))
                .map_or(start, |lexeme| lexeme.end);
            let reads = |slot: usize| parts.iter().any(|part| part.reads_slot(slot));
            let flows = (1..=3).any(reads);
            if !flows && !reads(0) {
                return Err(ParseError::new(
                    crate::locale::error(
                        "A curve through space moves with t, (cos t, sin t, t), or flows with x, y and z, (y, -x, -z)",
                        &[],
                    ),
                    start,
                    end,
                ));
            }
            let mut starts = Vec::new();
            while flows
                && self.peek() == Some(&Token::Comma)
                && self.lexemes.get(self.index + 1).map(|lexeme| &lexeme.token)
                    == Some(&Token::Open)
            {
                self.index += 1;
                if starts.len() == MOST_STARTS {
                    return self.fail(crate::locale::error(
                        "A flow through space may start from at most sixteen points",
                        &[],
                    ));
                }
                starts.push(self.parts_of(
                    3,
                    "A flow through space starts from a point of three parts: (1, 1, 1)",
                )?);
            }
            if flows && starts.is_empty() {
                starts.push(vec![Expr::Number(1.0); 3]);
            }
            let whole = if flows {
                (Expr::Number(0.0), Expr::Number(SPACE_FLOW_TIME))
            } else {
                (Expr::Number(0.0), Expr::Number(std::f64::consts::TAU))
            };
            if self.peek().is_none() {
                return Ok(Line::Space(Space {
                    parts,
                    flows,
                    starts,
                    from: whole.0,
                    to: whole.1,
                }));
            }
            let range = "Where t runs is written after the curve: (cos t, sin t, t), 0 <= t <= 4pi";
            if !self.accept(&Token::Comma) {
                return self.fail(crate::locale::error(range, &[]));
            }
            let from = self.expression()?;
            if !self.accept(&Token::AtMost) {
                return self.fail(crate::locale::error(range, &[]));
            }
            if self.peek() != Some(&Token::Name(PARAMETER_NAME.to_owned())) {
                return self.fail(crate::locale::error(range, &[]));
            }
            self.index += 1;
            if !self.accept(&Token::AtMost) {
                return self.fail(crate::locale::error(range, &[]));
            }
            let to = self.expression()?;
            if self.index < self.lexemes.len() {
                return self.fail(crate::locale::error(
                    "This part does not belong to the curve before it",
                    &[],
                ));
            }
            Ok(Line::Space(Space {
                parts,
                flows,
                starts,
                from,
                to,
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        exact_complex_identity, parse, read_line, Definition, Expr, Function, Line, ParseError,
        Path, Series, Space, Var, Variables, ANSWER_NAME,
    };
    use crate::test_support::ast::{
        add, call, call1, div, fact, mul, neg, num, pow, series, sub, var,
    };
    use crate::test_support::{
        analyse, assert_near, define as defined, parse_expr, parse_stmt as read,
        parse_using as using,
    };

    #[track_caller]
    fn error(input: &str) -> ParseError {
        parse(input, None).expect_err(&format!("{input:?} was read as a calculation"))
    }

    #[track_caller]
    fn line_error(input: &str, definitions: &[Definition]) -> ParseError {
        read_line(input, None, definitions).expect_err(&format!("{input:?} was read"))
    }

    #[track_caller]
    fn path_error(input: &str) -> ParseError {
        line_error(input, &[])
    }

    #[track_caller]
    fn assert_error_span(input: &str, message: &str, span: &str) {
        let failure = error(input);
        assert_eq!(failure.message, message, "{input}");
        assert_eq!(&input[failure.start..failure.end], span, "{input}");
    }

    #[track_caller]
    fn assert_errors(cases: &[(&str, &str)]) {
        for &(input, message) in cases {
            assert_eq!(error(input).message, message, "{input}");
        }
    }

    #[track_caller]
    fn assert_line_errors(cases: &[(&str, &str)]) {
        for &(input, message) in cases {
            assert_eq!(path_error(input).message, message, "{input}");
        }
    }

    #[track_caller]
    fn assert_same_expr(pairs: &[(&str, &str)]) {
        for &(left, right) in pairs {
            assert_eq!(parse_expr(left), parse_expr(right), "{left} == {right}");
        }
    }

    #[test]
    fn exact_complex_exponentials_prove_only_bounded_structural_phases() {
        for (input, expected) in [
            ("e^(i*pi)", (-1.0, 0.0)),
            ("exp(pi*i)", (-1.0, 0.0)),
            ("exp(-i*pi)", (-1.0, 0.0)),
            ("e^(-pi*i)", (-1.0, 0.0)),
            ("exp(i*pi/2)", (0.0, 1.0)),
            ("e^(3*i*pi/2)", (0.0, -1.0)),
            ("exp(-3*pi*i/2)", (0.0, 1.0)),
            ("exp(i*tau)", (1.0, 0.0)),
            ("exp(i*pi*(2/2))", (-1.0, 0.0)),
            ("exp(8*i*pi)", (1.0, 0.0)),
        ] {
            assert_eq!(
                exact_complex_identity(&read(input).left),
                Some(expected),
                "{input}"
            );
        }
        let numeric_constants = format!("{}^(i*{})", std::f64::consts::E, std::f64::consts::PI);
        assert_eq!(
            exact_complex_identity(&read(&numeric_constants).left),
            None,
            "rounded decimal spellings do not prove exact transcendental identities"
        );
        for input in [
            "exp(9*i*pi)",
            "exp(i*pi/3)",
            "exp(i*(pi+1e-15))",
            "exp(i*pi*1e-40/1e-40)",
            "exp(i*pi*1e300/1e300)",
            "e^(i*pi)+1e-15*i",
            "exp(i*pi/0)",
            "exp(i*pi*pi)",
            "exp(i*i*pi)",
        ] {
            assert_eq!(exact_complex_identity(&read(input).left), None, "{input}");
        }
        for offset in [-1_i64, 1] {
            let nearby_pi = f64::from_bits(
                std::f64::consts::PI
                    .to_bits()
                    .checked_add_signed(offset)
                    .unwrap(),
            );
            let nearby_e = f64::from_bits(
                std::f64::consts::E
                    .to_bits()
                    .checked_add_signed(offset)
                    .unwrap(),
            );
            for input in [format!("exp(i*{nearby_pi})"), format!("{nearby_e}^(i*pi)")] {
                assert_eq!(exact_complex_identity(&read(&input).left), None, "{input}");
            }
        }
        let too_many_factors = format!("exp({}i*pi)", "1*".repeat(24));
        assert_eq!(exact_complex_identity(&read(&too_many_factors).left), None);
    }

    #[test]
    fn million_term_and_deeply_bracketed_lines_keep_the_complete_answer() {
        let sum = std::iter::repeat_n("1", 1_000_000)
            .collect::<Vec<_>>()
            .join("+");
        let statement = parse(&sum, None).expect("the whole sum");
        assert_eq!(
            crate::eval::evaluate(
                &statement.left,
                crate::eval::Point::ORIGIN,
                crate::eval::Angle::Radians
            ),
            1_000_000.0
        );
        drop(statement);
        let brackets = format!("{}1{}", "(".repeat(100_000), ")".repeat(100_000));
        let statement = parse(&brackets, None).expect("nested brackets");
        assert_eq!(
            crate::exact::value(&statement.left, crate::eval::Angle::Radians),
            1.0
        );
        drop(statement);
    }

    #[test]
    fn resource_exhaustion_is_an_answer_error_with_the_input_kept() {
        let input = format!("{}1{}", "(".repeat(129), ")".repeat(129));
        let analysis = seeddesk_app_storage::guarded_stack::with_unavailable_stack(|| {
            crate::analysis::Analysis::of(&input, crate::eval::Angle::Radians)
        });
        assert!(analysis
            .answer()
            .contains("cannot work out a line this deep"));
        assert_eq!(analysis.trouble_span(), Some((0, input.len())));
    }

    #[test]
    fn arithmetic_is_read_with_the_precedence_it_is_written_with() {
        assert_eq!(
            parse_expr("1 + 2 * 3"),
            add(num(1.0), mul(num(2.0), num(3.0)))
        );
        assert_eq!(
            parse_expr("(1 + 2) * 3"),
            mul(add(num(1.0), num(2.0)), num(3.0))
        );
        assert_eq!(
            parse_expr("10 - 3 - 2"),
            sub(sub(num(10.0), num(3.0)), num(2.0))
        );
    }

    #[test]
    fn powers_group_to_the_right_and_the_minus_sign_stays_outside_them() {
        assert_eq!(parse_expr("2^3^2"), pow(num(2.0), pow(num(3.0), num(2.0))));
        assert_eq!(
            parse_expr("-2^2"),
            neg(pow(num(2.0), num(2.0))),
            "the minus is applied to the whole power, as it is on paper"
        );
        assert_eq!(parse_expr("2^-1"), pow(num(2.0), neg(num(1.0))));
    }

    #[test]
    fn things_written_next_to_each_other_are_multiplied() {
        assert_eq!(parse_expr("2x"), mul(num(2.0), var(Var::X)));
        assert_eq!(
            parse_expr("2(x+1)"),
            mul(num(2.0), add(var(Var::X), num(1.0)))
        );
        assert_eq!(
            parse_expr("xy"),
            mul(var(Var::X), var(Var::Y)),
            "two names against each other are two names, not one unknown one"
        );
        assert_eq!(
            parse_expr("3x\u{b2}"),
            mul(num(3.0), pow(var(Var::X), num(2.0))),
            "and the square binds tighter than the multiplication"
        );
    }

    #[test]
    fn a_written_multiplication_never_eats_a_minus_sign() {
        assert_eq!(parse_expr("2 -3"), sub(num(2.0), num(3.0)));
    }

    #[test]
    fn a_function_may_be_written_with_or_without_brackets() {
        assert_eq!(parse_expr("sin(x)"), call1(Function::Sin, var(Var::X)));
        assert_eq!(
            parse_expr("sin x + 1"),
            add(call1(Function::Sin, var(Var::X)), num(1.0)),
            "a bare function takes what stands right after it and no more"
        );
        assert_eq!(parse_expr("\u{221a}9"), call1(Function::Sqrt, num(9.0)));
        assert_eq!(parse_expr("sin -x").variables(), Variables::of(Var::X));
    }

    #[test]
    fn the_characters_on_the_keys_mean_what_they_are_written_as() {
        assert_same_expr(&[
            ("6 \u{d7} 7", "6 * 7"),
            ("6 \u{f7} 7", "6 / 7"),
            ("6 \u{2212} 7", "6 - 7"),
            ("\u{3c0}", "pi"),
            ("2\u{b3}", "2^3"),
            ("[1 + 2]", "(1 + 2)"),
        ]);
    }

    #[test]
    fn an_exponent_is_only_an_exponent_when_digits_follow_it() {
        assert_eq!(parse_expr("2e3"), num(2000.0));
        assert_eq!(parse_expr("2e-3"), num(0.002));
        assert_eq!(
            parse_expr("2e"),
            mul(num(2.0), Expr::Constant(super::Constant::E)),
            "so a person who typed 2e meant twice Euler's number"
        );
        assert_eq!(parse_expr(".5"), num(0.5));
    }

    #[test]
    fn scientific_exponents_share_minus_aliases_without_changing_source_spans() {
        use super::{scan, Token};
        for exponent in ['e', 'E'] {
            for sign in ['-', '\u{2212}', '\u{2013}'] {
                for mantissa in ["2", "2.5", ".125", "0.0001"] {
                    let literal = format!("{mantissa}{exponent}{sign}3");
                    let Expr::Number(value) = read(&literal).left else {
                        panic!("{literal} must be one number");
                    };
                    let expected = format!("{mantissa}e-3").parse::<f64>().unwrap();
                    assert_eq!(value.to_bits(), expected.to_bits(), "{literal}");

                    let input = format!("π+{literal}²");
                    let lexemes = scan(&input).unwrap();
                    assert_eq!(lexemes.len(), 4, "{input}");
                    assert_eq!(lexemes[2].token, Token::Number(expected));
                    assert_eq!(lexemes[2].start, "π+".len());
                    assert_eq!(lexemes[2].end, "π+".len() + literal.len());
                    assert_eq!(&input[lexemes[2].start..lexemes[2].end], literal);
                    assert_eq!(lexemes[3].start, lexemes[2].end);
                    assert_eq!(lexemes[3].end, input.len());
                }
                let without_digits = format!("2{exponent}{sign}");
                let tokens = scan(&without_digits).unwrap();
                assert_eq!(tokens.len(), 3);
                assert_eq!(tokens[0].token, Token::Number(2.0));
                assert_eq!((tokens[0].start, tokens[0].end), (0, 1));
                assert_eq!(tokens[1].token, Token::Name("e".to_owned()));
                assert_eq!(tokens[2].token, Token::Minus);
                assert_eq!((tokens[2].start, tokens[2].end), (2, without_digits.len()));
                let failure = error(&without_digits);
                assert_eq!(
                    (failure.start, failure.end),
                    (without_digits.len(), without_digits.len())
                );
                let subtraction = format!("2{exponent}{sign}π");
                assert_eq!(read(&subtraction).left, read("2e-pi").left);
            }
            assert_eq!(parse_expr(&format!("2{exponent}+3")), num(2000.0));
            assert_eq!(parse_expr(&format!("2{exponent}")), parse_expr("2e"));
        }
        let malformed = "π+.e−3";
        let failure = error(malformed);
        assert_eq!(&malformed[failure.start..failure.end], ".e−3");
        let trailing = "π+2e−3+#";
        let failure = error(trailing);
        assert_eq!(&trailing[failure.start..failure.end], "#");
    }

    #[test]
    fn an_equation_is_two_calculations_with_one_equals_between_them() {
        let statement = read("x + 3 = 0");
        assert!(statement.is_equation());
        assert_eq!(statement.right, Some(num(0.0)));
        assert_eq!(statement.variables(), Variables::of(Var::X));
        assert!(!read("x + 3").is_equation());
        assert_errors(&[
            ("x = 1 = 2", "One = is all a calculation can have"),
            ("= 3", "An = needs a calculation on both sides of it"),
        ]);
    }

    #[test]
    fn which_names_a_calculation_uses_is_what_decides_what_it_becomes() {
        assert!(read("1 + 2").variables().is_empty());
        assert_eq!(read("x^2").variables().single(), Some(Var::X));
        assert_eq!(read("y/2").variables().single(), Some(Var::Y));
        let both = read("x^2 + y^2 = 9").variables();
        assert_eq!(both.count(), 2);
        assert_eq!(both.single(), None);
        assert!(both.x && both.y);
        assert!(
            read("pi * e").variables().is_empty(),
            "a constant is not a name to plot"
        );
    }

    #[test]
    fn every_failure_says_what_is_wrong_and_points_at_it() {
        assert_error_span("2 + foo", "foo is not a name this calculator knows", "foo");
        assert_error_span(
            "(1))",
            "This part does not belong to the calculation before it",
            ")",
        );
        assert_error_span(
            "2 * * 3",
            "Two signs in a row, with nothing between them",
            "*",
        );

        let unclosed = error("2 * (3 + 4");
        assert_eq!(unclosed.message, "A bracket was opened and never closed");
        assert_eq!(
            unclosed.start,
            "2 * (3 + 4".len(),
            "marked where it stopped"
        );

        assert_errors(&[
            ("atan2(1)", "atan2 takes 2 values, not 1"),
            ("sin(1, 2)", "sin takes 1 value, not 2"),
            ("sin", "sin has nothing to work on"),
            ("2 # 3", "# is not something a calculation can contain"),
            ("", "There is nothing here to work out"),
            ("   ", "There is nothing here to work out"),
        ]);
    }

    #[test]
    fn a_name_is_read_whichever_way_it_is_capitalised() {
        assert_same_expr(&[("SIN(0)", "sin(0)"), ("PI", "pi"), ("X + Y", "x + y")]);
    }

    #[test]
    fn log_takes_one_value_or_two() {
        assert_eq!(parse_expr("log(100)"), call1(Function::Log, num(100.0)));
        assert_eq!(
            parse_expr("log(2, 8)"),
            call(Function::Log, vec![num(2.0), num(8.0)])
        );
        assert_errors(&[
            ("log(1, 2, 3)", "log takes 1 to 2 values, not 3"),
            ("min()", "min takes 1 to 8 values, not 0"),
        ]);
    }

    #[test]
    fn ans_is_read_as_the_answer_before_the_line() {
        let after = |input: &str, answer: f64| {
            parse(input, Some(answer))
                .unwrap_or_else(|error| panic!("{input:?} did not read: {}", error.message))
                .left
        };
        assert_eq!(after("ANS", 42.0), num(42.0));
        assert_eq!(after("ans+1", 42.0), add(num(42.0), num(1.0)));
        assert_eq!(
            after("2ANS", 42.0),
            mul(num(2.0), num(42.0)),
            "and it multiplies against what is written next to it like any value"
        );
        assert_eq!(
            after("ANS\u{b2}", 1.0 / 3.0),
            pow(num(1.0 / 3.0), num(2.0)),
            "the answer itself, not the digits it was shown to"
        );
        assert_eq!(
            after("ANS x", 3.0).variables(),
            Variables::of(Var::X),
            "a line built on the answer is still a curve when it has a name in it"
        );
        assert_error_span(
            ANSWER_NAME,
            "ANS is the answer before this line, and there is not one yet",
            ANSWER_NAME,
        );
    }

    #[test]
    fn a_factorial_is_written_after_the_number_it_belongs_to() {
        assert_eq!(parse_expr("5!"), fact(num(5.0)));
        assert_eq!(parse_expr("2 * 3!"), mul(num(2.0), fact(num(3.0))));
    }

    #[test]
    fn a_series_counts_with_a_name_that_means_something_only_inside_its_term() {
        assert_eq!(
            parse_expr("sum(1/n^2, n, 1, 10)"),
            series(
                Series::Sum,
                0,
                div(num(1.0), pow(Expr::Index(0), num(2.0))),
                num(1.0),
                num(10.0),
            )
        );
        assert_same_expr(&[
            ("\u{3a0}(k, k, 1, 5)", "prod(k, k, 1, 5)"),
            ("\u{3a3}(n, n, 1, 3)", "sum(n, n, 1, 3)"),
            ("\u{222b}(u, u, 0, 1)", "integral(u, u, 0, 1)"),
        ]);
        assert_errors(&[
            (
                "int(x, x, 0, 1)",
                "x is drawn along an axis, so integrate over a name such as u",
            ),
            ("sum(n, n, 1, n)", "n is not a name this calculator knows"),
            ("n + 1", "n is not a name this calculator knows"),
        ]);
    }

    #[test]
    fn a_series_term_may_be_drawn_and_may_hold_another_series() {
        let fourier = read("sum(sin(k x)/k, k, 1, 20)");
        assert_eq!(fourier.variables(), Variables::of(Var::X));
        assert_eq!(
            parse_expr("sum(nx, n, 1, 3)"),
            parse_expr("sum(n*x, n, 1, 3)")
        );
        let Expr::Series { ref term, .. } = parse_expr("sum(sum(m n, m, 1, n), n, 1, 4)") else {
            panic!("a series");
        };
        let Expr::Series {
            slot,
            ref term,
            ref to,
            ..
        } = **term
        else {
            panic!("a series inside the term");
        };
        assert_eq!(slot, 1, "the inner series counts with the next slot");
        assert_eq!(
            **to,
            Expr::Index(0),
            "and may stop where the outer one stands"
        );
        assert_eq!(**term, mul(Expr::Index(1), Expr::Index(0)));
        assert_eq!(parse_expr("sum(n, n, 1, 3)").outermost_index(), Some(0));
        assert_eq!(parse_expr("2 + x").outermost_index(), None);
    }

    #[test]
    fn free_counting_indices_follow_exact_term_binders_and_outer_bound_scopes() {
        for input in [
            "sum(n,n,1,3)",
            "prod(n,n,1,3)",
            "int(u,u,0,1)",
            "iterate(w+1,w,0,3)",
            "sum(sum(m*n,m,1,n),n,1,3)",
            "sum(sum(n,n,1,n),n,1,3)",
            "abs(-sum(n,n,1,3))!+1",
        ] {
            assert!(!parse_expr(input).has_free_counting_index(), "{input}");
        }
        let sum = |slot, term, from, to| series(Series::Sum, slot, term, from, to);
        assert!(Expr::Index(0).has_free_counting_index());
        assert!(sum(4, Expr::Index(5), num(1.0), num(2.0)).has_free_counting_index());
        assert!(sum(4, Expr::Index(3), num(1.0), num(2.0)).has_free_counting_index());
        assert!(sum(4, Expr::Index(4), Expr::Index(4), num(2.0)).has_free_counting_index());
        assert!(sum(4, Expr::Index(4), num(1.0), Expr::Index(4)).has_free_counting_index());
        let nested = sum(9, Expr::Index(9), num(1.0), Expr::Index(4));
        assert!(nested.has_free_counting_index());
        assert!(!sum(4, nested, num(1.0), num(2.0)).has_free_counting_index());
        let shadowed = sum(4, Expr::Index(4), Expr::Index(4), num(2.0));
        assert!(!sum(4, shadowed, num(1.0), num(2.0)).has_free_counting_index());
        assert_eq!(parse_expr("sum(n,n,1,3)").outermost_index(), Some(0));
    }

    #[test]
    fn a_closed_series_can_supply_a_fixed_vector_start() {
        for (coordinate, expected) in [
            ("sum(n,n,1,3)", 6.0),
            ("sum(sum(m,m,1,n),n,1,3)", 10.0),
            ("sum(sum(n,n,1,n),n,1,3)", 10.0),
            ("prod(n,n,1,3)", 6.0),
            ("iterate(w+1,w,0,3)", 3.0),
        ] {
            let input = format!("(y,-x), ({coordinate},0)");
            let Ok(Line::Vectors(parsed)) = read_line(&input, None, &[]) else {
                panic!("{input} must admit a fixed start");
            };
            assert!(!parsed.starts[0].0.has_free_counting_index());
            let actual = analyse(&input);
            let literal = analyse(&format!("(y,-x), ({expected},0)"));
            assert_eq!(
                actual.vectors.unwrap().starts,
                literal.vectors.unwrap().starts
            );
        }
        let moving = "(y,-x), (sum(n*x,n,1,3),0)";
        let failure = path_error(moving);
        assert_eq!(
            failure.message,
            "A path starts at one place, so its starting point is two numbers"
        );
        assert_eq!(&moving[failure.start..failure.end], "(sum(n*x,n,1,3),0)");
    }

    #[test]
    fn a_series_that_is_not_written_as_one_says_how_it_is_written() {
        let shape = "sum is written sum(term, n, from, to)";
        assert_errors(&[
            ("sum(1/n^2)", shape),
            ("sum 5", shape),
            ("sum(1/n, 2, 1, 5)", shape),
            (
                "sum(n, n, 1)",
                "sum needs where to stop counting after where to start",
            ),
            (
                "prod(e, e, 1, 5)",
                "e already means something, so count with a name such as n or k",
            ),
            (
                "sum(1, sin, 1, 5)",
                "sin already means something, so count with a name such as n or k",
            ),
        ]);
        assert_error_span(
            "sum(x, x, 1, 5)",
            "x is drawn along an axis, so count with a name such as n or k",
            "x",
        );
    }

    fn path(input: &str) -> Path {
        match read_line(input, None, &[]) {
            Ok(Line::Path(path)) => path,
            other => panic!("{input:?} was not read as a path: {other:?}"),
        }
    }

    #[test]
    fn a_line_written_as_a_point_is_a_path_along_t() {
        let circle = path("(cos t, sin t)");
        assert_eq!(circle.x, call1(Function::Cos, Expr::Index(0)));
        assert_eq!(circle.from, num(0.0), "once round, unless it says");
        assert_eq!(circle.to, num(std::f64::consts::TAU));
        let butterfly = path("(sin t, cos t), 0 <= t <= 12pi");
        assert_eq!(
            butterfly.to,
            mul(num(12.0), Expr::Constant(super::Constant::Pi))
        );
        assert_eq!(path("(t, t^2), -1 \u{2264} t < 1").from, neg(num(1.0)));
        assert_eq!(path("(1, 2)").x, num(1.0), "a path that stands still");
        let Expr::Series { slot, .. } = path("(sum(cos(k t), k, 1, 3), 0)").x else {
            panic!("a series");
        };
        assert_eq!(slot, 1, "a series in a path counts after t");
    }

    #[test]
    fn a_bracket_with_a_comma_inside_a_calculation_is_still_not_a_path() {
        assert!(matches!(
            read_line("(1 + 2) * 3", None, &[]),
            Ok(Line::Statement(_))
        ));
        assert!(matches!(
            read_line("max(1, 2)", None, &[]),
            Ok(Line::Statement(_))
        ));
        assert_eq!(
            path_error("(1, 2) + 3").message,
            "A bracket was opened and never closed",
            "a point is a whole line, never part of a sum"
        );
    }

    #[test]
    fn a_path_written_wrongly_says_how_it_is_written() {
        let moving = path_error("(x, t)");
        assert_eq!(
            moving.message,
            "A field of arrows is drawn over x and y, and a path along t: a point uses one or the other"
        );
        assert_eq!(&"(x, t)"[moving.start..moving.end], "(x, t)");
        let moving = path_error("(y, x), (x, 1)");
        assert_eq!(
            moving.message,
            "A path starts at one place, so its starting point is two numbers"
        );
        assert_eq!(&"(y, x), (x, 1)"[moving.start..moving.end], "(x, 1)");
        let Ok(Line::Vectors(started)) = read_line("(y, x), (1, 2), (3, 2 + 2)", None, &[]) else {
            panic!("a field with two starts");
        };
        assert_eq!(started.starts.len(), 2);
        assert_eq!(started.starts[0], (num(1.0), num(2.0)));
        assert_eq!(
            read_line("(y, -sin x)", None, &[]),
            Ok(Line::Vectors(super::Vectors {
                x: var(Var::Y),
                y: neg(call1(Function::Sin, var(Var::X))),
                starts: Vec::new(),
            })),
            "a point in x and y is a field of arrows"
        );
        assert!(matches!(
            read_line("(t, t, t)", None, &[]),
            Ok(Line::Space(Space { flows: false, .. }))
        ));
        let written =
            "After a field of arrows come the points its paths start from: (y, -sin x), (2.5, 0)";
        let range = "Where t runs is written after the path: (cos t, sin t), 0 <= t <= pi";
        assert_line_errors(&[
            ("(y, x), 0 <= t <= 1", written),
            ("(y, x), 2", written),
            ("(y, x), (1)", written),
            (
                "(t, t, t, t)",
                "A point has two parts, or three for a curve through space: (cos t, sin t, t)",
            ),
            ("(t, t), 0 <= t", range),
            ("(t, t), 0 <= s <= 1", range),
            ("(t, t), 0, 1", range),
            (
                "sin t",
                "t only means something inside a path, written as a point: (cos t, sin t)",
            ),
            (
                "1 <= 2",
                "This part does not belong to the calculation before it",
            ),
        ]);
    }

    #[test]
    fn a_derivative_is_taken_while_the_line_is_read() {
        assert_eq!(
            parse_expr("diff(x^3, x)"),
            mul(num(3.0), pow(var(Var::X), num(2.0))),
            "nothing after the reader knows there was a diff"
        );
        assert_same_expr(&[
            ("diff(x^2, x, 3)", "2 * 3"),
            ("derivative(u^2, u, 5)", "2 * 5"),
            ("sum(diff(k^2, k), k, 1, 3)", "sum(2k, k, 1, 3)"),
        ]);
        let Expr::Series { ref term, .. } = parse_expr("sum(diff(n x^2, x), n, 1, 3)") else {
            panic!("a series");
        };
        assert_eq!(**term, mul(Expr::Index(0), mul(num(2.0), var(Var::X))));
        assert!(matches!(
            read_line("(diff(cos t, t), sin t)", None, &[]),
            Ok(Line::Path(_))
        ));
    }

    #[test]
    fn a_derivative_written_wrongly_says_how_it_is_written() {
        let shape =
            "diff is written diff(term, x), or diff(term, u, at) for its slope at one place";
        assert_errors(&[
            ("diff(x^2)", shape),
            ("diff(x, x, 1, 2)", shape),
            ("diff x", shape),
            (
                "diff(gamma x, x)",
                "The derivative of gamma is not one this calculator works out",
            ),
            (
                "diff(pi, pi, 1)",
                "pi already means something, so differentiate by a name such as u",
            ),
        ]);
        assert_error_span(
            "diff(u^2, u)",
            "u means nothing here to differentiate by: name x or y, or say where with diff(term, u, at)",
            "u",
        );
    }

    #[test]
    fn derivative_targets_use_the_nearest_parameter_before_an_axis() {
        use crate::eval::{evaluate, Angle, Point};
        for (definition, invocation, expected, slot) in [
            ("f(x)=diff(x^2,x)", "f(3)", 6.0, 0),
            ("g(y)=derivative(y^3,y)", "g(2)", 12.0, 0),
            ("h(x,y)=diff(x^2*y,x)", "h(3,4)", 24.0, 0),
            ("q(x,y)=diff(x*y^2,y)", "q(3,4)", 24.0, 1),
        ] {
            let definition = defined(definition, &[]);
            assert!(format!("{:?}", definition.body).contains(&format!("Index({slot})")));
            assert!(definition.body.variables().is_empty());
            assert_eq!(
                evaluate(
                    &using(invocation, &[definition]),
                    Point::ORIGIN,
                    Angle::Radians
                ),
                expected
            );
        }
        for (definition, invocation, expected) in [
            ("f(x)=diff(x^2,x,3)", "f(10)", 6.0),
            ("f(x)=diff(x^2,x,x)", "f(3)", 6.0),
            ("f(u)=diff(u^2,u,3)+u", "f(4)", 10.0),
            ("f(x)=sum(diff(n*x^2,x),n,1,3)", "f(3)", 36.0),
        ] {
            assert_eq!(
                evaluate(
                    &using(invocation, &[defined(definition, &[])]),
                    Point::ORIGIN,
                    Angle::Radians
                ),
                expected
            );
        }
    }

    #[test]
    fn insertion_in_products_and_moving_integral_bounds_preserves_slots() {
        for (input, equivalent) in [
            ("diff(x*sum(n*x,n,1,2),x,sum(y*k,k,1,2))", "18*y"),
            ("diff(int(sum(u*n,n,1,2),u,0,sum(x*k,k,1,2)),x)", "27*x"),
        ] {
            let (tree, expected) = (parse_expr(input), parse_expr(equivalent));
            for (x, y) in [(-2.0, 3.0), (0.0, -1.0), (1.0, 2.0)] {
                let point = crate::eval::Point::at(x, y);
                let got = crate::eval::evaluate(&tree, point, crate::eval::Angle::Radians);
                let want = crate::eval::evaluate(&expected, point, crate::eval::Angle::Radians);
                assert_near(got, want, 1e-12);
            }
        }
        assert_eq!(
            parse_expr("diff(sum(x,n,1,x),x,sum(y*k,k,1,2))"),
            parse_expr("sum(1,n,1,sum(y*k,k,1,2))"),
        );
        let family = analyse("family(sum(n*k*x,k,1,2),n,1,3)");
        for (member, n) in family.members.iter().zip(1..=3) {
            assert_eq!(*member, parse_expr(&format!("sum({n}*k*x,k,1,2)")));
        }
    }

    #[test]
    fn derivative_point_trees_relocate_their_local_series_at_each_insertion() {
        use crate::eval::{evaluate, Angle, Point};
        for (input, equivalent) in [
            ("diff(sum(n*x^2,n,1,3),x,sum(y*k,k,1,2))", "36*y"),
            (
                "sum(diff(sum(n*x^2,n,1,3),x,sum(y*k+j,k,1,2)),j,1,2)",
                "72*y+72",
            ),
            (
                "diff(sum(n*x^2,n,1,3),x,sum(sum(y*k*m,m,1,2),k,1,2))",
                "108*y",
            ),
            (
                "diff(sum(x,n,1,x),x,sum(y*k,k,1,2))",
                "sum(1,n,1,sum(y*k,k,1,2))",
            ),
            ("diff(sum(n*u^2,n,1,3),u,sum(y*k,k,1,2))", "36*y"),
            ("diff(int(sum(x*n,n,1,2),u,0,x),x)", "6*x"),
        ] {
            let (expression, expected) = (parse_expr(input), parse_expr(equivalent));
            for y in [-1.0, 0.0, 1.0] {
                let point = Point::at(2.0, y);
                assert_eq!(
                    evaluate(&expression, point, Angle::Radians),
                    evaluate(&expected, point, Angle::Radians),
                    "{input} at {y}"
                );
            }
        }
        let tree = parse_expr("diff(sum(n*x^2,n,1,3),x,sum(y*k,k,1,2))");
        let Expr::Series { slot, ref term, .. } = tree else {
            panic!("outer sum")
        };
        assert_eq!(slot, 0);
        assert!(format!("{term:?}").contains("slot: 1"));
        assert!(matches!(
            analyse("diff(sum(n*x^2,n,1,3),x,sum(y*k,k,1,2))").outcome,
            crate::analysis::Outcome::Curve { .. }
        ));
    }

    #[test]
    fn a_name_that_means_nothing_yet_is_given_a_meaning() {
        let a = defined("a = 2 + 3", &[]);
        assert_eq!((a.name.as_str(), a.parameters.len()), ("a", 0));
        let f = defined("f(x, k) = k x^2", &[]);
        assert_eq!(f.signature(), "f(x, k)");
        assert_eq!(
            f.body,
            mul(Expr::Index(1), pow(Expr::Index(0), num(2.0))),
            "x is the value handed over, not the axis"
        );
        let two_plus_three = add(num(2.0), num(3.0));
        assert_eq!(
            using("f(3, a) + a", &[a.clone(), f.clone()]),
            add(
                mul(two_plus_three.clone(), pow(num(3.0), num(2.0))),
                two_plus_three.clone(),
            )
        );
        let b = defined("b = 7", &[]);
        assert_eq!(
            using("ab", &[a.clone(), b]),
            mul(two_plus_three, num(7.0)),
            "one-letter names written together are multiplied"
        );
        assert_eq!(
            defined("a = 1", &[a]).body,
            num(1.0),
            "and may be redefined"
        );
    }

    #[test]
    fn substitution_size_is_preflighted_at_the_existing_final_tree_limit() {
        use crate::derive::{size, LARGEST};
        let negated = |nodes: usize| (1..nodes).fold(num(1.0), |inner, _| neg(inner));
        let identity = defined("f(u)=u", &[]);
        for nodes in [LARGEST - 1, LARGEST, LARGEST + 1] {
            assert_eq!(identity.placed_size(&[negated(nodes)]), nodes);
        }
        let at_limit = Definition {
            name: "a".to_owned(),
            parameters: vec![],
            body: negated(LARGEST),
        };
        assert_eq!(size(&using("f(f(a))", &[identity, at_limit])), LARGEST);
        let f = defined("f(u)=-u", &[]);
        let a = Definition {
            name: "a".to_owned(),
            parameters: vec![],
            body: negated(LARGEST - 1),
        };
        assert_eq!(f.placed_size(std::slice::from_ref(&a.body)), LARGEST);
        assert_eq!(size(&using("f(a)", &[f.clone(), a.clone()])), LARGEST);
        let g = defined("g(u)=--u", &[]);
        let failure = line_error("g(a)", &[g, a]);
        assert_eq!(failure.message, "g grows too large to work out here");
        assert_eq!((failure.start, failure.end), (0, 1));

        // Unused arguments and replaced parameter leaves add nothing to the
        // output. Nested series relocation likewise leaves the count intact.
        let unused = defined("h(u,v)=u", &[]);
        assert_eq!(unused.placed_size(&[num(1.0), negated(LARGEST + 1)]), 1);
        let nested = defined("q(u)=sum(u+n,n,1,2)", &[]);
        let arguments = [parse_expr("sum(k,k,1,3)")];
        assert_eq!(
            nested.placed_size(&arguments),
            size(&nested.placed(&arguments, 2))
        );
        let wrapped = defined("p(u,v)=min(-u!,v+2)", &[]);
        let arguments = [parse_expr("x+1"), parse_expr("y^2")];
        assert_eq!(
            wrapped.placed_size(&arguments),
            size(&wrapped.placed(&arguments, 0))
        );
        let repeated = defined(&format!("r(u)={}", vec!["u"; 256].join("+")), &[]);
        let argument = parse_expr(&vec!["x"; 256].join("+"));
        assert_eq!(repeated.placed_size(&[argument]), LARGEST + 1);
        let input = format!("r({})", vec!["x"; 128].join("+"));
        let failure = line_error(&input, &[repeated]);
        assert_eq!(failure.message, "r grows too large to work out here");
        assert_eq!(&input[failure.start..failure.end], "r");
    }

    /// `a = 1+1+…+1`, just inside what one use of a name may copy.
    fn nearly_largest() -> Definition {
        let ones = crate::derive::LARGEST.div_ceil(2);
        defined(&format!("a={}", vec!["1"; ones].join("+")), &[])
    }

    #[test]
    fn every_use_of_a_name_pays_out_of_one_allowance_for_the_line() {
        use super::LINE_EXPANSION;
        let a = nearly_largest();
        let parts = crate::derive::size(&a.body);
        assert!(parts <= crate::derive::LARGEST);
        let fits = LINE_EXPANSION / parts;
        let sum = |uses: usize| vec!["a"; uses].join("+");
        using(&sum(fits), std::slice::from_ref(&a));
        let line = sum(fits + 1);
        let failure = line_error(&line, std::slice::from_ref(&a));
        assert_eq!(failure.message, "a grows too large to work out here");
        assert_eq!(&line[failure.start..failure.end], "a");
        assert_eq!(failure.start, line.len() - 1, "the use past the allowance");
    }

    #[test]
    fn letters_written_together_pay_for_every_defined_letter() {
        use super::LINE_EXPANSION;
        let a = nearly_largest();
        let fits = LINE_EXPANSION / crate::derive::size(&a.body);
        let product = using(&"a".repeat(fits), std::slice::from_ref(&a));
        assert!(crate::derive::size(&product) > LINE_EXPANSION / 2);
        let line = format!("x{}", "a".repeat(fits + 1));
        let failure = line_error(&line, std::slice::from_ref(&a));
        assert_eq!(failure.message, "a grows too large to work out here");
        assert_eq!((failure.start, failure.end), (0, line.len()));

        // A letter is held to one use's limit as the name on its own is.
        let b = defined(
            &format!("b={}", vec!["1"; crate::derive::LARGEST].join("+")),
            &[],
        );
        for input in ["b", "xb"] {
            assert_eq!(
                line_error(input, std::slice::from_ref(&b)).message,
                "b grows too large to work out here"
            );
        }
        // A line that starts with such letters is still read as a
        // calculation, and refused the same way rather than built.
        let equation = format!("{} = 1", "a".repeat(fits + 1));
        assert_eq!(
            line_error(&equation, std::slice::from_ref(&a)).message,
            "a grows too large to work out here"
        );
    }

    #[test]
    fn a_derivative_at_a_point_pays_for_every_copy_of_the_point() {
        use super::LINE_EXPANSION;
        let a = nearly_largest();
        let parts = crate::derive::size(&a.body);
        // Each u² + … has one u in its derivative, so the point is copied
        // once per term; the use of `a` itself is paid for as well.
        let line = |terms: usize| format!("diff({}, u, a)", vec!["u^2"; terms].join("+"));
        let fits = LINE_EXPANSION / parts - 2;
        let slope = using(&line(fits), std::slice::from_ref(&a));
        assert!(crate::derive::size(&slope) <= LINE_EXPANSION);
        let failure = line_error(&line(LINE_EXPANSION / parts + 1), std::slice::from_ref(&a));
        assert_eq!(
            failure.message,
            "This derivative grows too large to work out"
        );
        assert_eq!(failure.start, 0);
    }

    #[test]
    fn a_line_that_starts_with_a_name_that_means_something_is_still_a_calculation() {
        for line in ["xy = 1", "sin(x) = 0", "x = 3", "e = 2", "pi(2) = 1"] {
            assert!(
                !matches!(read_line(line, None, &[]), Ok(Line::Definition(_))),
                "{line} is not a definition"
            );
        }
        assert_eq!(
            error("f(2) = 4").message,
            "f is not a name this calculator knows",
            "a value in the brackets is not a parameter"
        );
    }

    #[test]
    fn a_series_inside_a_definition_never_counts_where_one_around_its_use_counts() {
        let s = defined("s(x) = sum(x^n, n, 0, 3)", &[]);
        let Expr::Series { slot, .. } = &s.body else {
            panic!("a series");
        };
        assert_eq!(*slot, 1, "after the parameter");
        // Used inside a sum counting at slot nought, its own sum has to
        // count at slot one, and its parameter is that outer sum's name.
        let Expr::Series { ref term, .. } = using("sum(s(k), k, 1, 2)", &[s]) else {
            panic!("a series");
        };
        let Expr::Series { slot, ref term, .. } = **term else {
            panic!("the definition's series");
        };
        assert_eq!(slot, 1);
        assert_eq!(**term, pow(Expr::Index(0), Expr::Index(1)));
    }

    #[test]
    fn a_series_argument_keeps_its_own_slots_and_the_callers_indices() {
        use crate::eval::{Angle, Point};
        let f = defined("f(u) = sum(u, n, 1, 2)", &[]);
        let h = defined("h(u) = sum(sum(u, m, 1, 2), n, 1, 2)", &[]);
        for (line, expected) in [
            ("f(sum(k, k, 1, 2))", 6.0),
            ("sum(f(sum(k+m, k, 1, m)), m, 1, 2)", 18.0),
            ("f(abs(-sum(k, k, 1, 2)))", 6.0),
            ("f(sum(k, k, 1, 2)!)", 12.0),
            ("f(sum(k, k, 1, sum(j, j, 1, 2)))", 12.0),
            ("h(sum(k, k, 1, 2))", 12.0),
        ] {
            let expr = using(line, &[f.clone(), h.clone()]);
            assert_eq!(
                crate::exact::value(&expr, Angle::Radians),
                expected,
                "{line}"
            );
            assert_eq!(
                crate::eval::evaluate(&expr, Point::ORIGIN, Angle::Radians),
                expected,
                "{line}"
            );
            assert_eq!(
                crate::complex::evaluate(&expr, Point::ORIGIN, Angle::Radians, 1000),
                crate::complex::Complex::real(expected),
                "{line}"
            );
        }
    }

    #[test]
    fn a_definition_written_wrongly_says_what_is_wrong() {
        assert_line_errors(&[
            ("f(u, u) = u", "u is named twice"),
            (
                "f(pi) = 2",
                "pi already means something, so call the value something else such as u",
            ),
            ("a = 1 = 2", "a is given one meaning, after one ="),
            ("f(x) = f(x)", "f is not a name this calculator knows"),
        ]);
        let f = defined("f(x) = x", &[]);
        assert_eq!(
            line_error("f(1, 2)", &[f]).message,
            "f(x) takes 1 value, not 2"
        );
    }

    #[test]
    fn an_iteration_is_written_as_a_series_is() {
        let Expr::Series { kind, slot, .. } = parse_expr("iterate(w/2, w, 1, 3)") else {
            panic!("an iteration");
        };
        assert_eq!((kind, slot), (Series::Iterate, 0));
        assert_errors(&[
            (
                "iterate(w/2)",
                "iterate is written iterate(term, w, start, times)",
            ),
            ("int(u)", "int is written int(term, u, from, to)"),
            (
                "iterate(x, x, 1, 3)",
                "x is drawn along an axis, so call the value so far something such as w",
            ),
            (
                "diff(iterate(x w, w, 1, 2), x)",
                "The derivative of an iteration is not one this calculator works out",
            ),
        ]);
    }
}
