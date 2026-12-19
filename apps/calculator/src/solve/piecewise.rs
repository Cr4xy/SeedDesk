//! 1D cell decomposition for piecewise and partial-domain identities.
//!
//! Equations containing branch-splitting constructs (`abs`, `sign`, `min`, `max`,
//! `sqrt`, logarithms, inverse trigonometric functions, or poles) are partitioned
//! at the exact roots of their critical expressions. On each open cell the active
//! branch signs are proven constant, turning the equation into a smooth expression
//! handled by the canonical equivalence prover, derivative prover, and exact
//! rational solver. Adjacent true cells and true boundary points merge back into
//! minimal human-readable regions (`x >= 0`, `-1 <= x <= 1`, `x > 0`, ...).

use super::certificate::{self, Certificate};
use super::equiv::{self, Assumptions, EquivVerdict, ExactInterval, ExactRat, SignInfo};
use super::interval::{self, EvalInterval};
use super::polynomial::Dyadic;
use super::{source, Solution};
use crate::derive::{self, By, Substitution};
use crate::eval::{Angle, Point};
use crate::expr::{BinaryOp, Expr, Function, Statement, Var};

/// Maximum number of distinct critical split points before declining to the
/// general search (prevents explosion on periodic `|sin(x)| = sin(x)`).
const MAX_SPLIT_POINTS: usize = 12;

