//! Uses the argument principle with Newton's method on f (zeros) or 1/f (poles); rational
//! expressions separate numerator/denominator counts ([`plan`]) so co-located zeros and poles don't
//! cancel, subdividing cells when needed ([`search`]).

mod plan;
mod search;

pub use search::{DomainSearch, Located, Outcome, Unsettled};

use std::f64::consts::PI;

use crate::complex::Complex;
use crate::format;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Found {
    pub at: Complex,
    pub pole: bool,
}

impl Found {
    /// Where it is, written down: a part that is only what is left of
    /// rounding — the imaginary part of a zero on the real line, found to
    /// within a trillionth — is written as the nought it is.
    pub fn written(&self) -> String {
        self.written_with(format::complex)
    }

    pub fn copied(&self) -> String {
        self.written_with(format::copied_complex)
    }

    fn written_with(&self, complex: fn(f64, f64) -> String) -> String {
        let size = self.at.norm().max(1.0);
        let tidy = |part: f64| {
            if part.abs() <= 1e-12 * size {
                0.0
            } else {
                part
            }
        };
        complex(tidy(self.at.re), tidy(self.at.im))
    }
}

/// The most that are looked for: a rectangle may hold any number, as one
/// around nought holds of `sin(1/z)`.
pub const MOST: usize = 64;

/// Fractional cell offset keeping grid lines off axes and integers, where zeros break winding
/// counts.
const OFFSET: (f64, f64) = (0.381_966, 0.271_828);

/// How far the value may turn between two points of a cell's edge and still
/// be taken to have turned the short way round.
const SHORT_TURN: f64 = PI / 3.0;

const HALVINGS: u32 = 6;

const STEPS: usize = 80;

#[cfg(test)]
pub fn zeros_and_poles(
    f: &dyn Fn(Complex) -> Complex,
    low: (f64, f64),
    high: (f64, f64),
    cells: (usize, usize),
) -> Vec<Found> {
    let mut search = DomainSearch::general(low, high, cells);
    search.advance(f, &mut || true);
    search.found().into_iter().map(|one| one.found).collect()
}

/// Newton's method a step at a time, so that a search can stop between
/// any two of its steps and carry on from there.
#[derive(Clone, Copy, Debug)]
struct Newton {
    start: Complex,
    z: Complex,
    last: f64,
    steps: usize,
}

enum Polished {
    Going,
    Settled(Complex),
    Failed,
}

impl Newton {
    const fn from(start: Complex) -> Self {
        Self {
            start,
            z: start,
            last: f64::INFINITY,
            steps: 0,
        }
    }

    fn step(&mut self, g: &dyn Fn(Complex) -> Complex, scale: f64) -> Polished {
        crate::work::checkpoint();
        if self.steps == STEPS {
            // Rounding may keep the last digit moving; a step that small has
            // settled all the same.
            return if self.last <= 1e-9 * scale {
                Polished::Settled(self.z)
            } else {
                Polished::Failed
            };
        }
        self.steps += 1;
        let across = scale * 1e-6;
        let value = g(self.z);
        if value == Complex::ZERO {
            return Polished::Settled(self.z);
        }
        // For a function of `z` alone the slope along the real direction is
        // its derivative.
        let slope = g(self.z.plus(Complex::real(across)))
            .minus(g(self.z.minus(Complex::real(across))))
            .scaled(0.5 / across);
        let step = value.divided_by(slope);
        if !(step.re.is_finite() && step.im.is_finite()) {
            return Polished::Failed;
        }
        self.z = self.z.minus(step);
        self.last = step.norm();
        if self.last <= 4.0 * f64::EPSILON * self.z.norm().max(scale) {
            return Polished::Settled(self.z);
        }
        if self.z.minus(self.start).norm() > 4.0 * scale {
            return Polished::Failed;
        }
        Polished::Going
    }
}

#[cfg(test)]
mod tests {
    use super::{zeros_and_poles, DomainSearch, Found, Located, Outcome, Unsettled};
    use crate::complex::Complex;
    use crate::eval::{Angle, Point, SAMPLE_TERMS};
    use crate::expr::Statement;
    use crate::test_support::{assert_cancelled, c, parse_stmt};
    use crate::zeta::zeta;

