//! Counts exact distinct roots and projects them onto finite f64 rounding cells proven by endpoint
//! counts (not tolerances).
//! Projection failures preserve the exact count and publish no partial representative list.

use super::integer::{Error, Result};
use super::polynomial::{Dyadic, Endpoint, Polynomial};
use super::source::CoefficientEnclosure;
use super::Limitation;

#[derive(Debug)]
pub(super) struct Root {
    pub value: f64,
    pub multiplicity: usize,
}

#[derive(Debug)]
pub(super) enum Certificate {
    Identity,
    Empty,
    Roots {
        roots: Vec<Root>,
        distinct_count: usize,
    },
    Unresolved {
        reason: Limitation,
        distinct_count: Option<usize>,
        represented_count: usize,
    },
}

#[derive(Default)]
struct Progress {
    distinct_count: Option<usize>,
    represented_count: usize,
}

impl Progress {
    fn limited(&self, reason: Limitation) -> Certificate {
        Certificate::Unresolved {
            reason,
            distinct_count: self.distinct_count,
            represented_count: self.represented_count,
        }
    }
}

#[cfg(test)]
pub(super) fn certify(polynomial: &Polynomial, guards: &[Polynomial]) -> Certificate {
    certify_filtered(polynomial, guards, None, false)
}

pub(super) fn certify_filtered(
    polynomial: &Polynomial,
    guards: &[Polynomial],
    enclosures: Option<&[CoefficientEnclosure]>,
    constant_guards: bool,
) -> Certificate {
    let mut progress = Progress::default();
    match finish(
        polynomial,
        guards,
        enclosures,
        constant_guards,
        &mut progress,
    ) {
        Ok(certificate) => certificate,
        Err(Error::Resource) => progress.limited(Limitation::Resource),
        Err(Error::Arithmetic) => progress.limited(Limitation::Arithmetic),
    }
}

fn finish(
    polynomial: &Polynomial,
    guards: &[Polynomial],
    enclosures: Option<&[CoefficientEnclosure]>,
    constant_guards: bool,
    progress: &mut Progress,
) -> Result<Certificate> {
    // A zero original denominator empties the domain even for P == 0.
    for guard in guards {
        crate::work::checkpoint();
        if guard.is_zero() {
            return Ok(Certificate::Empty);
        }
    }
    if polynomial.is_zero() {
        return Ok(Certificate::Identity);
    }
    if polynomial.is_constant() {
        return Ok(Certificate::Empty);
    }

    // Descartes 0/1 is a proof only when neither half-line has an ambiguous
    // coefficient sign and every original domain guard is a nonzero constant.
    // Exact coefficient materialization has already happened in source.rs.
    if constant_guards && guards.iter().all(Polynomial::is_constant) {
        if let Some(filter) = enclosures.and_then(|rows| Descartes::new(polynomial, rows)) {
            progress.distinct_count = Some(filter.total);
            if filter.total == 0 {
                return Ok(Certificate::Empty);
            }
            let mut endpoint = |point: &Dyadic, bracket| filter.at(polynomial, point, bracket);
            match project(filter.total, guards, &mut endpoint, progress)? {
                Projection::Complete(mut roots) => {
                    assign_multiplicities(polynomial, None, &mut roots)?;
                    return Ok(Certificate::Roots {
                        roots,
                        distinct_count: filter.total,
                    });
                }
                Projection::Limited(reason) => return Ok(progress.limited(reason)),
                Projection::Promote => progress.represented_count = 0,
            }
        }
    }

    let mut allowed = polynomial.square_free()?;
    for guard in guards {
        crate::work::checkpoint();
        if !guard.is_constant() {
            // Q is squarefree. Each ORIGINAL guard independently removes its
            // common roots completely; a product of guards is never needed.
            let common = allowed.gcd(guard)?;
            allowed = allowed.exact_div(&common)?.canonical()?;
        }
        if allowed.is_constant() {
            progress.distinct_count = Some(0);
            return Ok(Certificate::Empty);
        }
    }
    let chain = allowed.sturm()?;
    let total = chain
        .at_infinity(false)
        .checked_sub(chain.at_infinity(true))
        .ok_or(Error::Arithmetic)?;
    progress.distinct_count = Some(total);
    if total == 0 {
        return Ok(Certificate::Empty);
    }
    let mut endpoint = |point: &Dyadic, _bracket| chain.at(point).map(Some);
    match project(total, guards, &mut endpoint, progress)? {
        Projection::Complete(mut roots) => {
            // Restrict Yun factors to the allowed squarefree polynomial. A
            // removed pole can lie in the same f64 cell as an allowed root.
            assign_multiplicities(polynomial, Some(&allowed), &mut roots)?;
            Ok(Certificate::Roots {
                roots,
                distinct_count: total,
            })
        }
        Projection::Limited(reason) => Ok(progress.limited(reason)),
        Projection::Promote => Err(Error::Arithmetic),
    }
}

