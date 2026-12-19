//! Solves rational equations by preserving domain exclusions, counting exact roots, and refining to
//! finite binary64 rounding cells.
//! Unsupported expressions use qualified numerical search; admitted proof failures remain explicit.

mod ball;
mod certificate;
mod equiv;
mod integer;
mod interval;
mod piecewise;
mod polynomial;
mod search;
mod source;

use crate::eval::{evaluate, Angle, Point};
use crate::expr::{BinaryOp, Expr, Function, Statement, Var};

pub use piecewise::{BoundKind, Region};
pub use search::{between, from_search};

/// A proved output limit, or a genuine failure to finish the certificate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limitation {
    Resource,
    Arithmetic,
    OutsideFiniteRange,
    Collision,
    RoundedToZero,
    RoundedOnGuard,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Solution {
    /// An identity wherever the original expressions are both defined.
    EveryDefinedValue,
    /// The sides agree within rounding at every sample, without an identity proof.
    CheckedValues,
    /// No value does, and that is known rather than merely not found.
    NoValue,
    /// Certified distinct locations, with nearest-eight display truncation.
    Certified {
        values: Vec<f64>,
        multiplicities: Vec<usize>,
        total: usize,
    },
    /// A certificate or faithful scalar projection could not be completed.
    Unresolved {
        reason: Limitation,
        distinct_count: Option<usize>,
        represented_count: usize,
    },
    /// Holds on proved regions (intervals and/or isolated points) and is false
    /// elsewhere where both sides are defined.
    Regions {
        regions: Vec<Region>,
        complete: bool,
    },
    /// Holds across continuous stretches rather than isolated points (e.g. `|sin(x)| = sin(x)`).
    OnIntervals,
    Values {
        values: Vec<f64>,
        /// Whether these are provably all of them.
        complete: bool,
        searched: Option<(f64, f64)>,
        more: bool,
    },
}

/// Returns left - right (or left for a bare expression); true solutions are zeros of this
/// difference.
/// Used by the solver and implicit contours, whereas 1-variable graphing draws the two sides
/// separately.
pub fn difference(statement: &Statement, at: Point, angle: Angle) -> f64 {
    let left = evaluate(&statement.left, at, angle);
    match &statement.right {
        None => left,
        Some(right) => left - evaluate(right, at, angle),
    }
}

/// The most representatives shown, chosen by distance from zero.
const MOST_SHOWN: usize = 8;
/// Preserve the existing structural coefficient extent, before cancellation.
const MAX_DEGREE: usize = 12;

/// Solve one equation for one name, preserving a certificate once admitted.
pub fn solve(statement: &Statement, var: Var, angle: Angle) -> Solution {
    match source::build(statement, var, angle) {
        Ok(Some(built)) => {
            let _source_counts = [
                built.stats.ast_nodes,
                built.stats.ast_edges,
                built.stats.mask_visits,
                built.stats.constant_frontier_calls,
                built.stats.provenance_nodes,
            ];
            let cert = certificate::certify_filtered(
                &built.polynomial,
                &built.guards,
                built.enclosures.as_deref(),
                built.constant_guards,
            );
            // Reject spurious Identity certificates caused by source::build freezing rounded
            // constants.
            if matches!(cert, certificate::Certificate::Identity) {
                let empty = equiv::Assumptions::default();
                match equiv::prove_algebraic(
                    &statement.left,
                    statement.right.as_ref(),
                    angle,
                    false,
                    &empty,
                ) {
                    equiv::EquivVerdict::ProvenEqual => return Solution::EveryDefinedValue,
                    equiv::EquivVerdict::EmptyDomain | equiv::EquivVerdict::ProvenUnequal => {
                        return Solution::NoValue;
                    }
                    equiv::EquivVerdict::Inconclusive => {
                        if ball::check_sampled_identity_1d(
                            &statement.left,
                            statement.right.as_ref(),
                            var,
                            angle,
                            false,
                        ) == ball::SampledVerdict::Refuted
                        {
                            return search::from_search_checked(statement, var, angle);
                        }
                        return Solution::EveryDefinedValue;
                    }
                }
            }
            // Check symbolic equivalence when non-dyadic decimals cause binary64 residuals in
            // source::build.
            if !matches!(cert, certificate::Certificate::Identity)
                && (has_non_dyadic_literal(&statement.left)
                    || statement.right.as_ref().is_some_and(has_non_dyadic_literal))
                && matches!(
                    interval::prescreen_1d(&statement.left, statement.right.as_ref(), var, angle),
                    interval::PreScreen::GlobalCandidate { .. }
                )
            {
                let empty = equiv::Assumptions::default();
                if equiv::prove_algebraic(
                    &statement.left,
                    statement.right.as_ref(),
                    angle,
                    false,
                    &empty,
                ) == equiv::EquivVerdict::ProvenEqual
                {
                    return Solution::EveryDefinedValue;
                }
            }
            return certified(cert);
        }
        Err(error) => {
            return Solution::Unresolved {
                reason: match error {
                    integer::Error::Resource => Limitation::Resource,
                    integer::Error::Arithmetic => Limitation::Arithmetic,
                },
                distinct_count: None,
                represented_count: 0,
            };
        }
        Ok(None) => {}
    }
    // Check for an empty non-rational domain before admitting syntactic identity.
    if statement.right.as_ref() == Some(&statement.left) {
        if matches!(
            interval::prescreen_1d(&statement.left, statement.right.as_ref(), var, angle),
            interval::PreScreen::AllUndefined
                | interval::PreScreen::GlobalCandidate { overlapped: 0, .. }
        ) {
            if equiv::prove_global(&statement.left, statement.right.as_ref(), angle, false)
                == equiv::EquivVerdict::EmptyDomain
            {
                return Solution::NoValue;
            }
            if let Some(sol) = piecewise::solve_piecewise(statement, var, angle) {
                return sol;
            }
        }
        return Solution::EveryDefinedValue;
    }

    let left = &statement.left;
    let right = statement.right.as_ref();
    let prescreen = interval::prescreen_1d(left, right, var, angle);
    let has_splits = interval::has_splitting_construct(left)
        || right.is_some_and(interval::has_splitting_construct);
    match prescreen {
        interval::PreScreen::GlobalCandidate { .. } => {
            match equiv::prove_global(left, right, angle, false) {
                equiv::EquivVerdict::ProvenEqual => return Solution::EveryDefinedValue,
                equiv::EquivVerdict::EmptyDomain | equiv::EquivVerdict::ProvenUnequal => {
                    return Solution::NoValue;
                }
                equiv::EquivVerdict::Inconclusive => {}
            }
            if has_splits {
                if let Some(sol) = piecewise::solve_piecewise(statement, var, angle) {
                    return sol;
                }
            }
            match ball::check_sampled_identity_1d(left, right, var, angle, false) {
                ball::SampledVerdict::Confirmed => return Solution::CheckedValues,
                ball::SampledVerdict::Refuted => {
                    return search::from_search_checked(statement, var, angle);
                }
                ball::SampledVerdict::Inconclusive => {
                    let analytic = !interval::has_non_analytic_op(left)
                        && !right.is_some_and(interval::has_non_analytic_op);
                    if analytic
                        && search::holds_at_checked_values(|value| {
                            let at = Point::of(var, value);
                            (
                                evaluate(left, at, angle),
                                right.map_or(0.0, |r| evaluate(r, at, angle)),
                            )
                        })
                    {
                        return Solution::CheckedValues;
                    }
                }
            }
        }
        interval::PreScreen::PartialCandidate { .. } => {
            if let Some(sol) = piecewise::solve_piecewise(statement, var, angle) {
                return sol;
            }
        }
        interval::PreScreen::AllUndefined => {
            if equiv::prove_global(left, right, angle, false) == equiv::EquivVerdict::EmptyDomain {
                return Solution::NoValue;
            }
            if has_splits {
                if let Some(sol) = piecewise::solve_piecewise(statement, var, angle) {
                    return sol;
                }
            }
        }
        interval::PreScreen::DisagreedEverywhere { .. } => {
            // Explicit piecewise ops may agree outside the initial sample window.
            if has_explicit_region_op(left) || right.is_some_and(has_explicit_region_op) {
                if let Some(sol) = piecewise::solve_piecewise(statement, var, angle) {
                    return sol;
                }
            }
        }
    }
    search::from_search_checked(statement, var, angle)
}