    fn line(input: &str) -> (Statement, impl Fn(Complex) -> Complex + '_) {
        let statement = parse_stmt(input);
        let copy = parse_stmt(input);
        (statement, move |z| {
            let at = Point::at(z.re, z.im);
            let left = crate::complex::evaluate(&copy.left, at, Angle::Radians, SAMPLE_TERMS);
            copy.right.as_ref().map_or(left, |right| {
                left.minus(crate::complex::evaluate(
                    right,
                    at,
                    Angle::Radians,
                    SAMPLE_TERMS,
                ))
            })
        })
    }

    fn start_search(
        statement: &Statement,
        low: (f64, f64),
        high: (f64, f64),
        cells: (usize, usize),
    ) -> DomainSearch {
        DomainSearch::new(
            Some((&statement.left, statement.right.as_ref())),
            Angle::Radians,
            low,
            high,
            cells,
        )
    }

    fn searched(
        input: &str,
        low: (f64, f64),
        high: (f64, f64),
        cells: (usize, usize),
    ) -> (Vec<Located>, Outcome) {
        let (statement, f) = line(input);
        let mut search = start_search(&statement, low, high, cells);
        assert!(search.advance(&f, &mut || true));
        (search.found(), search.outcome())
    }

    fn found(located: &[Located]) -> Vec<Found> {
        located.iter().map(|one| one.found).collect()
    }

    fn found_4x4(input: &str) -> (Vec<Found>, Outcome) {
        let (located, outcome) = searched(input, LOW, HIGH, (4, 4));
        (found(&located), outcome)
    }

    fn places(found: &[Found]) -> Vec<(f64, f64, bool)> {
        found
            .iter()
            .map(|one| (one.at.re, one.at.im, one.pole))
            .collect()
    }

    fn near(found: &[Found], re: f64, im: f64, pole: bool, within: f64) -> bool {
        found
            .iter()
            .any(|one| one.pole == pole && one.at.minus(c(re, im)).norm() <= within)
    }

    #[track_caller]
    fn assert_near(found: &[Found], re: f64, im: f64, pole: bool, within: f64) {
        assert!(
            near(found, re, im, pole, within),
            "expected ({re}, {im}, pole={pole}) in {:?}",
            places(found)
        );
    }

    #[track_caller]
    fn assert_not_near(found: &[Found], re: f64, im: f64, pole: bool, within: f64) {
        assert!(
            !near(found, re, im, pole, within),
            "unexpected ({re}, {im}, pole={pole}) in {:?}",
            places(found)
        );
    }

    #[test]
    fn the_zeros_and_poles_of_a_rational_function_are_found() {
        let f = |z: Complex| {
            z.times(z)
                .plus(Complex::ONE)
                .divided_by(z.minus(Complex::ONE))
        };
        let found = zeros_and_poles(&f, LOW, HIGH, (16, 16));
        assert_eq!(found.len(), 3, "{:?}", places(&found));
        assert_near(&found, 0.0, 1.0, false, 1e-14);
        assert_near(&found, 0.0, -1.0, false, 1e-14);
        assert_near(&found, 1.0, 0.0, true, 1e-14);
    }

    #[test]
    fn two_zeros_in_one_cell_are_both_found_and_a_double_one_once() {
        let pair = |z: Complex| {
            z.minus(Complex::real(0.1))
                .times(z.plus(Complex::real(0.1)))
        };
        let found = zeros_and_poles(&pair, LOW, HIGH, (4, 4));
        assert_eq!(found.len(), 2, "{:?}", places(&found));
        assert_near(&found, 0.1, 0.0, false, 1e-14);
        assert_near(&found, -0.1, 0.0, false, 1e-14);
        let double = |z: Complex| z.times(z);
        let found = zeros_and_poles(&double, LOW, HIGH, (8, 8));
        assert_eq!(found.len(), 1, "{:?}", places(&found));
        assert_near(&found, 0.0, 0.0, false, 1e-12);
    }