// All negative finite values, one common zero, then all positive finite values.
// The maximum rank is below 2^64, so halving takes at most 64 splits per root.
const ZERO_RANK: u64 = 0x7fef_ffff_ffff_ffff;
const LAST_RANK: u64 = ZERO_RANK * 2;
const SIGN_BIT: u64 = 1_u64 << 63;

fn value_at(rank: u64) -> f64 {
    if rank < ZERO_RANK {
        f64::from_bits(SIGN_BIT | (ZERO_RANK - rank))
    } else {
        f64::from_bits(rank - ZERO_RANK)
    }
}

fn rank_of(value: f64) -> u64 {
    if value == 0.0 {
        ZERO_RANK
    } else if value < 0.0 {
        ZERO_RANK - (value.to_bits() & !SIGN_BIT)
    } else {
        ZERO_RANK + value.to_bits()
    }
}

fn even(value: f64) -> bool {
    value.to_bits() & 1 == 0
}

#[derive(Clone, Copy)]
struct Bound {
    endpoint: Endpoint,
    included: bool,
}

#[derive(Clone, Copy)]
struct Cell {
    low: u64,
    high: u64,
    lower: Bound,
    upper: Bound,
}

fn count_between(lower: Bound, upper: Bound) -> Result<usize> {
    lower
        .endpoint
        .variations
        .checked_add(usize::from(lower.included && lower.endpoint.is_root))
        .and_then(|value| value.checked_sub(upper.endpoint.variations))
        .and_then(|value| value.checked_sub(usize::from(!upper.included && upper.endpoint.is_root)))
        .ok_or(Error::Arithmetic)
}

fn push<T>(values: &mut Vec<T>, value: T) -> Result<()> {
    values.len().checked_add(1).ok_or(Error::Resource)?;
    values.try_reserve(1).map_err(|_| Error::Resource)?;
    values.push(value);
    Ok(())
}

enum Projection {
    Complete(Vec<Root>),
    Limited(Limitation),
    Promote,
}