/// Whether `expr` contains a finite decimal literal that is not an exact binary64 dyadic
/// (e.g. `0.1`, `1e23`), where binary64 freezing in `source::build` can introduce residuals.
fn has_non_dyadic_literal(expr: &Expr) -> bool {
    crate::work::grow(|| match expr {
        Expr::Number(value) => {
            value.is_finite()
                && *value != 0.0
                && !(value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_992.0)
                && !crate::exact::decimal(*value).is_some_and(|ratio| {
                    ratio.denominator() > 0
                        && ratio.numerator().unsigned_abs() <= (1_u128 << 53)
                        && (ratio.denominator() as u128).is_power_of_two()
                })
        }
        Expr::Negate(inner) | Expr::Factorial(inner) => has_non_dyadic_literal(inner),
        Expr::Binary { left, right, .. } => {
            has_non_dyadic_literal(left) || has_non_dyadic_literal(right)
        }
        Expr::Call { arguments, .. } => arguments.iter().any(has_non_dyadic_literal),
        _ => false,
    })
}

/// Whether `expr` explicitly contains a region-splitting function whose true
/// region might lie outside the initial pre-screen sample window.
fn has_explicit_region_op(expr: &Expr) -> bool {
    crate::work::grow(|| match expr {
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
            ) || arguments.iter().any(has_explicit_region_op)
        }
        Expr::Negate(inner) | Expr::Factorial(inner) => has_explicit_region_op(inner),
        Expr::Binary { left, right, .. } => {
            has_explicit_region_op(left) || has_explicit_region_op(right)
        }
        Expr::Series { term, from, to, .. } => {
            has_explicit_region_op(term)
                || has_explicit_region_op(from)
                || has_explicit_region_op(to)
        }
        _ => false,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConstantTruth {
    /// Symbolically proven equal.
    True,
    /// Proven unequal (interval, symbolic, or high-precision ball refutation).
    False,
    Undefined,
    /// Agrees tightly through 512-bit ball arithmetic without a symbolic proof.
    AgreesUnproven,
    Inconclusive,
}

/// Decide a 0-variable real equation using exact canonical equivalence and
/// 128/256/512-bit software ball arithmetic (no `1e-12` tolerance for plain literals).
pub(crate) fn prove_constant_real(left: &Expr, right: &Expr, angle: Angle) -> ConstantTruth {
    let simplified_left = crate::simplify::simplify(left);
    let simplified_right = crate::simplify::simplify(right);
    let left = simplified_left.as_ref().unwrap_or(left);
    let right = simplified_right.as_ref().unwrap_or(right);
    let prescreen = interval::prescreen_0d(left, Some(right), angle);
    if matches!(prescreen, interval::PreScreen::DisagreedEverywhere { .. }) {
        return ConstantTruth::False;
    }
    let empty = equiv::Assumptions::default();
    match equiv::prove_algebraic(left, Some(right), angle, false, &empty) {
        equiv::EquivVerdict::ProvenEqual => return ConstantTruth::True,
        equiv::EquivVerdict::ProvenUnequal => return ConstantTruth::False,
        equiv::EquivVerdict::EmptyDomain => return ConstantTruth::Undefined,
        equiv::EquivVerdict::Inconclusive => {}
    }
    match ball::compare_constant_real(left, right, angle) {
        ball::BallComparison::Disjoint => ConstantTruth::False,
        ball::BallComparison::AgreesTight => ConstantTruth::AgreesUnproven,
        ball::BallComparison::Undefined => ConstantTruth::Undefined,
        ball::BallComparison::Inconclusive => {
            if matches!(prescreen, interval::PreScreen::AllUndefined) {
                ConstantTruth::Undefined
            } else {
                ConstantTruth::Inconclusive
            }
        }
    }
}

/// Decide a 0-variable complex equation using complex-safe canonical equivalence
/// and 128/256/512-bit complex ball arithmetic.
pub(crate) fn prove_constant_complex(left: &Expr, right: &Expr, angle: Angle) -> ConstantTruth {
    let empty = equiv::Assumptions::default();
    match equiv::prove_algebraic(left, Some(right), angle, true, &empty) {
        equiv::EquivVerdict::ProvenEqual => return ConstantTruth::True,
        equiv::EquivVerdict::ProvenUnequal => return ConstantTruth::False,
        equiv::EquivVerdict::EmptyDomain => return ConstantTruth::Undefined,
        equiv::EquivVerdict::Inconclusive => {}
    }
    match ball::compare_constant_complex(left, right, angle) {
        ball::BallComparison::Disjoint => ConstantTruth::False,
        ball::BallComparison::AgreesTight => ConstantTruth::AgreesUnproven,
        ball::BallComparison::Undefined => ConstantTruth::Undefined,
        ball::BallComparison::Inconclusive => ConstantTruth::Inconclusive,
    }
}

/// Returns Some(true) if proven, Some(false) if ball-verified only, None otherwise.
pub(crate) fn solve_two_var_identity(
    statement: &Statement,
    angle: Angle,
    complex: bool,
) -> Option<bool> {
    let right = statement.right.as_ref()?;
    let left = &statement.left;
    if !complex {
        if left == right {
            match interval::prescreen_2d(left, Some(right), angle) {
                interval::PreScreen::AllUndefined
                | interval::PreScreen::GlobalCandidate { overlapped: 0, .. } => {
                    return (equiv::prove_global(left, Some(right), angle, false)
                        == equiv::EquivVerdict::ProvenEqual)
                        .then_some(true);
                }
                _ => return Some(true),
            }
        }
        let prescreen = interval::prescreen_2d(left, Some(right), angle);
        if !matches!(prescreen, interval::PreScreen::GlobalCandidate { .. }) {
            return None;
        }
    } else {
        if left == right {
            return (equiv::prove_global(left, Some(right), angle, true)
                != equiv::EquivVerdict::EmptyDomain)
                .then_some(true);
        }
        let mut defined = 0_usize;
        for &(xv, yv) in &[
            (0.317_482_9, 0.581_923_7),
            (-1.419_837_1, 2.318_472_9),
            (3.719_283_1, -2.618_293_7),
        ] {
            let at = Point::at(xv, yv);
            let l = crate::complex::evaluate(left, at, angle, crate::eval::SAMPLE_TERMS);
            let r = crate::complex::evaluate(right, at, angle, crate::eval::SAMPLE_TERMS);
            if l.is_nan() || r.is_nan() {
                continue;
            }
            defined += 1;
            let scale = l.norm().max(r.norm()).max(1.0);
            if l.minus(r).norm() > 1e-6 * scale {
                return None;
            }
        }
        if defined == 0 {
            return None;
        }
    }
    match equiv::prove_global(left, Some(right), angle, complex) {
        equiv::EquivVerdict::ProvenEqual => return Some(true),
        equiv::EquivVerdict::EmptyDomain | equiv::EquivVerdict::ProvenUnequal => return None,
        equiv::EquivVerdict::Inconclusive => {}
    }
    match ball::check_sampled_identity_2d(left, Some(right), angle, complex) {
        ball::SampledVerdict::Confirmed => Some(false),
        ball::SampledVerdict::Refuted | ball::SampledVerdict::Inconclusive => None,
    }
}

/// Detect 1-variable complex identities (e.g. `e^(i*x) = cos(x) + i*sin(x)`,
/// `cos(i*x) = cosh(x)`) before falling back to real-slice searching.
pub(crate) fn solve_complex_1d(statement: &Statement, var: Var, angle: Angle) -> Option<Solution> {
    let right = statement.right.as_ref()?;
    let left = &statement.left;
    if left == right {
        if equiv::prove_global(left, Some(right), angle, true) == equiv::EquivVerdict::EmptyDomain {
            return Some(Solution::NoValue);
        }
        return Some(Solution::EveryDefinedValue);
    }
    let mut defined = 0_usize;
    for &xv in &[0.317_482_9, -1.419_837_1, 3.719_283_1, -5.291_837_1] {
        let at = Point::of(var, xv);
        let l = crate::complex::evaluate(left, at, angle, crate::eval::SAMPLE_TERMS);
        let r = crate::complex::evaluate(right, at, angle, crate::eval::SAMPLE_TERMS);
        if l.is_nan() || r.is_nan() {
            continue;
        }
        defined += 1;
        let scale = l.norm().max(r.norm()).max(1.0);
        if l.minus(r).norm() > 1e-6 * scale {
            return None;
        }
    }
    if defined == 0 {
        return None;
    }
    match equiv::prove_global(left, Some(right), angle, true) {
        equiv::EquivVerdict::ProvenEqual => return Some(Solution::EveryDefinedValue),
        equiv::EquivVerdict::EmptyDomain | equiv::EquivVerdict::ProvenUnequal => {
            return Some(Solution::NoValue);
        }
        equiv::EquivVerdict::Inconclusive => {}
    }
    match ball::check_sampled_identity_1d(left, Some(right), var, angle, true) {
        ball::SampledVerdict::Confirmed => Some(Solution::CheckedValues),
        ball::SampledVerdict::Refuted | ball::SampledVerdict::Inconclusive => None,
    }
}

/// Returns exact -c0/c1 verified by equiv for degree-1 rational equations with unrounded
/// coefficients.
/// Preserves exact ANS results (3x = 1 -> 1/3) without turning rounded constants (2x = pi) into
/// false fractions.
pub(crate) fn exact_linear_root(statement: &Statement, var: Var, angle: Angle) -> Option<Expr> {
    let built = source::build(statement, var, angle).ok()??;
    if built.polynomial.degree() != Some(1) {
        return None;
    }
    let coeffs = built.polynomial.coeffs();
    if coeffs[0].bit_len().ok()? > 52 || coeffs[1].bit_len().ok()? > 52 {
        return None;
    }
    let c0 = coeffs[0].to_f64();
    let c1 = coeffs[1].to_f64();
    if !(c0.is_finite() && c1.is_finite() && c1 != 0.0) {
        return None;
    }
    let num = -c0;
    let den = c1;
    let expr = if den == 1.0 {
        Expr::Number(num)
    } else if den == -1.0 {
        Expr::Number(-num)
    } else {
        Expr::Binary {
            op: BinaryOp::Divide,
            left: Box::new(Expr::Number(num)),
            right: Box::new(Expr::Number(den)),
        }
    };
    let candidate = crate::exact::exact_rational_expr(&expr).unwrap_or(expr);
    // Verify exact substitution to reject rounded constants (e.g. 2x = pi).
    let mut allowance = 40_000;
    let sl = crate::derive::substitute_within(
        &statement.left,
        crate::derive::By::Axis(var),
        &candidate,
        crate::derive::Substitution {
            source_depth: 0,
            destination_depth: 0,
            eliminated: None,
        },
        &mut allowance,
    )?;
    let sr = match &statement.right {
        Some(r) => Some(crate::derive::substitute_within(
            r,
            crate::derive::By::Axis(var),
            &candidate,
            crate::derive::Substitution {
                source_depth: 0,
                destination_depth: 0,
                eliminated: None,
            },
            &mut allowance,
        )?),
        None => None,
    };
    let empty = equiv::Assumptions::default();
    if equiv::prove_algebraic(&sl, sr.as_ref(), angle, false, &empty)
        == equiv::EquivVerdict::ProvenEqual
    {
        Some(candidate)
    } else {
        None
    }
}

/// The full source build stays inside the opt-in measured operation. Counts
/// name AST nodes, edges, mask visits, frozen frontier calls and DAG nodes.
#[cfg(test)]
pub(crate) fn solve_measured(
    statement: &Statement,
    var: Var,
    angle: Angle,
) -> Option<(Solution, [usize; 5])> {
    match source::build(statement, var, angle) {
        Ok(Some(built)) => {
            let stats = built.stats;
            let solution = certified(certificate::certify_filtered(
                &built.polynomial,
                &built.guards,
                built.enclosures.as_deref(),
                built.constant_guards,
            ));
            Some((
                solution,
                [
                    stats.ast_nodes,
                    stats.ast_edges,
                    stats.mask_visits,
                    stats.constant_frontier_calls,
                    stats.provenance_nodes,
                ],
            ))
        }
        _ => None,
    }
}

fn certified(certificate: certificate::Certificate) -> Solution {
    use certificate::Certificate;
    match certificate {
        Certificate::Identity => Solution::EveryDefinedValue,
        Certificate::Empty => Solution::NoValue,
        Certificate::Unresolved {
            reason,
            distinct_count,
            represented_count,
        } => Solution::Unresolved {
            reason,
            distinct_count,
            represented_count,
        },
        Certificate::Roots {
            mut roots,
            distinct_count,
        } => {
            let represented_count = roots.len();
            roots.sort_by(|left, right| {
                left.value
                    .abs()
                    .total_cmp(&right.value.abs())
                    .then_with(|| left.value.total_cmp(&right.value))
            });
            roots.truncate(MOST_SHOWN);
            roots.sort_by(|left, right| left.value.total_cmp(&right.value));
            let mut values = Vec::new();
            let mut multiplicities = Vec::new();
            if values.try_reserve_exact(roots.len()).is_err()
                || multiplicities.try_reserve_exact(roots.len()).is_err()
            {
                return Solution::Unresolved {
                    reason: Limitation::Resource,
                    distinct_count: Some(distinct_count),
                    represented_count,
                };
            }
            for root in roots {
                crate::work::checkpoint();
                values.push(root.value);
                multiplicities.push(root.multiplicity);
            }
            Solution::Certified {
                values,
                multiplicities,
                total: distinct_count,
            }
        }
    }
}

fn settle(mut values: Vec<f64>) -> Vec<f64> {
    values.retain(|value| value.is_finite());
    values.sort_by(|left, right| left.partial_cmp(right).expect("finite roots"));
    values.dedup_by(|later, earlier| *later == *earlier);
    for value in &mut values {
        crate::work::checkpoint();
        if *value == 0.0 {
            *value = 0.0;
        }
    }
    values
}

/// Keeps the `most` roots nearest zero, returned in ascending order.
/// Periodic equations like sin x = 0 have no natural first root, so the origin-nearest ones are
/// shown.
fn nearest(mut values: Vec<f64>, most: usize) -> Vec<f64> {
    if values.len() > most {
        values.sort_by(|left, right| {
            left.abs()
                .partial_cmp(&right.abs())
                .expect("finite solutions")
        });
        values.truncate(most);
    }
    settle(values)
}

#[cfg(test)]
mod tests {
    use super::integer::Int;
    use super::polynomial::{Dyadic, Polynomial};
    use super::{solve, Limitation, Solution};
    use crate::eval::Angle;
    use crate::expr::Var;
    use crate::test_support::{assert_rel_le, assert_rel_lt, parse_stmt};

    pub(super) fn int(value: i64) -> Int {
        Int::from_i64(value).unwrap()
    }

    pub(super) fn pow2(power: usize) -> Int {
        int(1).shl(power).unwrap()
    }

    pub(super) fn poly(coefficients: &[i64]) -> Polynomial {
        Polynomial::new(coefficients.iter().map(|&value| int(value)).collect())
    }

    pub(super) fn dyadic(value: f64) -> Dyadic {
        Dyadic::from_f64(value).unwrap()
    }

    fn solved(input: &str) -> Solution {
        let statement = parse_stmt(input);
        let var = statement
            .variables()
            .single()
            .expect("an equation in one name");
        solve(&statement, var, Angle::Radians)
    }

    #[track_caller]
    fn values(input: &str) -> Vec<f64> {
        match solved(input) {
            Solution::Values { values, .. } | Solution::Certified { values, .. } => values,
            other => panic!("{input} answered {other:?} rather than values"),
        }
    }

    #[track_caller]
    fn certified(input: &str) -> (Vec<f64>, Vec<usize>, usize) {
        match solved(input) {
            Solution::Certified {
                values,
                multiplicities,
                total,
            } => (values, multiplicities, total),
            other => panic!("{input} answered {other:?} rather than Certified"),
        }
    }

    #[track_caller]
    fn assert_unresolved(input: &str, reason: Limitation, count: usize) {
        assert!(
            matches!(
                solved(input),
                Solution::Unresolved {
                    reason: actual,
                    distinct_count: Some(total),
                    ..
                } if actual == reason && total == count
            ),
            "{input}"
        );
    }

    fn close(left: f64, right: f64) -> bool {
        (left - right).abs() <= 1e-7 * (1.0 + right.abs())
    }

    fn has_root(roots: &[f64], expected: f64) -> bool {
        roots.iter().any(|root| close(*root, expected))
    }

    #[track_caller]
    fn assert_roots_close(input: &str, expected: &[f64]) {
        let roots = values(input);
        assert_eq!(roots.len(), expected.len(), "{input}: {roots:?}");
        for (&found, &want) in roots.iter().zip(expected) {
            assert!(close(found, want), "{input}: {found} should be {want}");
        }
    }

    #[test]
    fn repeated_nonbinary_roots_are_kept_without_spurious_neighbours() {
        for (input, expected) in [
            ("(10*x-1)^2*(x+1)=0", &[-1.0, 0.1][..]),
            ("(x-3)^2*(x+1)=0", &[-1.0, 3.0]),
            ("(x-0.1)^2*(x+1)=0", &[-1.0, 0.1]),
            ("(x-1)^2*(x+2)^2=0", &[-2.0, 1.0]),
            ("(10*x-1)^2*(x+1)+0.000001=0", &[-1.0]),
            ("(x-0.1)*(x-0.100001)*(x+1)=0", &[-1.0, 0.1, 0.100001]),
        ] {
            let (roots, _, total) = certified(input);
            assert_eq!(total, expected.len());
            assert_eq!(roots.len(), expected.len(), "{input}: {roots:?}");
            for (found, &want) in roots.into_iter().zip(expected) {
                assert!(
                    (found - want).abs() < 1e-7 * want.abs().max(1.0),
                    "{input}: {found}"
                );
            }
        }
    }

    #[test]
    fn a_small_positive_discriminant_keeps_both_distinct_roots() {
        let input = "(x-1)^2=1e-15";
        let (roots, _, total) = certified(input);
        assert_eq!((total, roots.len()), (2, 2));
        assert!(roots[0] < 1.0 && roots[1] > 1.0);
        let statement = parse_stmt(input);
        for root in roots {
            assert!(
                super::difference(
                    &statement,
                    crate::eval::Point::of(Var::X, root),
                    Angle::Radians
                )
                .abs()
                    < 1e-17
            );
        }
        assert_eq!(solved("(x-1)^2=-2^-48"), Solution::NoValue);
        for (eq, expected) in [
            (
                "(x-1)^2=2^-48",
                &[1.0 - 2.0_f64.powi(-24), 1.0 + 2.0_f64.powi(-24)][..],
            ),
            ("(x-1)^2=0", &[1.0]),
            ("x^2+6x+9=0", &[-3.0]),
            ("x^2-2x+1=0", &[1.0]),
            ("x^2=4", &[-2.0, 2.0]),
            ("x^2-2x=0", &[0.0, 2.0]),
        ] {
            assert_eq!(values(eq), expected, "{eq}");
        }
        let wide = values("x^2-1e8*x+1=0");
        assert_rel_lt(wide[0], 1e-8, 1e-14);
        assert_rel_lt(wide[1], 1e8, 1e-14);
        for exponent in [-1000, -500, 0, 500, 1000] {
            let scale = 2.0_f64.powi(exponent);
            for sign in [1.0, -1.0] {
                assert_eq!(values(&format!("({})*(x-1)^2=0", sign * scale)), vec![1.0]);
            }
        }
    }

    #[test]
    fn small_coefficients_and_nonzero_roots_are_not_discarded() {
        let large = values("1e-15*x = 1");
        assert_eq!(large, vec![1.0 / 1e-15]);
        assert_rel_le(large[0], 1e15, f64::EPSILON);
        assert_eq!(values("x = 1e-13"), vec![1e-13]);
        assert_eq!(super::settle(vec![-0.0, 0.0, 1e-13]), vec![0.0, 1e-13]);
        assert!(matches!(
            super::search::bisect(|x| x, -0.1, 0.2),
            super::search::BracketResult::ExactZero(0.0)
        ));
        assert_eq!(super::search::low_point(|x| x * x, -0.1, 0.2), 0.0);
    }

    #[test]
    fn exact_source_products_keep_underflowed_coefficients_and_wide_roots() {
        let input = "1e-200*x*1e-200=1e-200";
        let roots = values(input);
        assert_eq!(roots.len(), 1);
        assert_rel_le(roots[0], 1e200, 2.0 * f64::EPSILON);
        let statement = parse_stmt(input);
        let left = crate::eval::evaluate(
            &statement.left,
            crate::eval::Point::of(Var::X, roots[0]),
            Angle::Radians,
        );
        assert_rel_le(left, 1e-200, 2.0 * f64::EPSILON);
        assert_eq!(values("1e-200*x*1e-200=0"), vec![0.0]);
        let root = values("x^3+1e60*x+1=0");
        assert_eq!(root.len(), 1);
        assert_rel_le(root[0], -1e-60, 2.0 * f64::EPSILON);
    }

    #[test]
    fn positive_quartic_minima_are_not_existence_witnesses() {
        for epsilon in ["1e-15", "2^-48"] {
            assert_eq!(solved(&format!("(x^2-1)^2+{epsilon}=0")), Solution::NoValue);
            assert_eq!(certified(&format!("(x^2-1)^2-{epsilon}=0")).2, 4);
        }
        assert_eq!(certified("(x^2-1)^2=0"), (vec![-1.0, 1.0], vec![2, 2], 2));
        assert_eq!(certified("(10*x-1)^12=0"), (vec![0.1], vec![12], 1));
    }

    #[test]
    fn inherited_guards_survive_reciprocals_powers_and_identical_sides() {
        for input in [
            "1/(1/x)=0",
            "((x-2)^-1)^-1=0",
            "(x-1)^12/(x-1)=0",
            "x/(x-x)=x/(x-x)",
        ] {
            assert_eq!(solved(input), Solution::NoValue, "{input}");
        }
        assert_eq!(solved("(1/x)^0=1"), Solution::EveryDefinedValue);
    }

    #[test]
    fn generated_rational_derivatives_keep_exact_solver_admission() {
        assert_eq!(values("diff(atan2(x,1),x)=1"), vec![0.0]);
        assert_eq!(solved("diff(atan2(x,1),x)=0"), Solution::NoValue);
        assert_eq!(values("diff(int(t,t,0,x),x)=1"), vec![1.0]);
    }

    #[test]
    fn output_limits_preserve_counts_and_never_publish_partial_roots() {
        for (input, reason, count) in [
            ("(x-1)*(x-1-2^-54)=0", Limitation::Collision, 2),
            ("(x-1-2^-54)/(x-1)=0", Limitation::RoundedOnGuard, 1),
            ("4*x-5e-324=0", Limitation::RoundedToZero, 1),
            ("5e-324*x-1=0", Limitation::OutsideFiniteRange, 1),
        ] {
            assert_unresolved(input, reason, count);
        }
        let input = (1..=12)
            .map(|root| format!("(x-{root})"))
            .collect::<Vec<_>>()
            .join("*")
            + "=0";
        let (solution, counts) = super::solve_measured(&parse_stmt(&input), Var::X, Angle::Radians)
            .expect("an admitted rational fixture");
        let Solution::Certified {
            values,
            multiplicities,
            total,
        } = solution
        else {
            panic!("twelve distinct certified roots");
        };
        assert_eq!(values, (1..=8).map(f64::from).collect::<Vec<_>>());
        assert_eq!(multiplicities, vec![1; 8]);
        assert_eq!(total, 12);
        assert_eq!(counts[0], counts[2], "one variable-mask visit per AST node");
        assert!(counts[3] > 0 && counts[4] > 0);
    }

    #[test]
    fn sampled_agreement_is_labelled_and_scaled_to_the_two_sides() {
        assert_eq!(solved("sin(x) = sin(x)"), Solution::EveryDefinedValue);
        assert_eq!(
            solved("sin(x)^2 + cos(x)^2 = 1"),
            Solution::EveryDefinedValue
        );
        assert_eq!(
            solved("(1 - cos(x)^2)^10 = sin(x)^20"),
            Solution::CheckedValues
        );
        let roots = values("1e-10*sin(x) = 0");
        assert!(roots.contains(&0.0) && has_root(&roots, std::f64::consts::PI));
    }

    #[test]
    fn the_many_root_cap_keeps_the_roots_nearest_zero_on_both_sides() {
        for (input, step) in [
            ("sin(x) = 0", std::f64::consts::PI),
            ("sin(10*x) = 0", std::f64::consts::PI / 10.0),
        ] {
            let roots = values(input);
            assert_eq!(roots.len(), 8);
            for multiple in -3..=3 {
                assert!(
                    has_root(&roots, f64::from(multiple) * step),
                    "{input}: {roots:?}"
                );
            }
            assert!(roots.iter().all(|root| root.abs() <= 4.01 * step));
        }
    }

    #[test]
    fn a_nearby_denominator_root_is_a_distinct_place() {
        assert_eq!(values("(x-1)/(x-1.0000000001) = 0"), vec![1.0]);
        assert_eq!(solved("(x-1)/(x-1) = 0"), Solution::NoValue);
        assert_eq!(
            super::settle(vec![1.0, 1.0 + 1e-10, 1.0]),
            vec![1.0, 1.0 + 1e-10]
        );
        for scale in [1e-100, 1.0, 1e100] {
            assert_eq!(
                values(&format!("{scale}*(x-1)/(x-1.0000000001)=0")),
                vec![1.0]
            );
        }
    }

    #[test]
    fn a_linear_equation_is_solved_exactly() {
        for (input, expected) in [("x + 3 = 0", -3.0), ("2x = 7", 3.5), ("x/4 + 1 = 2", 4.0)] {
            assert_eq!(values(input), vec![expected], "{input}");
        }
        assert_eq!(certified("x + 3 = 0").2, 1);
    }

    #[test]
    fn a_quadratic_answers_both_of_its_roots_or_says_it_has_none() {
        assert_roots_close("x^2 = 4", &[-2.0, 2.0]);
        assert_eq!(
            values("x^2 - 2x + 1 = 0"),
            vec![1.0],
            "a double root is one"
        );
        assert_eq!(
            solved("x^2 + 1 = 0"),
            Solution::NoValue,
            "and one with no real root says so rather than searching for one"
        );
        assert_roots_close("x^2 - 1e8 x + 1 = 0", &[1e-8, 1e8]);
    }

    #[test]
    fn analytic_roots_are_invariant_under_a_finite_common_scale() {
        for scale in [1e-300, 1e-200, 1e-100, 1.0, 1e100, 1e200, 1e300] {
            for (polynomial, expected) in [
                ("x^2-1", Some(&[-1.0, 1.0][..])),
                ("(x-1)^2", Some(&[1.0][..])),
                ("x^2+1", None),
                ("x*(x-1)", Some(&[0.0, 1.0][..])),
            ] {
                let input = format!("{scale}*({polynomial})=0");
                if let Some(expected) = expected {
                    assert_eq!(values(&input), expected, "{input}");
                } else {
                    assert_eq!(solved(&input), Solution::NoValue, "{input}");
                }
            }
        }
    }

    #[test]
    fn an_unrepresentable_analytic_answer_is_refused() {
        assert_unresolved("1e-320*x+1=0", Limitation::OutsideFiniteRange, 1);
        // A wide coefficient span does not stop a genuine zero-root count.
        assert_eq!(solved("1e-300*x^2+1e300=0"), Solution::NoValue);
    }

    #[test]
    fn higher_polynomials_keep_their_certified_distinct_locations() {
        assert_roots_close("x^3 - x = 0", &[-1.0, 0.0, 1.0]);
        assert_roots_close("x^4 - 5x^2 + 4 = 0", &[-2.0, -1.0, 1.0, 2.0]);
        assert_roots_close("x^5 - x - 1 = 0", &[1.167_303_978_261_419]);
    }

    #[test]
    fn an_equation_true_of_everything_or_of_nothing_says_which() {
        for input in ["x + x = 2x", "2(x + 1) = 2x + 2", "sin(x) = sin(x)"] {
            assert_eq!(solved(input), Solution::EveryDefinedValue, "{input}");
        }
        assert_eq!(solved("x = x + 1"), Solution::NoValue);
    }

    #[test]
    fn an_equation_that_is_not_a_polynomial_is_searched_for_and_says_so() {
        let Solution::Values {
            values,
            complete,
            searched,
            more,
        } = solved("sin(x) = 0")
        else {
            panic!("sin(x) = 0 has solutions");
        };
        assert!(!complete, "a search never claims to have found all of them");
        let (from, to) = searched.expect("the actual walked range");
        assert!(from < 0.0 && to > 0.0 && to < 1000.0);
        assert_eq!(from, -to);
        assert!(more, "and says that there are more than it shows");
        assert!(values.contains(&0.0) && has_root(&values, std::f64::consts::PI));
        assert!(
            values.iter().all(|value| value.abs() < 20.0),
            "the ones shown are the ones nearest zero"
        );
    }

    #[test]
    fn one_polynomial_over_another_is_solved_exactly_as_well() {
        // `1/x = 3` is as ordinary a thing to type as `3x = 1`, and answering
        // it by searching the number line would both mark it approximate and
        // miss every root outside the part that was searched.
        assert_eq!(certified("1/x = 3").2, 1);
        for (input, expected) in [
            ("1/x = 3", &[1.0 / 3.0][..]),
            ("(x+1)/(x-1) = 2", &[3.0]),
            ("2/(x^2) = 8", &[-0.5, 0.5]),
            ("x^-1 = 4", &[0.25]),
            ("1/x = 0.0000001", &[1e7]),
            ("x/3 = 1", &[3.0]),
        ] {
            assert_eq!(values(input), expected, "{input}");
        }
    }

    #[test]
    fn a_place_the_equation_has_no_value_at_is_not_a_solution() {
        assert_eq!(values("(x^2 - 1)/(x + 1) = 0"), vec![1.0]);
        assert_eq!(solved("1/(x - 2) = 0"), Solution::NoValue);
    }

    #[test]
    fn a_difference_that_touches_zero_without_crossing_it_is_a_solution() {
        let quarter = values("sin(x) = 1");
        assert!(
            has_root(&quarter, std::f64::consts::FRAC_PI_2),
            "a quarter turn is where the sine is one, and {quarter:?} missed it"
        );
        assert_eq!(values("abs(x - 2) = 0"), vec![2.0]);
        assert!(has_root(&values("cos(x) = 1"), 0.0));
        assert_eq!(
            values("cos(x) = 1.000001"),
            Vec::<f64>::new(),
            "the cosine never reaches one and a millionth"
        );
    }

    #[test]
    fn a_root_too_near_zero_for_an_even_walk_is_still_found() {
        // Ten to the minus tenth sits between two neighbouring paces of any
        // walk that steps by an ordinary distance, so the walk in decades is
        // what finds it; mirrored on the left of zero and reaching outwards.
        assert_roots_close("log(x) = -10", &[1e-10]);
        assert_roots_close("ln(-x) = -20", &[-(-20.0_f64).exp()]);
        assert_roots_close("ln(x) = 20", &[std::f64::consts::E.powi(20)]);
    }

    #[test]
    fn a_search_finds_a_root_that_no_polynomial_could_have_given_it() {
        assert!(close(values("2^x = 5")[0], 5.0_f64.log2()));
        assert!(
            close(values("ln(x) = 5")[0], std::f64::consts::E.powi(5)),
            "including one far outside the part of the line a plot shows"
        );
    }

    #[test]
    fn a_pole_is_not_reported_as_a_solution() {
        assert_eq!(
            solved("1/x = 0"),
            Solution::NoValue,
            "a fraction with a number on top is never zero, which is known \
             rather than merely not found"
        );
        let tangent = values("tan(x) = 0");
        assert!(tangent.contains(&0.0));
        assert!(
            !has_root(&tangent, std::f64::consts::FRAC_PI_2),
            "the pole at a quarter turn is not a solution"
        );
    }

    #[test]
    fn a_pole_whose_two_sides_are_both_nearly_zero_is_still_a_pole() {
        // The factorial's poles at the negative whole numbers sit in a stretch
        // where every value is smaller than any number worth writing, and
        // `e^(pi x)` underflows to zero from about −240 leftwards without a root.
        for input in ["x! = 0", "gamma(x) = 0", "e^(pi*x) = 0"] {
            assert!(values(input).is_empty(), "{input}");
        }
        // An isolated underflowed zero bounded by undefined samples or
        // poles supplies no finite evidence for a root.
        for outside in [f64::INFINITY, f64::NAN] {
            let mut found = Vec::new();
            super::search::touching(
                |_| 0.0,
                (-1.0, outside),
                (0.0, 0.0),
                (1.0, outside),
                &mut found,
                0,
            );
            assert!(found.is_empty());
        }
    }

    #[test]
    fn a_polynomial_is_taken_out_of_the_tree_exactly_when_there_is_one() {
        for (inputs, admitted) in [
            (
                &["3", "x", "2x+1", "(x+1)^2", "x/2", "-x", "sin(2)*x", "1/x"][..],
                true,
            ),
            (&["sin(x)", "x!", "2^x", "x^1.5", "x^100", "x%2"][..], false),
        ] {
            for &input in inputs {
                assert_eq!(
                    super::source::build(&parse_stmt(input), Var::X, Angle::Radians)
                        .unwrap()
                        .is_some(),
                    admitted,
                    "{input}"
                );
            }
        }
        // A zero guard is admitted as an empty domain, rather than searched.
        assert_eq!(
            solve(&parse_stmt("x/0"), Var::X, Angle::Radians),
            Solution::NoValue
        );
    }

    #[test]
    fn an_equation_in_the_other_name_is_solved_for_that_name() {
        let statement = parse_stmt("2y + 4 = 0");
        assert_eq!(statement.variables().single(), Some(Var::Y));
        assert_eq!(
            solve(&statement, Var::Y, Angle::Radians),
            Solution::Certified {
                values: vec![-2.0],
                multiplicities: vec![1],
                total: 1,
            }
        );
    }

    #[test]
    fn the_angle_mode_reaches_the_solver() {
        let Solution::Values { values, .. } =
            solve(&parse_stmt("sin(x) = 0.5"), Var::X, Angle::Degrees)
        else {
            panic!("there are solutions");
        };
        assert!(
            has_root(&values, 30.0),
            "thirty degrees is where the sine is a half"
        );
    }

    #[test]
    fn trig_hyperbolic_exp_log_and_radical_identities_are_proven() {
        for input in [
            "cos(x) = sin(x + pi/2)",
            "sin(x + pi/6) = cos(x - pi/3)",
            "cos(3x) = 4 cos(x)^3 - 3 cos(x)",
            "tan(2x) = 2 tan(x) / (1 - tan(x)^2)",
            "cosh(x)^2 - sinh(x)^2 = 1",
            "2^(x + 1) = 2 * 2^x",
            "4^x = 2^(2x)",
            "e^(2 * ln(x)) = x^2",
            "ln(x^2) = 2 * ln(x)",
            "ln(x^2) = 2 * ln(abs(x))",
            "sin(x/2)^2 = (1 - cos(x)) / 2",
        ] {
            assert_eq!(
                solve(&parse_stmt(input), Var::X, Angle::Radians),
                Solution::EveryDefinedValue,
                "RAD: {input}"
            );
        }
        for input in [
            "cos(x) = sin(x + 90)",
            "sin(x + 30) = cos(x - 60)",
            "sin(x)^2 + cos(x)^2 = 1",
        ] {
            assert_eq!(
                solve(&parse_stmt(input), Var::X, Angle::Degrees),
                Solution::EveryDefinedValue,
                "DEG: {input}"
            );
        }
    }

    #[test]
    fn derivative_based_identities_are_proven() {
        for input in [
            "asin(x) + acos(x) = pi/2",
            "int(cos(t), t, 0, x) = sin(x)",
            "int(cos(t), t, pi/2, x) = sin(x) - 1",
        ] {
            assert_eq!(
                solve(&parse_stmt(input), Var::X, Angle::Radians),
                Solution::EveryDefinedValue,
                "{input}"
            );
        }
    }

    #[test]
    fn near_identities_and_empty_domains_are_never_identities() {
        for input in [
            "cos(x) = sin(x + pi/2) + 1e-15",
            "cos(x) = sin(x + 1.5707963267948966)",
            "1e-15 * sin(x) = 0",
        ] {
            let sol = solve(&parse_stmt(input), Var::X, Angle::Radians);
            assert!(
                !matches!(sol, Solution::EveryDefinedValue | Solution::CheckedValues),
                "{input} should not be an identity, got {sol:?}"
            );
        }
        for empty in [
            "1 / (sin(x)^2 + cos(x)^2 - 1) = 1 / (sin(x)^2 + cos(x)^2 - 1)",
            "sqrt(-1 - x^2) = sqrt(-1 - x^2)",
        ] {
            assert_eq!(
                solve(&parse_stmt(empty), Var::X, Angle::Radians),
                Solution::NoValue,
                "{empty}"
            );
        }
    }

    #[test]
    fn piecewise_and_partial_domain_identities_produce_exact_regions() {
        use super::{BoundKind, Region};
        assert_eq!(
            solve(&parse_stmt("abs(x) = x"), Var::X, Angle::Radians),
            Solution::Regions {
                regions: vec![Region::Interval {
                    low: Some((0.0, BoundKind::Closed)),
                    high: None,
                }],
                complete: true,
            }
        );
        assert_eq!(
            solve(&parse_stmt("sqrt(x^2) = x"), Var::X, Angle::Radians),
            Solution::Regions {
                regions: vec![Region::Interval {
                    low: Some((0.0, BoundKind::Closed)),
                    high: None,
                }],
                complete: true,
            }
        );
        assert_eq!(
            solve(
                &parse_stmt("sqrt(x^2 + 2x + 1) = x + 1"),
                Var::X,
                Angle::Radians
            ),
            Solution::Regions {
                regions: vec![Region::Interval {
                    low: Some((-1.0, BoundKind::Closed)),
                    high: None,
                }],
                complete: true,
            }
        );
        assert_eq!(
            solve(
                &parse_stmt("abs(x - 1) + abs(x + 1) = 2"),
                Var::X,
                Angle::Radians
            ),
            Solution::Regions {
                regions: vec![Region::Interval {
                    low: Some((-1.0, BoundKind::Closed)),
                    high: Some((1.0, BoundKind::Closed)),
                }],
                complete: true,
            }
        );
        assert_eq!(
            solve(&parse_stmt("max(x, 3) = x"), Var::X, Angle::Radians),
            Solution::Regions {
                regions: vec![Region::Interval {
                    low: Some((3.0, BoundKind::Closed)),
                    high: None,
                }],
                complete: true,
            }
        );
        assert_eq!(
            solve(&parse_stmt("max(x, 1000) = x"), Var::X, Angle::Radians),
            Solution::Regions {
                regions: vec![Region::Interval {
                    low: Some((1000.0, BoundKind::Closed)),
                    high: None,
                }],
                complete: true,
            }
        );
        assert_eq!(
            solve(
                &parse_stmt("atan(x) + atan(1/x) = pi/2"),
                Var::X,
                Angle::Radians
            ),
            Solution::Regions {
                regions: vec![Region::Interval {
                    low: Some((0.0, BoundKind::Open)),
                    high: None,
                }],
                complete: true,
            }
        );
        assert_eq!(
            solve(
                &parse_stmt("2 * atan(x) = asin(2x / (1 + x^2))"),
                Var::X,
                Angle::Radians
            ),
            Solution::Regions {
                regions: vec![Region::Interval {
                    low: Some((-1.0, BoundKind::Closed)),
                    high: Some((1.0, BoundKind::Closed)),
                }],
                complete: true,
            }
        );
        assert_eq!(
            solve(
                &parse_stmt("min(x, 0) + max(x, 0) = x"),
                Var::X,
                Angle::Radians
            ),
            Solution::EveryDefinedValue
        );
        assert_eq!(
            solve(
                &parse_stmt("(x - 2) * (abs(x) + x) = 0"),
                Var::X,
                Angle::Radians
            ),
            Solution::Regions {
                regions: vec![
                    Region::Interval {
                        low: None,
                        high: Some((0.0, BoundKind::Closed)),
                    },
                    Region::Point(2.0),
                ],
                complete: true,
            }
        );
    }

    #[test]
    fn periodic_piecewise_reports_intervals_without_phantom_roots() {
        assert_eq!(
            solve(&parse_stmt("abs(sin(x)) = sin(x)"), Var::X, Angle::Radians),
            Solution::OnIntervals
        );
        let exp_zero = solve(&parse_stmt("e^x = 0"), Var::X, Angle::Radians);
        assert!(
            !matches!(
                exp_zero,
                Solution::OnIntervals
                    | Solution::EveryDefinedValue
                    | Solution::CheckedValues
                    | Solution::Regions { .. }
            ),
            "e^x = 0 must not falsely report intervals, got {exp_zero:?}"
        );
    }

    #[test]
    fn fast_prescreen_rejects_ordinary_equations_without_entering_prover() {
        for input in ["sin(x) = 0.5", "cos(x) = x"] {
            let stmt = parse_stmt(input);
            assert!(
                matches!(
                    super::interval::prescreen_1d(
                        &stmt.left,
                        stmt.right.as_ref(),
                        Var::X,
                        Angle::Radians
                    ),
                    super::interval::PreScreen::DisagreedEverywhere { .. }
                ),
                "{input}"
            );
        }
        let circle = parse_stmt("x^2 + y^2 = 1");
        assert!(matches!(
            super::interval::prescreen_2d(&circle.left, circle.right.as_ref(), Angle::Radians),
            super::interval::PreScreen::DisagreedEverywhere { .. }
        ));
    }

    #[test]
    fn adversarial_soundness_regressions_are_never_misproved() {
        use super::{BoundKind, Region};
        // S1: fractional/negative-power branch points & poles split disconnected domains.
        let s1_a = solve(
            &parse_stmt("((x+1000)^2)^(1/2)*(x+1000)^(-1) = 1"),
            Var::X,
            Angle::Radians,
        );
        assert_eq!(
            s1_a,
            Solution::Regions {
                regions: vec![Region::Interval {
                    low: Some((-1000.0, BoundKind::Open)),
                    high: None,
                }],
                complete: true,
            },
            "S1a must report x > -1000, not EveryDefinedValue"
        );
        let s1_b = solve(
            &parse_stmt("((400*x^2-1)^2)^(1/2)*(400*x^2-1)^(-1) = 1"),
            Var::X,
            Angle::Radians,
        );
        assert_eq!(
            s1_b,
            Solution::Regions {
                regions: vec![
                    Region::Interval {
                        low: None,
                        high: Some((-0.05, BoundKind::Open)),
                    },
                    Region::Interval {
                        low: Some((0.05, BoundKind::Open)),
                        high: None,
                    },
                ],
                complete: true,
            },
            "S1b must report |x| > 1/20, not NoValue"
        );

        // S2: EmptyDomain at an anchor must not refute the whole interval.
        let s2_a = solve(&parse_stmt("int(t/t, t, 0, x) = x"), Var::X, Angle::Radians);
        assert!(
            !matches!(s2_a, Solution::NoValue),
            "S2a int(t/t, t, 0, x) = x must not return NoValue, got {s2_a:?}"
        );
        let s2_b = solve(
            &parse_stmt("abs(x) + atan(tan(pi*x/4)) = abs(x) + pi*x/4"),
            Var::X,
            Angle::Radians,
        );
        assert!(
            !matches!(s2_b, Solution::EveryDefinedValue),
            "S2b must not claim EveryDefinedValue across tan poles, got {s2_b:?}"
        );

        // S3: tan poles inside piecewise cells must not be proved with complete: true.
        for input in [
            "atan(tan(x)) + abs(x - 3) = x + abs(x - 3)",
            "atan(tan(x)) = min(x, 10)",
        ] {
            let sol = solve(&parse_stmt(input), Var::X, Angle::Radians);
            assert!(
                !matches!(
                    sol,
                    Solution::Regions { complete: true, .. } | Solution::EveryDefinedValue
                ),
                "S3 {input} must not claim complete regions/identity across tan poles, got {sol:?}"
            );
        }

        // S4: negative power parsed as Power(x, Negate(1)) splits at x = 0.
        for input in ["abs(x^-1) = x^-1", "sign(x^-1) = 1"] {
            assert_eq!(
                solve(&parse_stmt(input), Var::X, Angle::Radians),
                Solution::Regions {
                    regions: vec![Region::Interval {
                        low: Some((0.0, BoundKind::Open)),
                        high: None,
                    }],
                    complete: true,
                },
                "S4 {input}"
            );
        }

        // S5: undefined midpoint must not mark a whole cell Undefined; large odd powers stay sound.
        assert_eq!(
            solve(
                &parse_stmt("abs(x - 1) + x^(1/2) = x - 1 + x^(1/2)"),
                Var::X,
                Angle::Radians
            ),
            Solution::Regions {
                regions: vec![Region::Interval {
                    low: Some((1.0, BoundKind::Closed)),
                    high: None,
                }],
                complete: true,
            },
            "S5a must report x >= 1, not EveryDefinedValue"
        );
        let s5_b = solve(&parse_stmt("abs(x)^1001 = x^1001"), Var::X, Angle::Radians);
        assert!(
            !matches!(s5_b, Solution::EveryDefinedValue),
            "S5b abs(x)^1001 = x^1001 is false for x < 0, got {s5_b:?}"
        );

        // S6: nearby distinct split points must not merge within 1e-12.
        assert_eq!(
            solve(
                &parse_stmt("abs(x) + abs(x - 1e-13) = 2*x - 1e-13"),
                Var::X,
                Angle::Radians
            ),
            Solution::Regions {
                regions: vec![Region::Interval {
                    low: Some((1e-13, BoundKind::Closed)),
                    high: None,
                }],
                complete: true,
            },
            "S6 must preserve 1e-13 split point"
        );

        // S7: irrational split point abs(x - pi) = x - pi must not claim wrong open bound x > pi.
        let s7 = solve(&parse_stmt("abs(x - pi) = x - pi"), Var::X, Angle::Radians);
        assert!(
            !matches!(
                s7,
                Solution::Regions {
                    ref regions,
                    complete: true
                } if matches!(regions.as_slice(), [Region::Interval { low: Some((_, BoundKind::Open)), high: None }])
            ),
            "S7 must not claim open bound x > pi with complete:true, got {s7:?}"
        );

        // S8: >16 split expressions must decline instead of silently dropping later splits.
        let many_abs = (1..=17)
            .map(|k| format!("abs(x - {k})"))
            .collect::<Vec<_>>()
            .join(" + ");
        let s8_expr = format!("{many_abs} + (x - 5)/(x - 5) = {many_abs} + 1");
        let s8 = solve(&parse_stmt(&s8_expr), Var::X, Angle::Radians);
        assert!(
            !matches!(s8, Solution::Regions { complete: true, .. }),
            "S8 truncated splits must not claim complete:true, got {s8:?}"
        );

        // S9: odd root of negative radicand is not positive.
        let s9 = solve(
            &parse_stmt("e^(1.5 * ln(cbrt(x + 1000)^2)) = x + 1000"),
            Var::X,
            Angle::Radians,
        );
        assert!(
            !matches!(s9, Solution::EveryDefinedValue),
            "S9 is false for x < -1000, got {s9:?}"
        );

        // S10: non-strict min/max must not drop domain conditions on non-total arguments.
        for input in [
            "min(1, sqrt(x + 300)^2) = min(1, x + 300)",
            "min(1, x*x/x) = min(1, x)",
        ] {
            let sol = solve(&parse_stmt(input), Var::X, Angle::Radians);
            assert!(
                !matches!(sol, Solution::EveryDefinedValue),
                "S10 {input} must not claim EveryDefinedValue, got {sol:?}"
            );
        }

        // S11: non-strict power ^(0*x) must not leak base domain assumptions; u^0 = 1 holds.
        let s11_a = solve(
            &parse_stmt("abs(x + 300) = (x + 300) * ln(x + 300)^(0*x)"),
            Var::X,
            Angle::Radians,
        );
        assert!(
            !matches!(s11_a, Solution::EveryDefinedValue),
            "S11a must not leak ln(x+300) > 0 through ^(0*x), got {s11_a:?}"
        );
        assert_eq!(
            solve(&parse_stmt("sqrt(-1 - x^2)^0 = 1"), Var::X, Angle::Radians),
            Solution::EveryDefinedValue,
            "S11b u^0 = 1 holds everywhere"
        );

        // S12: non-dyadic decimal literals must not cause interval prescreen false refutations.
        for input in [
            "exp(x) * (1.025 - 1) = exp(x) / 40",
            "exp(x) * (1.001 - 1) = exp(x) / 1000",
        ] {
            let stmt = parse_stmt(input);
            assert!(
                matches!(
                    super::interval::prescreen_1d(
                        &stmt.left,
                        stmt.right.as_ref(),
                        Var::X,
                        Angle::Radians
                    ),
                    super::interval::PreScreen::GlobalCandidate { .. }
                ),
                "S12 prescreen must not refute {input}"
            );
            assert_eq!(
                solve(&stmt, Var::X, Angle::Radians),
                Solution::EveryDefinedValue,
                "S12 {input}"
            );
        }

        // S13: high-order flat root must not be dropped by the search noise filter.
        let flat = solve(
            &parse_stmt("cos(x) - 1 + x^2/2 - x^4/24 = 0"),
            Var::X,
            Angle::Radians,
        );
        match flat {
            Solution::Values { values, .. } | Solution::Certified { values, .. } => {
                assert!(
                    values.iter().any(|v| v.abs() < 1e-4),
                    "S13 flat root at 0 must be preserved, got {values:?}"
                );
            }
            other => panic!("S13 expected root at 0, got {other:?}"),
        }

        // Stack safety: deeply nested radicals must not overflow or hang.
        let mut nested = "x".to_owned();
        for _ in 0..80 {
            nested = format!("sqrt({nested})");
        }
        let deep_eq = format!("{nested} = {nested}");
        let _ = solve(&parse_stmt(&deep_eq), Var::X, Angle::Radians);

        // Iter-2 S1: piecewise must never cancel unsplit partial functions across holes/poles.
        for input in [
            "sign(x) + mu(x) = 1 + mu(x)",
            "abs(x) + mod(7, x - 5) = x + mod(7, x - 5)",
            "abs(3*x - 1) + mod(1, 3*x - 1) = 3*x - 1 + mod(1, 3*x - 1)",
        ] {
            let sol = solve(&parse_stmt(input), Var::X, Angle::Radians);
            assert!(
                !matches!(sol, Solution::Regions { .. } | Solution::EveryDefinedValue),
                "Iter-2 S1 {input} must not claim Regions/EveryDefinedValue, got {sol:?}"
            );
        }

        // Iter-2 S2: consistent decimal literal semantics across 1D solver & interval prescreen.
        assert_eq!(
            solve(&parse_stmt("0.1*x + 0.2*x = 0.3*x"), Var::X, Angle::Radians),
            Solution::EveryDefinedValue
        );
        assert_eq!(
            solve(
                &parse_stmt("exp(x) * (1e23 - 9.999999999999997e22) = 30000000 * exp(x)"),
                Var::X,
                Angle::Radians
            ),
            Solution::EveryDefinedValue
        );
        for non_id in ["pi*x = 3.141592653589793*x", "1.00000000000000001*x = x"] {
            let sol = solve(&parse_stmt(non_id), Var::X, Angle::Radians);
            assert!(
                !matches!(sol, Solution::EveryDefinedValue | Solution::CheckedValues),
                "Iter-2 S2 {non_id} must not claim identity, got {sol:?}"
            );
        }

        // Iter-2 S3: analytic flat equations must never falsely report OnIntervals.
        for input in ["x^13 + 1 = 1", "1 + 1e-40 * sin(x) = 1"] {
            let sol = solve(&parse_stmt(input), Var::X, Angle::Radians);
            assert!(
                !matches!(
                    sol,
                    Solution::OnIntervals | Solution::EveryDefinedValue | Solution::CheckedValues
                ),
                "Iter-2 S3 {input} must not claim OnIntervals/identity, got {sol:?}"
            );
        }

        // Iter-2 S4: deeply nested opaque kernels (sign/abs/arg/min) must stay stack-safe.
        let mut deep_sign = "x".to_owned();
        for _ in 0..400 {
            deep_sign = format!("sign({deep_sign})");
        }
        let deep_sign_eq = format!("{deep_sign} = {deep_sign} + 0");
        let _ = solve(&parse_stmt(&deep_sign_eq), Var::X, Angle::Radians);

        // Iter-2 Nit 10: complex identical sides with empty domain must return NoValue.
        let empty_complex = parse_stmt("1/0 + i*x = 1/0 + i*x");
        assert_eq!(
            super::solve_complex_1d(&empty_complex, Var::X, Angle::Radians),
            Some(Solution::NoValue)
        );

        // Iter-3 N8 & Iter-4 N3: variable exponent on non-positive or unproven-positive
        // constant base and rounded-constant identity/split cells must not claim Regions.
        for input in [
            "(-2)^x + abs(x) = (-2)^x + x",
            "sin(pi)^x + abs(x) = sin(pi)^x + x",
            "abs(x) + pi*x = x + 3.141592653589793*x",
            "abs(pi*x - 3.141592653589793*x) = 0",
            "abs(x + 9007199254740992 - 9007199254740993) = x + 9007199254740992 - 9007199254740993",
        ] {
            let sol = solve(&parse_stmt(input), Var::X, Angle::Radians);
            assert!(
                !matches!(sol, Solution::Regions { .. } | Solution::EveryDefinedValue),
                "piecewise guard {input} must not claim Regions/EveryDefinedValue, got {sol:?}"
            );
        }
        // Iter-6 S-B: inexact frozen constant subtrees (`1/3`, `2^0.5`) on the `x > 0` cell must
        // stay Unresolved (`complete: false`), never emitting spurious roots or falsely claiming
        // `complete: true` while missing `x = 1`.
        for input in [
            "(abs(x) + x) * ((1/3)*x*3*x - 2*x + 1) = 0",
            "(abs(x) + x) * (2^0.5*x*2^0.5*x - 4*x + 2) = 0",
        ] {
            let sol = solve(&parse_stmt(input), Var::X, Angle::Radians);
            assert_eq!(
                sol,
                Solution::Regions {
                    regions: vec![Region::Interval {
                        low: None,
                        high: Some((0.0, BoundKind::Closed)),
                    }],
                    complete: false,
                },
                "Iter-6 S-B {input} must prove x <= 0 with complete: false (no spurious roots or false completeness)"
            );
        }

        // Iter-5 S1: Decimal leaves must never be frozen into perturbed certificates.
        let s1a = solve(
            &parse_stmt("x + 9007199254740992 = 9007199254740993"),
            Var::X,
            Angle::Radians,
        );
        assert!(
            !matches!(s1a, Solution::NoValue)
                && !matches!(&s1a, Solution::Certified { values, .. } if values.as_slice() != [1.0]),
            "Iter-5 S1a must not claim NoValue or certify a wrong root, got {s1a:?}"
        );
        for input in [
            "9007199254740993*x - 9007199254740992*x = 1",
            "9007199254740993*x - 9007199254740992*x - 1",
            "1.00000000000000001*x = x + 1e-17",
        ] {
            let sol = solve(&parse_stmt(input), Var::X, Angle::Radians);
            assert!(
                !matches!(sol, Solution::NoValue)
                    && !matches!(&sol, Solution::Certified { values, .. } if values.as_slice() != [1.0]),
                "Iter-5 S1b/c {input} has true root x=1 and must not claim NoValue or wrong Certified root, got {sol:?}"
            );
        }
        assert!(
            !matches!(
                solve(
                    &parse_stmt("x^2 + 2*x + 1.00000000000000001 = 0"),
                    Var::X,
                    Angle::Radians
                ),
                Solution::Certified { .. }
            ),
            "Iter-5 S1d has negative discriminant and must not falsely certify -1"
        );
    }
}