    #[test]
    fn zeros_on_the_axes_and_whole_numbers_are_not_lost_between_cells() {
        let sine = |z: Complex| c(z.re.sin() * z.im.cosh(), z.re.cos() * z.im.sinh());
        let found = zeros_and_poles(&sine, (-7.0, -1.0), (7.0, 1.0), (28, 4));
        let expected: Vec<f64> = (-2..=2)
            .map(|k| f64::from(k) * std::f64::consts::PI)
            .collect();
        assert_eq!(found.len(), expected.len(), "{:?}", places(&found));
        for (one, place) in found.iter().zip(expected) {
            assert!(
                (one.at.re - place).abs() < 1e-14 && one.at.im.abs() < 1e-14,
                "{one:?}"
            );
        }
    }

    #[test]
    fn the_first_zeros_of_zeta_on_the_critical_line_are_read_off() {
        // ζ(1/2 + iz) lays the critical line along the real axis.
        let f = |z: Complex| zeta(c(0.5 - z.im, z.re), &mut 1_000_000);
        // Short of z = 2.5i, which is the trivial zero at s = −2.
        let found = zeros_and_poles(&f, (-1.0, -2.0), (30.0, 2.0), (62, 8));
        assert_near(&found, 0.0, -0.5, true, 1e-12);
        let zeros: Vec<f64> = found
            .iter()
            .filter(|one| !one.pole)
            .map(|one| one.at.re)
            .collect();
        let known = [
            14.134_725_141_734_694,
            21.022_039_638_771_555,
            25.010_857_580_145_69,
        ];
        assert_eq!(zeros.len(), known.len(), "{:?}", places(&found));
        for (zero, known) in zeros.iter().zip(known) {
            assert!((zero - known).abs() < 1e-12, "{zero} against {known}");
        }
        assert!(found.iter().all(|one| one.at.im.abs() < 1e-12 || one.pole));
    }

    #[test]
    fn nothing_is_found_where_there_is_nothing() {
        assert!(zeros_and_poles(&Complex::exp, (-3.0, -3.0), (3.0, 3.0), (12, 12)).is_empty());
        let nowhere = |_: Complex| c(f64::NAN, 0.0);
        assert!(zeros_and_poles(&nowhere, (-3.0, -3.0), (3.0, 3.0), (12, 12)).is_empty());
    }

    // The offset grid of a four by four search of (−2, −2)–(2, 2) puts one
    // cell over x from −0.618 to 0.382 and y from −0.728 to 0.272: every
    // case below crowds what it has into that one cell.
    const LOW: (f64, f64) = (-2.0, -2.0);
    const HIGH: (f64, f64) = (2.0, 2.0);

    #[test]
    fn a_zero_and_a_pole_in_one_cell_are_both_found() {
        for (input, zero, pole) in [
            ("(z-0.1)/(z+0.1)", 0.1, -0.1),
            ("z/(z-0.01)", 0.0, 0.01),
            ("z/(z-0.1) = 2", 0.2, 0.1),
        ] {
            let (found, outcome) = found_4x4(input);
            assert_near(&found, zero, 0.0, false, 1e-12);
            assert_near(&found, pole, 0.0, true, 1e-12);
            assert_eq!(found.len(), 2, "{input}: {:?}", places(&found));
            assert_eq!(outcome, Outcome::ApproximateDone, "{input}");
        }
        // The turning of the value as a whole cancels, and finds neither.
        let (_, f) = line("(z-0.1)/(z+0.1)");
        assert!(zeros_and_poles(&f, LOW, HIGH, (4, 4)).is_empty());
    }

    #[test]
    fn a_pole_where_the_line_has_no_value_at_all_is_still_found() {
        // At each of these poles the line's complex division by nought has
        // no value, not even an infinite one: the pole is checked from
        // beside it.
        for (input, zero, pole) in [
            ("z/(z-i)", (0.0, 0.0), (0.0, 1.0)),
            ("(z+0.3)/(z-0.5-0.5i)^3", (-0.3, 0.0), (0.5, 0.5)),
            ("(z-1)/((z-0.25+0.75i)^2*(z+1))", (1.0, 0.0), (0.25, -0.75)),
        ] {
            let (found, outcome) = found_4x4(input);
            assert_near(&found, zero.0, zero.1, false, 1e-12);
            assert_near(&found, pole.0, pole.1, true, 1e-9);
            assert_eq!(outcome, Outcome::ApproximateDone, "{input}");
        }
    }