fn project(
    total: usize,
    guards: &[Polynomial],
    endpoint: &mut impl FnMut(&Dyadic, (f64, f64)) -> Result<Option<Endpoint>>,
    progress: &mut Progress,
) -> Result<Projection> {
    let lower_point = Dyadic::from_f64(-f64::MAX)?;
    let upper_point = Dyadic::from_f64(f64::MAX)?;
    let Some(lower) = endpoint(&lower_point, (-f64::MAX, -f64::MAX))? else {
        return Ok(Projection::Promote);
    };
    let Some(upper) = endpoint(&upper_point, (f64::MAX, f64::MAX))? else {
        return Ok(Projection::Promote);
    };
    let initial = Cell {
        low: 0,
        high: LAST_RANK,
        lower: Bound {
            endpoint: lower,
            included: true,
        },
        upper: Bound {
            endpoint: upper,
            included: true,
        },
    };
    let finite = count_between(initial.lower, initial.upper)?;
    if finite > total {
        return Err(Error::Arithmetic);
    }
    if finite != total {
        return Ok(Projection::Limited(Limitation::OutsideFiniteRange));
    }
    let mut pending = Vec::new();
    push(&mut pending, initial)?;
    let mut roots = Vec::new();
    while let Some(cell) = pending.pop() {
        crate::work::checkpoint();
        let count = count_between(cell.lower, cell.upper)?;
        if count == 0 {
            continue;
        }
        if cell.low == cell.high {
            if count != 1 {
                return Ok(Projection::Limited(Limitation::Collision));
            }
            let value = value_at(cell.low);
            let point = Dyadic::from_f64(value)?;
            if value == 0.0 {
                let Some(zero) = endpoint(&point, (0.0, 0.0))? else {
                    return Ok(Projection::Promote);
                };
                if !zero.is_root {
                    return Ok(Projection::Limited(Limitation::RoundedToZero));
                }
            }
            for guard in guards {
                crate::work::checkpoint();
                if !guard.is_constant() && guard.sign_at(&point)? == 0 {
                    return Ok(Projection::Limited(Limitation::RoundedOnGuard));
                }
            }
            push(
                &mut roots,
                Root {
                    value,
                    multiplicity: 0,
                },
            )?;
            progress.represented_count = progress
                .represented_count
                .checked_add(1)
                .ok_or(Error::Resource)?;
            continue;
        }
        let middle = cell.low + (cell.high - cell.low) / 2;
        let left = value_at(middle);
        let right = value_at(middle + 1);
        let point = Dyadic::midpoint(left, right)?;
        let Some(cut) = endpoint(&point, (left, right))? else {
            return Ok(Projection::Promote);
        };
        let left_includes = even(left);
        let left_cell = Cell {
            low: cell.low,
            high: middle,
            lower: cell.lower,
            upper: Bound {
                endpoint: cut,
                included: left_includes,
            },
        };
        let right_cell = Cell {
            low: middle + 1,
            high: cell.high,
            lower: Bound {
                endpoint: cut,
                included: !left_includes,
            },
            upper: cell.upper,
        };
        let left_count = count_between(left_cell.lower, left_cell.upper)?;
        let right_count = count_between(right_cell.lower, right_cell.upper)?;
        if left_count.checked_add(right_count) != Some(count) {
            return Err(Error::Arithmetic);
        }
        // Right first means completed representatives are in numeric order.
        // The shared cut's (variation, root) record is copied, never reevaluated.
        if right_count != 0 {
            push(&mut pending, right_cell)?;
        }
        if left_count != 0 {
            push(&mut pending, left_cell)?;
        }
    }
    if roots.len() != total {
        return Err(Error::Arithmetic);
    }
    Ok(Projection::Complete(roots))
}

fn assign_multiplicities(
    original: &Polynomial,
    allowed: Option<&Polynomial>,
    roots: &mut [Root],
) -> Result<()> {
    for factor in original.yun()? {
        crate::work::checkpoint();
        let polynomial = match allowed {
            Some(allowed) => factor.polynomial.gcd(allowed)?,
            None => factor.polynomial,
        };
        if polynomial.is_constant() {
            continue;
        }
        let chain = polynomial.sturm()?;
        for root in roots.iter_mut() {
            crate::work::checkpoint();
            let rank = rank_of(root.value);
            let lower_point = if rank == 0 {
                Dyadic::from_f64(-f64::MAX)?
            } else {
                Dyadic::midpoint(value_at(rank - 1), root.value)?
            };
            let upper_point = if rank == LAST_RANK {
                Dyadic::from_f64(f64::MAX)?
            } else {
                Dyadic::midpoint(root.value, value_at(rank + 1))?
            };
            let lower = Bound {
                endpoint: chain.at(&lower_point)?,
                included: rank == 0 || even(root.value),
            };
            let upper = Bound {
                endpoint: chain.at(&upper_point)?,
                included: rank == LAST_RANK || even(root.value),
            };
            match count_between(lower, upper)? {
                0 => (),
                1 if root.multiplicity == 0 => root.multiplicity = factor.multiplicity,
                _ => return Err(Error::Arithmetic),
            }
        }
    }
    if roots.iter().any(|root| root.multiplicity == 0) {
        return Err(Error::Arithmetic);
    }
    Ok(())
}

struct Descartes<'a> {
    coefficients: &'a [CoefficientEnclosure],
    positive: usize,
    negative: usize,
    zero: bool,
    leading: i8,
    degree: usize,
    total: usize,
}