const MAX_SPLIT_EXPRS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundKind {
    Open,
    Closed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Region {
    Point(f64),
    Interval {
        low: Option<(f64, BoundKind)>,
        high: Option<(f64, BoundKind)>,
    },
}

#[derive(Clone, Debug)]
struct SplitPoint {
    value: f64,
    exact_expr: Option<Expr>,
    exact_rat: Option<ExactRat>,
}

#[derive(Clone, Debug)]
enum CellOutcome {
    AllTrue,
    AllFalse,
    Undefined,
    Roots(Vec<f64>),
    Unresolved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PointOutcome {
    True,
    False,
    Undefined,
    Unknown,
}

/// 1D cell decomposition on a single-variable real equation: returns
/// Some(EveryDefinedValue/Regions) if true on an open interval, Some(NoValue) if everywhere
/// undefined, or None for isolated-root equations or uncertified splits.
pub(super) fn solve_piecewise(statement: &Statement, var: Var, angle: Angle) -> Option<Solution> {
    // Refuse variable-dependent unsplit partial/singular functions (e.g. mod, tan, floor, gamma,
    // series) so cells can never cancel opaque kernels across undefined holes or poles.
    if !piecewise_admissible(&statement.left, var, angle)
        || statement
            .right
            .as_ref()
            .is_some_and(|r| !piecewise_admissible(r, var, angle))
    {
        return None;
    }
    let mut split_exprs: Vec<Expr> = Vec::new();
    if !collect_splits(&statement.left, var, &mut split_exprs) {
        return None;
    }
    if let Some(right) = &statement.right {
        if !collect_splits(right, var, &mut split_exprs) {
            return None;
        }
    }
    // For radical equations like `sqrt(x^2 + 2x + 1) = x + 1`, splitting on the
    // non-radical side's zeros lets the sign-guarded square proof succeed on each cell,
    // provided that side is itself rational (otherwise skip this heuristic split).
    if let Some(right) = &statement.right {
        let l_sqrt = has_sqrt(&statement.left);
        let r_sqrt = has_sqrt(right);
        let candidate = if l_sqrt && !r_sqrt && !right.variables().is_empty() {
            Some(right)
        } else if r_sqrt && !l_sqrt && !statement.left.variables().is_empty() {
            Some(&statement.left)
        } else {
            None
        };
        if let Some(side) = candidate {
            let probe = Statement {
                left: side.clone(),
                right: None,
            };
            if matches!(source::build(&probe, var, angle), Ok(Some(_)))
                && !push_unique_expr(&mut split_exprs, side)
            {
                return None;
            }
        }
    }
    if split_exprs.is_empty() || split_exprs.len() > MAX_SPLIT_EXPRS {
        return None;
    }

    let mut points: Vec<SplitPoint> = Vec::new();
    let mut identical_zero_splits: Vec<Expr> = Vec::new();
    for expr in &split_exprs {
        crate::work::checkpoint();
        let stmt = Statement {
            left: expr.clone(),
            right: None,
        };
        let Ok(Some(built)) = source::build(&stmt, var, angle) else {
            // Non-rational split (e.g. `abs(sin(x))`): infinitely many or uncertified splits.
            return None;
        };
        if built.frozen_inexact
            && (!equiv::is_exact_univariate_linear(expr, var, angle)
                || built
                    .guards
                    .iter()
                    .any(|g| g.degree().is_some_and(|d| d > 0)))
        {
            return None;
        }
        match certificate::certify_filtered(
            &built.polynomial,
            &built.guards,
            built.enclosures.as_deref(),
            built.constant_guards,
        ) {
            Certificate::Identity => {
                if built.frozen_inexact {
                    return None;
                }
                identical_zero_splits.push(expr.clone());
            }
            Certificate::Empty => {
                if built.frozen_inexact {
                    return None;
                }
                // Never zero on R: constant sign everywhere unless a pole guard vanishes below.
            }
            Certificate::Roots {
                roots,
                distinct_count,
            } => {
                if distinct_count > MAX_SPLIT_POINTS
                    || roots.len() != distinct_count
                    || (built.frozen_inexact && roots.len() != 1)
                {
                    return None;
                }
                for root in roots {
                    let exact_expr =
                        certify_exact_split_expr(&built.polynomial, expr, var, root.value, angle)?;
                    let exact_rat = equiv::expr_to_exact_rat(&exact_expr, angle);
                    if !push_split_point(
                        &mut points,
                        SplitPoint {
                            value: root.value,
                            exact_expr: Some(exact_expr),
                            exact_rat,
                        },
                    ) {
                        return None;
                    }
                    if points.len() > MAX_SPLIT_POINTS {
                        return None;
                    }
                }
            }
            Certificate::Unresolved { .. } => return None,
        }
        // Also collect roots of every non-constant denominator/pole guard of `expr`
        // (e.g. `x^-1` has numerator `1` and guard `x`, so its pole `x = 0` must split!).
        for guard in &built.guards {
            if guard.degree().is_none_or(|d| d == 0) {
                continue;
            }
            match certificate::certify_filtered(guard, &[], None, true) {
                Certificate::Empty => {}
                Certificate::Roots {
                    roots,
                    distinct_count,
                } => {
                    if distinct_count > MAX_SPLIT_POINTS || roots.len() != distinct_count {
                        return None;
                    }
                    for root in roots {
                        let exact_expr =
                            certify_guard_split_expr(guard, expr, var, root.value, angle)?;
                        let exact_rat = equiv::expr_to_exact_rat(&exact_expr, angle);
                        if !push_split_point(
                            &mut points,
                            SplitPoint {
                                value: root.value,
                                exact_expr: Some(exact_expr),
                                exact_rat,
                            },
                        ) {
                            return None;
                        }
                        if points.len() > MAX_SPLIT_POINTS {
                            return None;
                        }
                    }
                }
                Certificate::Identity | Certificate::Unresolved { .. } => return None,
            }
        }
    }

    points.sort_by(|a, b| a.value.total_cmp(&b.value));

    let num_cells = points.len() + 1;
    let mut cell_outcomes = Vec::with_capacity(num_cells);
    for idx in 0..num_cells {
        crate::work::checkpoint();
        let lo = if idx == 0 {
            None
        } else {
            Some(&points[idx - 1])
        };
        let hi = points.get(idx);
        let outcome = classify_cell(
            statement,
            var,
            lo,
            hi,
            angle,
            &split_exprs,
            &identical_zero_splits,
        );
        cell_outcomes.push(outcome);
    }

    let any_all_true = cell_outcomes
        .iter()
        .any(|o| matches!(o, CellOutcome::AllTrue));
    let all_undefined = cell_outcomes
        .iter()
        .all(|o| matches!(o, CellOutcome::Undefined));
    if !any_all_true && !all_undefined {
        return None;
    }

    let mut point_outcomes = Vec::with_capacity(points.len());
    for pt in &points {
        crate::work::checkpoint();
        let outcome = classify_point(statement, var, pt, angle);
        point_outcomes.push(outcome);
    }

    for idx in 0..num_cells {
        if !matches!(cell_outcomes[idx], CellOutcome::Unresolved) {
            continue;
        }
        let lo = if idx == 0 {
            None
        } else {
            Some(&points[idx - 1])
        };
        let hi = points.get(idx);
        if try_prove_monotonic_false(
            statement,
            var,
            lo,
            hi,
            angle,
            &split_exprs,
            &identical_zero_splits,
        ) {
            cell_outcomes[idx] = CellOutcome::AllFalse;
        }
    }

    merge_results(&points, &cell_outcomes, &point_outcomes)
}

fn candidate_split_exprs(poly: &super::polynomial::Polynomial, value: f64) -> Vec<Expr> {
    let mut out = Vec::new();
    let normalized = if value == 0.0 { 0.0 } else { value };
    out.push(Expr::Number(normalized));
    if poly.degree() == Some(1) {
        let coeffs = poly.coeffs();
        let c0 = coeffs[0].to_f64();
        let c1 = coeffs[1].to_f64();
        if c0.is_finite()
            && c1.is_finite()
            && c1 != 0.0
            && coeffs[0].bit_len().is_ok_and(|b| b <= 52)
            && coeffs[1].bit_len().is_ok_and(|b| b <= 52)
        {
            out.push(Expr::Binary {
                op: BinaryOp::Divide,
                left: Box::new(Expr::Number(-c0)),
                right: Box::new(Expr::Number(c1)),
            });
        }
    }
    out
}

/// Certify an exact symbolic representation of a root of `split_expr` by
/// verifying `split_expr[var := candidate] == 0` in `equiv` (rejects roots
/// computed from rounded constants like `pi` in `abs(x - pi) = x - pi`).
fn certify_exact_split_expr(
    poly: &super::polynomial::Polynomial,
    split_expr: &Expr,
    var: Var,
    value: f64,
    angle: Angle,
) -> Option<Expr> {
    let empty = Assumptions::default();
    let stmt = Statement {
        left: split_expr.clone(),
        right: None,
    };
    for cand in candidate_split_exprs(poly, value) {
        let Some((sub, _)) = substitute_point(&stmt, var, &cand) else {
            continue;
        };
        if equiv::prove_algebraic(&sub, None, angle, false, &empty) == EquivVerdict::ProvenEqual {
            return Some(cand);
        }
    }
    None
}

fn certify_guard_split_expr(
    guard: &super::polynomial::Polynomial,
    split_expr: &Expr,
    var: Var,
    value: f64,
    angle: Angle,
) -> Option<Expr> {
    let empty = Assumptions::default();
    let stmt = Statement {
        left: split_expr.clone(),
        right: None,
    };
    for cand in candidate_split_exprs(guard, value) {
        let Some((sub, _)) = substitute_point(&stmt, var, &cand) else {
            continue;
        };
        if equiv::prove_algebraic(&sub, None, angle, false, &empty) == EquivVerdict::EmptyDomain {
            return Some(cand);
        }
    }
    // Also accept an exact Dyadic root when `split_expr` has no rounded constants.
    if let Ok(pt) = Dyadic::from_f64(value) {
        if guard.sign_at(&pt).ok() == Some(0) && !has_non_literal_constant(split_expr) {
            return Some(Expr::Number(if value == 0.0 { 0.0 } else { value }));
        }
    }
    None
}

fn has_non_literal_constant(expr: &Expr) -> bool {
    crate::work::grow(|| match expr {
        Expr::Constant(_) | Expr::AngleUnit | Expr::Series { .. } | Expr::Flow(_) => true,
        Expr::Negate(inner) | Expr::Factorial(inner) => has_non_literal_constant(inner),
        Expr::Binary { left, right, .. } => {
            has_non_literal_constant(left) || has_non_literal_constant(right)
        }
        Expr::Call { arguments, .. } => arguments.iter().any(has_non_literal_constant),
        _ => false,
    })
}

/// Strict allowlist of operations whose domain boundaries are completely accounted
/// for by `collect_splits` and `specialize_on_cell`. Any variable-dependent partial
/// or singular function outside this allowlist causes `solve_piecewise` to decline.
fn piecewise_admissible(expr: &Expr, var: Var, angle: Angle) -> bool {
    crate::work::grow(|| {
        crate::work::checkpoint();
        if !expr.variables().contains(var) && expr.outermost_index().is_none() {
            // Constant subexpressions outside the variable's dependence are admissible
            // only if they evaluate to a finite real number (never NaN/Inf holes like `mod(7, 0)`).
            return crate::exact::value(expr, angle).is_finite();
        }
        match expr {
            Expr::Number(v) | Expr::Decimal { value: v, .. } => v.is_finite(),
            Expr::Constant(_) | Expr::Variable(_) | Expr::AngleUnit => true,
            Expr::Negate(inner) => piecewise_admissible(inner, var, angle),
            Expr::Binary { op, left, right } => {
                if matches!(op, BinaryOp::Power | BinaryOp::OddRootPower { .. })
                    && right.variables().contains(var)
                    && !left.variables().contains(var)
                    && left.outermost_index().is_none()
                    && !super::ball::prove_constant_positive_real(left, angle)
                {
                    // Variable exponent on a non-positive or unproven-positive constant
                    // base (e.g. `(-2)^x`, `sin(pi)^x`) is not admissible on real intervals.
                    return false;
                }
                matches!(
                    op,
                    BinaryOp::Add
                        | BinaryOp::Subtract
                        | BinaryOp::Multiply
                        | BinaryOp::Divide
                        | BinaryOp::Power
                        | BinaryOp::OddRootPower { .. }
                ) && piecewise_admissible(left, var, angle)
                    && piecewise_admissible(right, var, angle)
            }
            Expr::Call {
                function,
                arguments,
            } => {
                matches!(
                    function,
                    Function::Sin
                        | Function::Cos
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
                        | Function::Abs
                        | Function::Re
                        | Function::Im
                        | Function::Conj
                        | Function::Sign
                        | Function::Min
                        | Function::Max
                        | Function::Hypot
                ) && arguments
                    .iter()
                    .all(|arg| piecewise_admissible(arg, var, angle))
            }
            Expr::Factorial(_)
            | Expr::Series { .. }
            | Expr::Flow(_)
            | Expr::Index(_)
            | Expr::Imaginary => false,
        }
    })
}

fn push_split_point(points: &mut Vec<SplitPoint>, candidate: SplitPoint) -> bool {
    let normalized = if candidate.value == 0.0 {
        0.0
    } else {
        candidate.value
    };
    for existing in points.iter_mut() {
        if let (Some(a), Some(b)) = (&existing.exact_rat, &candidate.exact_rat) {
            if a == b {
                return true;
            }
            if existing.value == normalized {
                // Decline when distinct exact split points collide in f64.
                return false;
            }
        } else if existing.value == normalized {
            return true;
        }
    }
    points.push(SplitPoint {
        value: normalized,
        exact_expr: candidate.exact_expr,
        exact_rat: candidate.exact_rat,
    });
    true
}

fn push_unique_expr(list: &mut Vec<Expr>, expr: &Expr) -> bool {
    if expr.variables().is_empty() {
        return true;
    }
    if list.iter().any(|existing| existing == expr) {
        return true;
    }
    if list.len() >= MAX_SPLIT_EXPRS {
        return false;
    }
    list.push(expr.clone());
    true
}

fn has_sqrt(expr: &Expr) -> bool {
    crate::work::grow(|| match expr {
        Expr::Call {
            function: Function::Sqrt,
            ..
        } => true,
        Expr::Negate(inner) | Expr::Factorial(inner) => has_sqrt(inner),
        Expr::Binary { left, right, .. } => has_sqrt(left) || has_sqrt(right),
        Expr::Call { arguments, .. } => arguments.iter().any(has_sqrt),
        _ => false,
    })
}

fn collect_splits(expr: &Expr, var: Var, out: &mut Vec<Expr>) -> bool {
    crate::work::grow(|| {
        crate::work::checkpoint();
        match expr {
            Expr::Negate(inner) | Expr::Factorial(inner) => collect_splits(inner, var, out),
            Expr::Binary { op, left, right } => {
                if *op == BinaryOp::Divide
                    && right.variables().single() == Some(var)
                    && !push_unique_expr(out, right)
                {
                    return false;
                }
                if matches!(op, BinaryOp::Power | BinaryOp::OddRootPower { .. })
                    && left.variables().single() == Some(var)
                {
                    let nonneg_int_literal = matches!(
                        right.as_ref(),
                        Expr::Number(e) if e.is_finite() && *e >= 0.0 && e.fract() == 0.0
                    );
                    if !nonneg_int_literal && !push_unique_expr(out, left) {
                        return false;
                    }
                }
                collect_splits(left, var, out) && collect_splits(right, var, out)
            }
            Expr::Call {
                function,
                arguments,
            } => {
                let ok = match (function, arguments.as_slice()) {
                    (
                        Function::Abs
                        | Function::Sign
                        | Function::Sqrt
                        | Function::Ln
                        | Function::Log
                        | Function::Log2,
                        [u],
                    ) => push_unique_expr(out, u),
                    (Function::Log, [b, u]) => {
                        push_unique_expr(out, b)
                            && push_unique_expr(
                                out,
                                &Expr::Binary {
                                    op: BinaryOp::Subtract,
                                    left: Box::new(b.clone()),
                                    right: Box::new(Expr::Number(1.0)),
                                },
                            )
                            && push_unique_expr(out, u)
                    }
                    (Function::Asin | Function::Acos, [u]) => {
                        push_unique_expr(
                            out,
                            &Expr::Binary {
                                op: BinaryOp::Subtract,
                                left: Box::new(u.clone()),
                                right: Box::new(Expr::Number(1.0)),
                            },
                        ) && push_unique_expr(
                            out,
                            &Expr::Binary {
                                op: BinaryOp::Add,
                                left: Box::new(u.clone()),
                                right: Box::new(Expr::Number(1.0)),
                            },
                        )
                    }
                    (Function::Min | Function::Max, args) => {
                        if args.len() > 4 {
                            return false;
                        }
                        let mut all_ok = true;
                        for i in 0..args.len() {
                            for j in (i + 1)..args.len() {
                                if !push_unique_expr(
                                    out,
                                    &Expr::Binary {
                                        op: BinaryOp::Subtract,
                                        left: Box::new(args[i].clone()),
                                        right: Box::new(args[j].clone()),
                                    },
                                ) {
                                    all_ok = false;
                                    break;
                                }
                            }
                            if !all_ok {
                                break;
                            }
                        }
                        all_ok
                    }
                    _ => true,
                };
                if !ok {
                    return false;
                }
                for arg in arguments {
                    if !collect_splits(arg, var, out) {
                        return false;
                    }
                }
                true
            }
            Expr::Series { term, from, to, .. } => {
                collect_splits(term, var, out)
                    && collect_splits(from, var, out)
                    && collect_splits(to, var, out)
            }
            _ => true,
        }
    })
}

fn cell_midpoint(lo: Option<f64>, hi: Option<f64>) -> f64 {
    match (lo, hi) {
        (Some(a), Some(b)) => {
            if a.is_sign_negative() != b.is_sign_negative() {
                a * 0.5 + b * 0.5
            } else {
                (b - a).mul_add(0.5, a)
            }
        }
        (Some(a), None) => {
            let m = a + 1.0 + a.abs();
            if m.is_finite() {
                m
            } else {
                f64::MAX
            }
        }
        (None, Some(b)) => {
            let m = b - 1.0 - b.abs();
            if m.is_finite() {
                m
            } else {
                -f64::MAX
            }
        }
        (None, None) => 0.117_310_7,
    }
}

/// Evaluate each split expression at the cell midpoint to get its proven constant
/// sign across the entire open cell `(lo, hi)`.
fn cell_assumptions(
    var: Var,
    lo: Option<&SplitPoint>,
    hi: Option<&SplitPoint>,
    angle: Angle,
    split_exprs: &[Expr],
    identical_zero_splits: &[Expr],
) -> Assumptions {
    let lo_v = lo.map(|p| p.value);
    let hi_v = hi.map(|p| p.value);
    let mid = cell_midpoint(lo_v, hi_v);
    let at = Point::of(var, mid);
    let mut signs = Vec::with_capacity(split_exprs.len());
    for expr in split_exprs {
        if identical_zero_splits.iter().any(|z| z == expr) {
            continue;
        }
        if let EvalInterval::Defined(iv) = interval::evaluate_point(expr, at, angle) {
            if iv.strictly_positive() {
                signs.push((expr.clone(), SignInfo::Positive));
            } else if iv.strictly_negative() {
                signs.push((expr.clone(), SignInfo::Negative));
            }
        }
    }
    Assumptions {
        signs,
        interval: Some((var, lo_v, hi_v)),
        interval_exact: ExactInterval {
            lo: lo.and_then(|p| p.exact_rat.clone()),
            hi: hi.and_then(|p| p.exact_rat.clone()),
        },
    }
}

/// Specialize `abs`, `sign`, `min`, `max` on an open cell using the proven signs,
/// returning `None` if a strictly evaluated domain condition fails on the cell.
fn specialize_on_cell(
    expr: &Expr,
    assumptions: &Assumptions,
    identical_zero: &[Expr],
    angle: Angle,
    in_non_strict: bool,
) -> Option<Expr> {
    crate::work::grow(|| {
        crate::work::checkpoint();
        let lookup_sign = |target: &Expr| -> Option<SignInfo> {
            if identical_zero.iter().any(|z| z == target) {
                return Some(SignInfo::NonNegative); // handled via is_zero check below
            }
            assumptions
                .signs
                .iter()
                .find(|(e, _)| e == target)
                .map(|(_, s)| *s)
        };
        let is_zero_split = |target: &Expr| identical_zero.iter().any(|z| z == target);

        match expr {
            Expr::Negate(inner) => Some(Expr::Negate(Box::new(specialize_on_cell(
                inner,
                assumptions,
                identical_zero,
                angle,
                in_non_strict,
            )?))),
            Expr::Factorial(inner) => Some(Expr::Factorial(Box::new(specialize_on_cell(
                inner,
                assumptions,
                identical_zero,
                angle,
                in_non_strict,
            )?))),
            Expr::Binary { op, left, right } => {
                if *op == BinaryOp::Divide && is_zero_split(right) && !in_non_strict {
                    return None;
                }
                if matches!(op, BinaryOp::Power | BinaryOp::OddRootPower { .. }) {
                    // Respect IEEE `NaN^0 = 1` and `1^NaN = 1` non-strictness.
                    if matches!(right.as_ref(), Expr::Number(e) if *e == 0.0) {
                        return Some(Expr::Number(1.0));
                    }
                    if matches!(left.as_ref(), Expr::Number(v) if *v == 1.0) {
                        return Some(Expr::Number(1.0));
                    }
                    // Prove cell-wide undefined for `negative_base ^ non_integer_non_odd_root`
                    // (e.g. `x^(1/2)` or `x^0.5` on `x < 0`).
                    if !in_non_strict
                        && *op == BinaryOp::Power
                        && lookup_sign(left) == Some(SignInfo::Negative)
                        && right.variables().is_empty()
                    {
                        let exp_val = crate::exact::value(right, angle);
                        if exp_val.is_finite() && exp_val.fract() != 0.0 {
                            let reciprocal = 1.0 / exp_val;
                            let rounded = reciprocal.round();
                            let odd_recip =
                                (reciprocal - rounded).abs() < 1e-9 && rounded.abs() % 2.0 == 1.0;
                            if !odd_recip {
                                return None;
                            }
                        }
                    }
                    // Negative power of an identically zero split base is undefined.
                    if !in_non_strict && is_zero_split(left) && right.variables().is_empty() {
                        let exp_val = crate::exact::value(right, angle);
                        if exp_val.is_finite() && exp_val < 0.0 {
                            return None;
                        }
                    }
                }
                let l =
                    specialize_on_cell(left, assumptions, identical_zero, angle, in_non_strict)?;
                let r =
                    specialize_on_cell(right, assumptions, identical_zero, angle, in_non_strict)?;
                Some(Expr::Binary {
                    op: *op,
                    left: Box::new(l),
                    right: Box::new(r),
                })
            }
            Expr::Call {
                function,
                arguments,
            } => match (function, arguments.as_slice()) {
                (Function::Abs, [u]) => {
                    if is_zero_split(u) {
                        return Some(Expr::Number(0.0));
                    }
                    let su =
                        specialize_on_cell(u, assumptions, identical_zero, angle, in_non_strict)?;
                    match lookup_sign(u) {
                        Some(SignInfo::Positive) => Some(su),
                        Some(SignInfo::Negative) => Some(Expr::Negate(Box::new(su))),
                        _ => Some(Expr::Call {
                            function: Function::Abs,
                            arguments: vec![su],
                        }),
                    }
                }
                (Function::Sign, [u]) => {
                    if is_zero_split(u) {
                        return Some(Expr::Number(0.0));
                    }
                    match lookup_sign(u) {
                        Some(SignInfo::Positive) => Some(Expr::Number(1.0)),
                        Some(SignInfo::Negative) => Some(Expr::Number(-1.0)),
                        _ => {
                            let su = specialize_on_cell(
                                u,
                                assumptions,
                                identical_zero,
                                angle,
                                in_non_strict,
                            )?;
                            Some(Expr::Call {
                                function: Function::Sign,
                                arguments: vec![su],
                            })
                        }
                    }
                }
                (Function::Min | Function::Max, args) if args.len() >= 2 && args.len() <= 4 => {
                    let want_min = *function == Function::Min;
                    let mut best_idx = 0_usize;
                    let mut all_decided = true;
                    for j in 1..args.len() {
                        let diff_fwd = Expr::Binary {
                            op: BinaryOp::Subtract,
                            left: Box::new(args[best_idx].clone()),
                            right: Box::new(args[j].clone()),
                        };
                        let diff_rev = Expr::Binary {
                            op: BinaryOp::Subtract,
                            left: Box::new(args[j].clone()),
                            right: Box::new(args[best_idx].clone()),
                        };
                        let cmp = if is_zero_split(&diff_fwd) || is_zero_split(&diff_rev) {
                            Some(0_i8)
                        } else if let Some(s) = lookup_sign(&diff_fwd) {
                            if s.is_positive() {
                                Some(1)
                            } else if s.is_negative() {
                                Some(-1)
                            } else {
                                None
                            }
                        } else if let Some(s) = lookup_sign(&diff_rev) {
                            if s.is_positive() {
                                Some(-1)
                            } else if s.is_negative() {
                                Some(1)
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        match cmp {
                            Some(ord) => {
                                if (want_min && ord > 0) || (!want_min && ord < 0) {
                                    best_idx = j;
                                }
                            }
                            None => {
                                all_decided = false;
                                break;
                            }
                        }
                    }
                    // f64::min/max ignore NaN, so only collapse when every argument is defined on
                    // the cell.
                    if all_decided
                        && args.iter().all(|a| {
                            specialize_on_cell(a, assumptions, identical_zero, angle, false)
                                .is_some()
                        })
                    {
                        specialize_on_cell(
                            &args[best_idx],
                            assumptions,
                            identical_zero,
                            angle,
                            in_non_strict,
                        )
                    } else {
                        let mut out = Vec::with_capacity(args.len());
                        for a in args {
                            out.push(specialize_on_cell(
                                a,
                                assumptions,
                                identical_zero,
                                angle,
                                true,
                            )?);
                        }
                        Some(Expr::Call {
                            function: *function,
                            arguments: out,
                        })
                    }
                }
                (Function::Sqrt, [u]) => {
                    if !in_non_strict && lookup_sign(u) == Some(SignInfo::Negative) {
                        return None;
                    }
                    let su =
                        specialize_on_cell(u, assumptions, identical_zero, angle, in_non_strict)?;
                    Some(Expr::Call {
                        function: Function::Sqrt,
                        arguments: vec![su],
                    })
                }
                (Function::Ln | Function::Log | Function::Log2, [u]) => {
                    if !in_non_strict
                        && (is_zero_split(u) || lookup_sign(u) == Some(SignInfo::Negative))
                    {
                        return None;
                    }
                    let su =
                        specialize_on_cell(u, assumptions, identical_zero, angle, in_non_strict)?;
                    Some(Expr::Call {
                        function: *function,
                        arguments: vec![su],
                    })
                }
                (Function::Asin | Function::Acos, [u]) => {
                    let minus_one = Expr::Binary {
                        op: BinaryOp::Subtract,
                        left: Box::new(u.clone()),
                        right: Box::new(Expr::Number(1.0)),
                    };
                    let plus_one = Expr::Binary {
                        op: BinaryOp::Add,
                        left: Box::new(u.clone()),
                        right: Box::new(Expr::Number(1.0)),
                    };
                    if !in_non_strict
                        && (lookup_sign(&minus_one) == Some(SignInfo::Positive)
                            || lookup_sign(&plus_one) == Some(SignInfo::Negative))
                    {
                        return None;
                    }
                    let su =
                        specialize_on_cell(u, assumptions, identical_zero, angle, in_non_strict)?;
                    Some(Expr::Call {
                        function: *function,
                        arguments: vec![su],
                    })
                }
                _ => {
                    let mut out = Vec::with_capacity(arguments.len());
                    for a in arguments {
                        out.push(specialize_on_cell(
                            a,
                            assumptions,
                            identical_zero,
                            angle,
                            in_non_strict,
                        )?);
                    }
                    Some(Expr::Call {
                        function: *function,
                        arguments: out,
                    })
                }
            },
            _ => Some(expr.clone()),
        }
    })
}

fn classify_cell(
    statement: &Statement,
    var: Var,
    lo_pt: Option<&SplitPoint>,
    hi_pt: Option<&SplitPoint>,
    angle: Angle,
    split_exprs: &[Expr],
    identical_zero_splits: &[Expr],
) -> CellOutcome {
    let lo = lo_pt.map(|p| p.value);
    let hi = hi_pt.map(|p| p.value);
    let assumptions =
        cell_assumptions(var, lo_pt, hi_pt, angle, split_exprs, identical_zero_splits);
    let Some(spec_left) = specialize_on_cell(
        &statement.left,
        &assumptions,
        identical_zero_splits,
        angle,
        false,
    ) else {
        return CellOutcome::Undefined;
    };
    let spec_right = match &statement.right {
        Some(r) => match specialize_on_cell(r, &assumptions, identical_zero_splits, angle, false) {
            Some(sr) => Some(sr),
            None => return CellOutcome::Undefined,
        },
        None => None,
    };

    // 1. Try canonical equivalence (and connected-interval derivative proof only when
    // the specialized expressions contain no unsplit interior singularities like `tan`).
    let verdict = if equiv::has_unsplit_singularity(&spec_left, var)
        || spec_right
            .as_ref()
            .is_some_and(|r| equiv::has_unsplit_singularity(r, var))
    {
        equiv::prove_algebraic(&spec_left, spec_right.as_ref(), angle, false, &assumptions)
    } else {
        equiv::prove_on_connected_interval(
            &spec_left,
            spec_right.as_ref(),
            var,
            lo,
            hi,
            angle,
            &assumptions,
        )
    };
    match verdict {
        EquivVerdict::ProvenEqual => return CellOutcome::AllTrue,
        EquivVerdict::ProvenUnequal => return CellOutcome::AllFalse,
        EquivVerdict::EmptyDomain => return CellOutcome::Undefined,
        EquivVerdict::Inconclusive => {}
    }

    // Run exact certified rational solving only when all source::build frozen constants are exact
    // binary64; never trust Certificate::Identity here since Step 1 already ran exact equivalence.
    let spec_stmt = Statement {
        left: spec_left,
        right: spec_right,
    };
    if let Ok(Some(built)) = source::build(&spec_stmt, var, angle) {
        if !built.frozen_inexact {
            match certificate::certify_filtered(
                &built.polynomial,
                &built.guards,
                built.enclosures.as_deref(),
                built.constant_guards,
            ) {
                Certificate::Identity => return CellOutcome::Unresolved,
                Certificate::Empty => return CellOutcome::AllFalse,
                Certificate::Roots {
                    roots,
                    distinct_count,
                } if roots.len() == distinct_count => {
                    let inside: Vec<f64> = roots
                        .into_iter()
                        .map(|r| r.value)
                        .filter(|&v| lo.is_none_or(|a| v > a) && hi.is_none_or(|b| v < b))
                        .collect();
                    return if inside.is_empty() {
                        CellOutcome::AllFalse
                    } else {
                        CellOutcome::Roots(inside)
                    };
                }
                _ => {}
            }
        }
    }

    CellOutcome::Unresolved
}

/// Prove that a smooth specialized cell has NO interior roots when `h'(x)` has
/// strictly constant sign on `(lo, hi)` and an endpoint prevents any sign change.
fn try_prove_monotonic_false(
    statement: &Statement,
    var: Var,
    lo: Option<&SplitPoint>,
    hi: Option<&SplitPoint>,
    angle: Angle,
    split_exprs: &[Expr],
    identical_zero_splits: &[Expr],
) -> bool {
    let assumptions = cell_assumptions(var, lo, hi, angle, split_exprs, identical_zero_splits);
    let Some(spec_left) = specialize_on_cell(
        &statement.left,
        &assumptions,
        identical_zero_splits,
        angle,
        false,
    ) else {
        return false;
    };
    let spec_right = match &statement.right {
        Some(r) => match specialize_on_cell(r, &assumptions, identical_zero_splits, angle, false) {
            Some(sr) => Some(sr),
            None => return false,
        },
        None => None,
    };
    let spec_stmt = Statement {
        left: spec_left,
        right: spec_right,
    };
    let Some(deriv_sign) = equiv::derivative_strict_sign_on_interval(
        &spec_stmt.left,
        spec_stmt.right.as_ref(),
        var,
        angle,
        &assumptions,
    ) else {
        return false;
    };
    let endpoint_sign = |pt: &SplitPoint| -> Option<i8> {
        let pt_expr = pt.exact_expr.as_ref()?;
        // Evaluate spec_stmt (smooth branch) at pt for the one-sided limit rather than statement's
        // jump value.
        let (sl, sr) = substitute_point(&spec_stmt, var, pt_expr)?;
        let empty = Assumptions::default();
        if equiv::prove_algebraic(&sl, sr.as_ref(), angle, false, &empty)
            == EquivVerdict::ProvenEqual
        {
            return Some(0);
        }
        let zero = Expr::Number(0.0);
        let rhs = sr.as_ref().unwrap_or(&zero);
        let diff_expr = Expr::Binary {
            op: BinaryOp::Subtract,
            left: Box::new(sl),
            right: Box::new(rhs.clone()),
        };
        let zero_ball = super::ball::Ball::zero();
        match super::ball::evaluate_real(
            &diff_expr,
            &zero_ball,
            &zero_ball,
            angle,
            super::ball::PREC_FAST,
        ) {
            Ok(super::ball::BallEval::Defined(b)) => {
                if b.strictly_positive() {
                    Some(1)
                } else if b.strictly_negative() {
                    Some(-1)
                } else {
                    None
                }
            }
            _ => None,
        }
    };
    if deriv_sign.is_positive() {
        // Strictly increasing on `(lo, hi)`: if `h(lo) >= 0` then `h > 0` on `(lo, hi)`;
        // if `h(hi) <= 0` then `h < 0` on `(lo, hi)`.
        if lo.and_then(endpoint_sign).is_some_and(|s| s >= 0) {
            return true;
        }
        if hi.and_then(endpoint_sign).is_some_and(|s| s <= 0) {
            return true;
        }
    } else if deriv_sign.is_negative() {
        if lo.and_then(endpoint_sign).is_some_and(|s| s <= 0) {
            return true;
        }
        if hi.and_then(endpoint_sign).is_some_and(|s| s >= 0) {
            return true;
        }
    }
    false
}

fn substitute_point(
    statement: &Statement,
    var: Var,
    pt_expr: &Expr,
) -> Option<(Expr, Option<Expr>)> {
    let mut allowance = 40_000;
    let sl = derive::substitute_within(
        &statement.left,
        By::Axis(var),
        pt_expr,
        Substitution {
            source_depth: 0,
            destination_depth: 0,
            eliminated: None,
        },
        &mut allowance,
    )?;
    let sr = match &statement.right {
        Some(r) => Some(derive::substitute_within(
            r,
            By::Axis(var),
            pt_expr,
            Substitution {
                source_depth: 0,
                destination_depth: 0,
                eliminated: None,
            },
            &mut allowance,
        )?),
        None => None,
    };
    Some((sl, sr))
}

fn classify_point(statement: &Statement, var: Var, pt: &SplitPoint, angle: Angle) -> PointOutcome {
    let Some(pt_expr) = pt.exact_expr.as_ref() else {
        return PointOutcome::Unknown;
    };
    let Some((sl, sr)) = substitute_point(statement, var, pt_expr) else {
        return PointOutcome::Unknown;
    };
    let empty = Assumptions::default();
    match equiv::prove_algebraic(&sl, sr.as_ref(), angle, false, &empty) {
        EquivVerdict::EmptyDomain => return PointOutcome::Undefined,
        EquivVerdict::ProvenEqual => {
            // Confirm neither side is undefined in evaluation (e.g. `sqrt(-1)` already caught,
            // check `atan2`/`asin`/etc. at this exact point).
            let at = Point::of(var, pt.value);
            if matches!(
                interval::evaluate_point(&statement.left, at, angle),
                EvalInterval::Undefined
            ) || statement.right.as_ref().is_some_and(|r| {
                matches!(
                    interval::evaluate_point(r, at, angle),
                    EvalInterval::Undefined
                )
            }) {
                return PointOutcome::Undefined;
            }
            return PointOutcome::True;
        }
        EquivVerdict::ProvenUnequal => return PointOutcome::False,
        EquivVerdict::Inconclusive => {}
    }
    let zero_expr = Expr::Number(0.0);
    let rhs = sr.as_ref().unwrap_or(&zero_expr);
    match super::ball::compare_constant_real(&sl, rhs, angle) {
        super::ball::BallComparison::Undefined => PointOutcome::Undefined,
        super::ball::BallComparison::Disjoint => PointOutcome::False,
        // Never treat numerical ball agreement as a proven boundary point for `complete: true`.
        super::ball::BallComparison::AgreesTight | super::ball::BallComparison::Inconclusive => {
            PointOutcome::Unknown
        }
    }
}

fn merge_results(
    points: &[SplitPoint],
    cells: &[CellOutcome],
    point_outcomes: &[PointOutcome],
) -> Option<Solution> {
    let all_cells_undef = cells.iter().all(|c| matches!(c, CellOutcome::Undefined));
    let all_pts_undef = point_outcomes
        .iter()
        .all(|p| matches!(p, PointOutcome::Undefined));
    if all_cells_undef && all_pts_undef {
        return Some(Solution::NoValue);
    }

    let complete = !cells.iter().any(|c| matches!(c, CellOutcome::Unresolved))
        && !point_outcomes
            .iter()
            .any(|p| matches!(p, PointOutcome::Unknown));

    let any_defined = cells.iter().any(|c| !matches!(c, CellOutcome::Undefined))
        || point_outcomes
            .iter()
            .any(|p| !matches!(p, PointOutcome::Undefined));
    let all_defined_true = complete
        && any_defined
        && cells
            .iter()
            .all(|c| matches!(c, CellOutcome::AllTrue | CellOutcome::Undefined))
        && point_outcomes
            .iter()
            .all(|p| matches!(p, PointOutcome::True | PointOutcome::Undefined));
    if all_defined_true {
        return Some(Solution::EveryDefinedValue);
    }

    type Bound = Option<(f64, BoundKind)>;
    let mut regions: Vec<Region> = Vec::new();
    let mut open_interval: Option<(Bound, Bound)> = None;

    for idx in 0..cells.len() {
        let cell_lo = if idx == 0 {
            None
        } else {
            Some(points[idx - 1].value)
        };
        let cell_hi = points.get(idx).map(|p| p.value);

        match &cells[idx] {
            CellOutcome::AllTrue => {
                if let Some((cur_lo, _)) = open_interval.take() {
                    open_interval = Some((cur_lo, cell_hi.map(|v| (v, BoundKind::Open))));
                } else {
                    open_interval = Some((
                        cell_lo.map(|v| (v, BoundKind::Open)),
                        cell_hi.map(|v| (v, BoundKind::Open)),
                    ));
                }
            }
            CellOutcome::Roots(roots) => {
                if let Some((low, high)) = open_interval.take() {
                    regions.push(Region::Interval { low, high });
                }
                for &r in roots {
                    regions.push(Region::Point(if r == 0.0 { 0.0 } else { r }));
                }
            }
            CellOutcome::AllFalse | CellOutcome::Undefined | CellOutcome::Unresolved => {
                if let Some((low, high)) = open_interval.take() {
                    regions.push(Region::Interval { low, high });
                }
            }
        }

        if idx < points.len() {
            let pt_val = points[idx].value;
            let next_is_true = matches!(cells.get(idx + 1), Some(CellOutcome::AllTrue));
            match point_outcomes[idx] {
                PointOutcome::True => {
                    if let Some((cur_lo, _)) = open_interval.take() {
                        if next_is_true {
                            open_interval = Some((cur_lo, Some((pt_val, BoundKind::Closed))));
                        } else {
                            regions.push(Region::Interval {
                                low: cur_lo,
                                high: Some((pt_val, BoundKind::Closed)),
                            });
                        }
                    } else if next_is_true {
                        open_interval = Some((Some((pt_val, BoundKind::Closed)), None));
                    } else {
                        regions.push(Region::Point(if pt_val == 0.0 { 0.0 } else { pt_val }));
                    }
                }
                PointOutcome::False | PointOutcome::Undefined | PointOutcome::Unknown => {
                    if let Some((low, high)) = open_interval.take() {
                        regions.push(Region::Interval { low, high });
                    }
                }
            }
        }
    }

    if let Some((low, high)) = open_interval.take() {
        regions.push(Region::Interval { low, high });
    }

    if regions.is_empty() {
        None
    } else {
        Some(Solution::Regions { regions, complete })
    }
}