    #[test]
    fn the_fewer_kind_in_a_cell_is_found_beside_the_more() {
        let (found, _) = found_4x4("(z-0.1)*(z+0.1)/(z-0.05i)");
        assert_eq!(found.len(), 3, "{:?}", places(&found));
        assert_near(&found, 0.1, 0.0, false, 1e-12);
        assert_near(&found, -0.1, 0.0, false, 1e-12);
        assert_near(&found, 0.0, 0.05, true, 1e-12);
    }

    #[test]
    fn six_zeros_or_six_poles_in_one_cell_are_all_found() {
        let roots: Vec<(f64, f64)> = (0..6)
            .map(|k| {
                let angle = f64::from(k) * std::f64::consts::PI / 3.0;
                (0.2 * angle.cos(), 0.2 * angle.sin())
            })
            .collect();
        for (input, pole) in [("z^6 - 0.2^6", false), ("1/(z^6 - 0.2^6)", true)] {
            let (found, outcome) = found_4x4(input);
            assert_eq!(found.len(), 6, "{input}: {:?}", places(&found));
            for &(re, im) in &roots {
                assert_near(&found, re, im, pole, 1e-12);
            }
            assert_eq!(outcome, Outcome::ApproximateDone, "{input}");
        }
        // An endpoint phase difference can hide whole turns even along
        // edges far from these roots. Such edges must not give empty cells
        // a positive count that later refinement cannot conserve.
        let (outside, outcome) = searched("z^6 - 0.2^6", LOW, (2.0, -0.5), (4, 2));
        assert!(outside.is_empty(), "{:?}", places(&found(&outside)));
        assert_eq!(outcome, Outcome::ApproximateDone);
        // A sixth power less a constant is no whole power: it is searched as
        // six, cutting its cell as often as that takes.
        let (found, _) = found_4x4("(z+.0708204+.1369032i)^6+4.6656e-8");
        assert_eq!(found.len(), 6, "{:?}", places(&found));
    }

    #[test]
    fn a_whole_power_is_one_location_and_a_cancelled_factor_a_hole() {
        let (once, outcome) = found_4x4("(z-0.3)^2");
        assert_eq!(once.len(), 1, "{:?}", places(&once));
        assert_near(&once, 0.3, 0.0, false, 1e-12);
        assert_eq!(outcome, Outcome::ApproximateDone);
        let (found_here, outcome) = found_4x4("5*((z+0.25i)^3)^2/(z-0.1)^4");
        assert_eq!(found_here.len(), 2, "{:?}", places(&found_here));
        assert_near(&found_here, 0.0, -0.25, false, 1e-12);
        assert_near(&found_here, 0.1, 0.0, true, 1e-12);
        assert_eq!(outcome, Outcome::ApproximateDone);
        // Where a shared factor cancels the line has no value: neither a zero
        // nor a pole is there, nor is the hole one.
        for input in ["(z-0.3)/(z-0.3)", "(z-0.3)^2/(z-0.3)", "z*(z-0.3)/(z-0.3)"] {
            let (found, outcome) = found_4x4(input);
            assert_not_near(&found, 0.3, 0.0, false, 1e-6);
            assert_not_near(&found, 0.3, 0.0, true, 1e-6);
            assert_eq!(outcome, Outcome::ApproximateDone, "{input}");
        }
        let (left, _) = found_4x4("z*(z-0.3)/(z-0.3)");
        assert_eq!(left.len(), 1, "{:?}", places(&left));
        assert_near(&left, 0.0, 0.0, false, 1e-12);
    }

    #[test]
    fn a_line_nought_everywhere_has_no_zeros_standing_alone() {
        // Not every such line is known to be nought, but one written as the
        // same thing twice is.
        let (statement, f) = line("z^2 - z^2");
        let mut search = start_search(&statement, LOW, HIGH, (4, 4));
        assert!(search.advance(&f, &mut || true));
        assert!(search.non_isolated());
        assert!(search.found().is_empty());
    }

    #[test]
    fn the_search_stops_at_the_most_it_shows_and_says_so() {
        let (located, outcome) = searched("z^100 - 0.5", LOW, HIGH, (16, 16));
        assert_eq!(located.len(), super::MOST);
        assert_eq!(outcome, Outcome::Limited64);
    }