impl<'a> Descartes<'a> {
    fn new(polynomial: &Polynomial, coefficients: &'a [CoefficientEnclosure]) -> Option<Self> {
        let degree = polynomial.degree()?;
        if coefficients.len() != polynomial.coeffs().len() {
            return None;
        }
        let mut positive = 0_usize;
        let mut negative = 0_usize;
        let mut previous_positive = 0;
        let mut previous_negative = 0;
        let mut leading = 0;
        for (index, coefficient) in coefficients.iter().enumerate() {
            crate::work::checkpoint();
            let sign = if coefficient.exact_zero {
                if !polynomial.coeffs()[index].is_zero() {
                    return None;
                }
                0
            } else if coefficient.lower.is_finite()
                && coefficient.upper.is_finite()
                && coefficient.lower <= coefficient.upper
                && coefficient.lower > 0.0
            {
                1
            } else if coefficient.lower.is_finite()
                && coefficient.upper.is_finite()
                && coefficient.lower <= coefficient.upper
                && coefficient.upper < 0.0
            {
                -1
            } else {
                return None;
            };
            if sign == 0 {
                continue;
            }
            if previous_positive != 0 && previous_positive != sign {
                positive += 1;
            }
            let negative_sign = if index & 1 == 0 { sign } else { -sign };
            if previous_negative != 0 && previous_negative != negative_sign {
                negative += 1;
            }
            if positive > 1 || negative > 1 {
                return None;
            }
            previous_positive = sign;
            previous_negative = negative_sign;
            leading = sign;
        }
        if leading == 0 || coefficients[degree].exact_zero {
            return None;
        }
        let zero = polynomial.coeffs()[0].is_zero();
        Some(Self {
            coefficients,
            positive,
            negative,
            zero,
            leading,
            degree,
            total: positive + negative + usize::from(zero),
        })
    }

    fn at(
        &self,
        polynomial: &Polynomial,
        point: &Dyadic,
        bracket: (f64, f64),
    ) -> Result<Option<Endpoint>> {
        let sign = point.sign();
        let (before, is_root) = if sign == 0 {
            (self.negative + usize::from(self.zero), self.zero)
        } else if sign > 0 && self.positive == 0 {
            (self.negative + usize::from(self.zero), false)
        } else if sign < 0 && self.negative == 0 {
            (0, false)
        } else {
            let (at_sign, is_root) = match horner_sign(self.coefficients, bracket) {
                Some(sign) => (sign, false),
                None => {
                    // Exact endpoint equality is a useful witness. A merely
                    // nonzero exact sign promotes the undecidable filter to PRS.
                    if polynomial.sign_at(point)? == 0 {
                        (0, true)
                    } else {
                        return Ok(None);
                    }
                }
            };
            if sign > 0 {
                let passed = is_root || at_sign == self.leading;
                (
                    self.negative + usize::from(self.zero) + usize::from(passed),
                    is_root,
                )
            } else {
                let at_negative_infinity = if self.degree & 1 == 0 {
                    self.leading
                } else {
                    -self.leading
                };
                (
                    usize::from(is_root || at_sign != at_negative_infinity),
                    is_root,
                )
            }
        };
        Ok(Some(Endpoint {
            variations: self.total.checked_sub(before).ok_or(Error::Arithmetic)?,
            is_root,
        }))
    }
}

#[derive(Clone, Copy)]
struct Interval {
    lower: f64,
    upper: f64,
}

impl Interval {
    fn coefficient(coefficient: CoefficientEnclosure) -> Option<Self> {
        if coefficient.exact_zero {
            return Some(Self {
                lower: 0.0,
                upper: 0.0,
            });
        }
        Self::finite(coefficient.lower, coefficient.upper)
    }

    fn finite(lower: f64, upper: f64) -> Option<Self> {
        (lower.is_finite() && upper.is_finite() && lower <= upper).then_some(Self { lower, upper })
    }

    fn outward(lower: f64, upper: f64) -> Option<Self> {
        let value = Self::finite(lower, upper)?;
        Self::finite(next_down(value.lower), next_up(value.upper))
    }

    fn is_zero(&self) -> bool {
        self.lower == 0.0 && self.upper == 0.0
    }

    fn plus(self, other: Self) -> Option<Self> {
        if self.is_zero() {
            return Some(other);
        }
        if other.is_zero() {
            return Some(self);
        }
        Self::outward(self.lower + other.lower, self.upper + other.upper)
    }

    fn times(self, other: Self) -> Option<Self> {
        if self.is_zero() || other.is_zero() {
            return Some(Self {
                lower: 0.0,
                upper: 0.0,
            });
        }
        let products = [
            self.lower * other.lower,
            self.lower * other.upper,
            self.upper * other.lower,
            self.upper * other.upper,
        ];
        if products.iter().any(|value| !value.is_finite()) {
            return None;
        }
        Self::outward(
            products.iter().copied().fold(f64::INFINITY, f64::min),
            products.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        )
    }
}

fn next_up(value: f64) -> f64 {
    if value == f64::INFINITY {
        return value;
    }
    if value == 0.0 {
        return f64::from_bits(1);
    }
    f64::from_bits(if value > 0.0 {
        value.to_bits() + 1
    } else {
        value.to_bits() - 1
    })
}

fn next_down(value: f64) -> f64 {
    -next_up(-value)
}

fn horner_sign(coefficients: &[CoefficientEnclosure], bracket: (f64, f64)) -> Option<i8> {
    let mut point = Interval::finite(bracket.0, bracket.1)?;
    let reversed = point.lower > 1.0 || point.upper < -1.0;
    if reversed {
        point = Interval::outward(1.0 / point.upper, 1.0 / point.lower)?;
    }
    let mut value = Interval {
        lower: 0.0,
        upper: 0.0,
    };
    if reversed {
        for coefficient in coefficients {
            crate::work::checkpoint();
            value = value
                .times(point)?
                .plus(Interval::coefficient(*coefficient)?)?;
        }
    } else {
        for coefficient in coefficients.iter().rev() {
            crate::work::checkpoint();
            value = value
                .times(point)?
                .plus(Interval::coefficient(*coefficient)?)?;
        }
    }
    let sign = if value.lower > 0.0 {
        1
    } else if value.upper < 0.0 {
        -1
    } else {
        return None;
    };
    let negative_odd_power = reversed && bracket.1 < 0.0 && (coefficients.len() - 1) & 1 != 0;
    Some(if negative_odd_power { -sign } else { sign })
}

#[cfg(test)]
mod tests {
    use super::super::integer::Int;
    use super::super::tests::{dyadic, int, poly as polynomial, pow2 as power_of_two};
    use super::*;

    fn linear(numerator: Int, denominator: Int) -> Polynomial {
        Polynomial::new(vec![numerator.negated().unwrap(), denominator])
    }

    fn nearby_one(power: usize) -> Polynomial {
        let denominator = power_of_two(power);
        linear(denominator.add(&int(1)).unwrap(), denominator)
    }

    #[track_caller]
    fn roots(certificate: &Certificate) -> &[Root] {
        match certificate {
            Certificate::Roots {
                roots,
                distinct_count,
            } => {
                assert_eq!(roots.len(), *distinct_count);
                roots
            }
            other => panic!("expected a completed certificate, got {other:?}"),
        }
    }

    #[track_caller]
    fn single_root(p: &Polynomial, guards: &[Polynomial]) -> Root {
        match certify(p, guards) {
            Certificate::Roots {
                mut roots,
                distinct_count,
            } => {
                assert_eq!(roots.len(), distinct_count);
                assert_eq!(roots.len(), 1);
                roots.pop().unwrap()
            }
            other => panic!("expected a completed certificate, got {other:?}"),
        }
    }

    #[track_caller]
    fn root_values(certificate: &Certificate) -> Vec<f64> {
        roots(certificate).iter().map(|root| root.value).collect()
    }

    #[track_caller]
    fn limited(certificate: Certificate, expected: Limitation, count: usize) {
        match certificate {
            Certificate::Unresolved {
                reason,
                distinct_count,
                ..
            } => {
                assert_eq!(reason, expected);
                assert_eq!(distinct_count, Some(count));
            }
            other => panic!("expected a projection limitation, got {other:?}"),
        }
    }

    fn bound(endpoint: Endpoint, included: bool) -> Bound {
        Bound { endpoint, included }
    }

    #[test]
    fn endpoint_counts_distinguish_open_closed_and_owned_midpoints() {
        let chain = polynomial(&[-1, 0, 1]).sturm().unwrap();
        let left = chain.at(&dyadic(-1.0)).unwrap();
        let right = chain.at(&dyadic(1.0)).unwrap();
        assert!(left.is_root && right.is_root);
        for (lower_included, upper_included, expected) in [
            (false, false, 0),
            (true, false, 1),
            (false, true, 1),
            (true, true, 2),
        ] {
            assert_eq!(
                count_between(bound(left, lower_included), bound(right, upper_included)).unwrap(),
                expected
            );
        }
        assert_eq!(
            count_between(bound(left, true), bound(left, true)).unwrap(),
            1
        );
    }