    #[test]
    fn a_search_resumed_a_step_at_a_time_finds_what_one_run_does() {
        let input = "(z^6 - 0.2^6)*(z-1.1)/((z-0.1i)*(z+0.7-0.4i))";
        let (whole, outcome) = searched(input, LOW, HIGH, (8, 8));
        let (statement, f) = line(input);
        let mut search = start_search(&statement, LOW, HIGH, (8, 8));
        let mut slices = 0;
        let mut seen: Vec<Located> = Vec::new();
        while !search.advance(&f, &mut || false) {
            slices += 1;
            assert_eq!(search.outcome(), Outcome::Pending);
            // What was found keeps its name as more is found.
            let now = search.found();
            for one in &seen {
                assert!(now.contains(one), "{one:?} went missing");
            }
            seen = now;
        }
        assert!(slices > 100, "one step a slice: {slices}");
        assert_eq!(search.found(), whole);
        assert_eq!(search.outcome(), outcome);
        assert_eq!(outcome, Outcome::ApproximateDone);
        assert_eq!(whole.len(), 9, "{:?}", places(&found(&whole)));
    }

    #[test]
    fn a_cancelled_search_unwinds_at_its_next_checkpoint() {
        let (statement, f) = line("z^6 - 0.2^6");
        let mut search = start_search(&statement, LOW, HIGH, (4, 4));
        assert_cancelled(40, || search.advance(&f, &mut || true));
    }

    #[test]
    fn a_line_whose_value_cannot_be_worked_out_says_so() {
        // A power too large for the numbers there are, everywhere in view.
        let (located, outcome) = searched("z^1000 - 1", (10.0, 10.0), (14.0, 14.0), (4, 4));
        assert!(located.is_empty());
        assert!(
            matches!(
                outcome,
                Outcome::Unresolved {
                    reason: Unsettled::Invalid,
                    ..
                }
            ),
            "{outcome:?}"
        );
    }

    #[test]
    fn every_step_of_a_search_is_small() {
        // Stopped after every step, a search never works the line out more
        // than a step of Newton's method or a check round a location does.
        for input in ["sin(z)", "(z^6 - 0.2^6)*(z-1.1)/((z-0.1i)*(z+0.7-0.4i))"] {
            let (statement, f) = line(input);
            let calls = std::cell::Cell::new(0_u32);
            let counted = |z: Complex| {
                calls.set(calls.get() + 1);
                f(z)
            };
            let mut search = start_search(&statement, LOW, HIGH, (8, 8));
            let mut most = 0;
            loop {
                calls.set(0);
                let done = search.advance(&counted, &mut || false);
                most = most.max(calls.get());
                if done {
                    break;
                }
            }
            assert!(most <= 4, "{input}: {most} at once");
            assert!(!search.found().is_empty(), "{input}");
        }
    }

    #[test]
    fn a_view_that_cannot_be_measured_is_not_called_searched() {
        let mut search = DomainSearch::general((1.0, 0.0), (1.0, 1.0), (4, 4));
        assert!(search.advance(&|z| z, &mut || true));
        assert!(matches!(
            search.outcome(),
            Outcome::Unresolved {
                reason: Unsettled::Invalid,
                ..
            }
        ));
    }

    #[test]
    fn a_pole_the_line_overflows_beside_is_not_taken_for_one() {
        // Beside this pole the line's value is too large for the numbers
        // there are, so its reciprocal there is no evidence of a pole.
        let (found, outcome) = found_4x4("1e308/(z-0.1)^2");
        assert_not_near(&found, 0.1, 0.0, true, 1e-6);
        assert!(matches!(outcome, Outcome::Unresolved { .. }), "{outcome:?}");
    }

    #[test]
    fn what_is_not_a_ratio_is_searched_as_before() {
        let (located, outcome) = searched("sin(z)", (-7.0, -1.0), (7.0, 1.0), (28, 4));
        assert_eq!(located.len(), 5);
        assert_eq!(outcome, Outcome::ApproximateDone);
        let mut ids: Vec<u32> = located.iter().map(|one| one.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 5);
    }
}