    #[test]
    fn rank_lattice_coalesces_zero_and_orders_negative_values() {
        assert_eq!(rank_of(0.0), rank_of(-0.0));
        assert_eq!(value_at(0), -f64::MAX);
        assert_eq!(value_at(LAST_RANK), f64::MAX);
        for value in [
            -f64::MAX,
            -1.0,
            -f64::from_bits(1),
            0.0,
            f64::from_bits(1),
            1.0,
            f64::MAX,
        ] {
            assert_eq!(value_at(rank_of(value)), value);
        }
        assert_eq!(value_at(ZERO_RANK - 1), -f64::from_bits(1));
        assert_eq!(value_at(ZERO_RANK + 1), f64::from_bits(1));
    }

    #[test]
    fn exact_midpoint_ties_round_to_even_on_both_sides_of_zero() {
        let denominator = power_of_two(53);
        for (offset, expected_bits) in [(1, 1.0_f64.to_bits()), (3, 1.0_f64.to_bits() + 2)] {
            let numerator = denominator.add(&int(offset)).unwrap();
            for negative in [false, true] {
                let numerator = if negative {
                    numerator.negated().unwrap()
                } else {
                    numerator.try_clone().unwrap()
                };
                let p = linear(numerator, denominator.try_clone().unwrap());
                let root = single_root(&p, &[]);
                assert_eq!(
                    root.value.to_bits(),
                    expected_bits | if negative { SIGN_BIT } else { 0 }
                );
                assert_eq!(root.multiplicity, 1);
            }
        }
    }

    #[test]
    fn negative_leading_sign_and_repeated_zero_preserve_multiplicity() {
        let root = single_root(&polynomial(&[0, 0, 0, 0, -7]), &[]);
        assert_eq!((root.value.to_bits(), root.multiplicity), (0, 4));
        let p = polynomial(&[-2, 1, 1]).negated().unwrap();
        assert_eq!(root_values(&certify(&p, &[])), [-2.0, 1.0]);
    }

    #[test]
    fn repeated_nonbinary_root_has_one_representative_and_yun_multiplicity() {
        let root = single_root(&polynomial(&[-1, 10]).pow(3).unwrap(), &[]);
        assert_eq!((root.value, root.multiplicity), (0.1, 3));
    }

    #[test]
    fn independent_guards_remove_all_multiplicity_before_projection() {
        let pole = polynomial(&[-1, 1]);
        let p = pole.pow(11).unwrap().mul(&polynomial(&[2, 1])).unwrap();
        let root = single_root(&p, &[pole, polynomial(&[1, 0, 1])]);
        assert_eq!((root.value, root.multiplicity), (-2.0, 1));
        assert!(matches!(
            certify(&Polynomial::zero(), &[Polynomial::zero()]),
            Certificate::Empty
        ));
        assert!(matches!(
            certify(&Polynomial::zero(), &[polynomial(&[0, 1])]),
            Certificate::Identity
        ));
        assert!(matches!(
            certify(&polynomial(&[1]), &[polynomial(&[0, 1])]),
            Certificate::Empty
        ));
    }

    #[test]
    fn excluded_root_in_same_cell_does_not_steal_allowed_multiplicity() {
        // The pole root is removed exactly. The remaining root rounds to that
        // pole and must be reported as a hole, never as a missing solution.
        let p = polynomial(&[-1, 1])
            .pow(3)
            .unwrap()
            .mul(&nearby_one(54))
            .unwrap();
        limited(
            certify(&p, &[polynomial(&[-1, 1])]),
            Limitation::RoundedOnGuard,
            1,
        );
    }

    #[test]
    fn two_distinct_roots_in_one_cell_keep_exact_count_without_roots() {
        let p = polynomial(&[-1, 1]).mul(&nearby_one(54)).unwrap();
        limited(certify(&p, &[]), Limitation::Collision, 2);
        let p = p.mul(&polynomial(&[2, 1])).unwrap();
        assert!(matches!(
            certify(&p, &[]),
            Certificate::Unresolved {
                reason: Limitation::Collision,
                distinct_count: Some(3),
                represented_count: 1,
            }
        ));
    }

    #[test]
    fn nonzero_root_rounded_to_zero_is_an_explicit_limit() {
        let p = linear(int(1), power_of_two(1076));
        limited(certify(&p, &[]), Limitation::RoundedToZero, 1);
    }

    #[test]
    fn mathematical_roots_beyond_finite_range_are_not_deleted() {
        for negative in [false, true] {
            let mut numerator = power_of_two(1024);
            if negative {
                numerator = numerator.negated().unwrap();
            }
            limited(
                certify(&linear(numerator, int(1)), &[]),
                Limitation::OutsideFiniteRange,
                1,
            );
        }
        // The finite endpoints themselves belong to their outer cells.
        let endpoint = dyadic(f64::MAX);
        let p = linear(
            endpoint.numerator.shl(endpoint.exponent as usize).unwrap(),
            int(1),
        );
        assert_eq!(roots(&certify(&p, &[]))[0].value, f64::MAX);
    }

    #[test]
    fn positive_quartic_has_no_tolerance_roots() {
        // 2^200 (x^2 - 1)^2 + 1 is strictly positive, even though an f64
        // coefficient expansion would erase its positive constant residual.
        let scale = power_of_two(200);
        let p = Polynomial::new(vec![
            scale.add(&int(1)).unwrap(),
            Int::zero(),
            scale.shl(1).unwrap().negated().unwrap(),
            Int::zero(),
            scale,
        ]);
        assert!(matches!(certify(&p, &[]), Certificate::Empty));
    }

    fn enclosure(value: f64) -> CoefficientEnclosure {
        CoefficientEnclosure {
            lower: value,
            upper: value,
            exact_zero: value == 0.0,
        }
    }

    fn enclosures(values: &[f64]) -> Vec<CoefficientEnclosure> {
        values.iter().copied().map(enclosure).collect()
    }

    #[test]
    fn outward_descartes_proofs_and_ambiguous_predicates_promote_soundly() {
        let p = polynomial(&[-1, 2]);
        let coefficients = enclosures(&[-1.0, 2.0]);
        let filter = Descartes::new(&p, &coefficients).unwrap();
        assert_eq!((filter.positive, filter.negative, filter.total), (1, 0, 1));
        assert!(filter
            .at(&p, &dyadic(f64::MAX), (f64::MAX, f64::MAX))
            .unwrap()
            .is_some());
        assert!(
            filter
                .at(&p, &dyadic(0.5), (0.5, 0.5))
                .unwrap()
                .unwrap()
                .is_root
        );
        let next = f64::from_bits(0.5_f64.to_bits() + 1);
        assert!(filter
            .at(&p, &Dyadic::midpoint(0.5, next).unwrap(), (0.5, next))
            .unwrap()
            .is_none());
        assert_eq!(
            roots(&certify_filtered(&p, &[], Some(&coefficients), true))[0].value,
            0.5
        );

        let ambiguous = [
            CoefficientEnclosure {
                lower: -1.0,
                upper: 1.0,
                exact_zero: false,
            },
            enclosure(2.0),
        ];
        assert!(Descartes::new(&p, &ambiguous).is_none());
        assert_eq!(
            roots(&certify_filtered(&p, &[], Some(&ambiguous), true))[0].value,
            0.5
        );
        let positive = polynomial(&[1, 0, 1]);
        assert!(matches!(
            certify_filtered(&positive, &[], Some(&enclosures(&[1.0, 0.0, 1.0])), true),
            Certificate::Empty
        ));
    }

    #[test]
    fn half_line_filters_count_negative_zero_and_positive_roots_together() {
        let p = polynomial(&[0, -2, 1, 1]);
        let coefficients = enclosures(&[0.0, -2.0, 1.0, 1.0]);
        let filter = Descartes::new(&p, &coefficients).unwrap();
        assert_eq!(filter.total, 3);
        for (value, variations, is_root) in [
            (-3.0, 3, false),
            (-2.0, 2, true),
            (-1.0, 2, false),
            (0.0, 1, true),
            (0.5, 1, false),
            (1.0, 0, true),
            (2.0, 0, false),
        ] {
            assert_eq!(
                filter.at(&p, &dyadic(value), (value, value)).unwrap(),
                Some(Endpoint {
                    variations,
                    is_root
                })
            );
        }
        assert_eq!(
            root_values(&certify_filtered(&p, &[], Some(&coefficients), true)),
            [-2.0, 0.0, 1.0]
        );
    }
}
