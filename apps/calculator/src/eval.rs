//! Evaluates expressions to plain `f64` (`NaN`/infinity instead of `Result` so per-frame plot
//! curves never unwrap), carrying `Angle` state.
//! Name-free expressions try `crate::exact` first and fall back here.

use std::cell::RefCell;

use crate::bessel;
use crate::complex::Complex;
use crate::expr::{BinaryOp, Expr, Flow, Function, Series, Var};
use crate::flow::Accuracy;
use crate::quadrature::{integrate, POINTS_PER_INTERVAL};
use crate::whole;
use crate::zeta;

/// Max series terms per plot point (evaluated thousands of times per frame).
/// 2,000 draws typical Fourier/Taylor series within a single frame budget.
pub const SAMPLE_TERMS: u64 = 2_000;

/// The most terms one answer may work out across all its series. It is worked
/// out once, so it may take a moment, but not the window with it.
pub const ANSWER_TERMS: u64 = 10_000_000;

/// The most points one integral may work its term out at, however many terms
/// its line may still count: enough for any integral that settles at all, and
/// few enough that one that never settles answers in a moment.
pub(crate) const INTEGRAL_POINTS: u64 = 200_000;

/// The largest whole number every whole number below which an `f64` holds, so
/// counting past it would count some numbers twice.
const COUNTABLE: f64 = 9_007_199_254_740_992.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Angle {
    #[default]
    Radians,
    Degrees,
}

impl Angle {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Radians => "RAD",
            Self::Degrees => "DEG",
        }
    }

    pub const fn toggled(self) -> Self {
        match self {
            Self::Radians => Self::Degrees,
            Self::Degrees => Self::Radians,
        }
    }

    pub(crate) fn radians(self, value: f64) -> f64 {
        match self {
            Self::Radians => value,
            Self::Degrees => value.to_radians(),
        }
    }

    pub(crate) fn angle(self, value: f64) -> f64 {
        match self {
            Self::Radians => value,
            Self::Degrees => value.to_degrees(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
    /// How much of its time a flow runs for: all of it, unless the plot's
    /// time slider has been drawn back to show where it had got to sooner.
    pub along: f64,
}

impl Default for Point {
    fn default() -> Self {
        Self::ORIGIN
    }
}

impl Point {
    pub const ORIGIN: Self = Self {
        x: 0.0,
        y: 0.0,
        along: 1.0,
    };

    pub const fn at(x: f64, y: f64) -> Self {
        Self { x, y, along: 1.0 }
    }

    pub const fn of(var: Var, value: f64) -> Self {
        match var {
            Var::X => Self::at(value, 0.0),
            Var::Y => Self::at(0.0, value),
        }
    }

    pub const fn running(self, along: f64) -> Self {
        Self { along, ..self }
    }

    pub(crate) const fn get(self, var: Var) -> f64 {
        match var {
            Var::X => self.x,
            Var::Y => self.y,
        }
    }
}

pub fn evaluate(expr: &Expr, at: Point, angle: Angle) -> f64 {
    evaluate_within(expr, at, angle, SAMPLE_TERMS)
}

/// Work one expression out with its series allowed this many terms between
/// them. A series that would go past them has no answer.
pub fn evaluate_within(expr: &Expr, at: Point, angle: Angle, terms: u64) -> f64 {
    let mut scope = Scope {
        inside_table: RUNNING.with(|kept| kept.try_borrow_mut().is_err()),
        counted: Vec::new(),
        terms,
    };
    worked(expr, at, angle, &mut scope)
}

pub fn evaluate_along(expr: &Expr, t: f64, angle: Angle) -> f64 {
    let mut scope = Scope {
        inside_table: RUNNING.with(|kept| kept.try_borrow_mut().is_err()),
        counted: vec![t],
        terms: SAMPLE_TERMS,
    };
    worked(expr, Point::ORIGIN, angle, &mut scope)
}

struct Scope {
    counted: Vec<f64>,
    terms: u64,
    inside_table: bool,
}

fn worked(expr: &Expr, at: Point, angle: Angle, scope: &mut Scope) -> f64 {
    crate::work::grow(|| {
        match expr {
            Expr::Number(value) | Expr::Decimal { value, .. } => *value,
            Expr::Constant(constant) => constant.value(),
            Expr::Variable(var) => at.get(*var),
            Expr::Index(slot) => scope.counted.get(*slot).copied().unwrap_or(f64::NAN),
            Expr::AngleUnit => angle.radians(1.0),
            // `i` has no value on the real line; a line that holds it is worked
            // out by [`crate::complex`] instead.
            Expr::Imaginary => f64::NAN,
            Expr::Series {
                kind,
                slot,
                term,
                from,
                to,
            } => {
                let from = worked(from, at, angle, scope);
                let to = worked(to, at, angle, scope);
                match kind {
                    Series::Integral => integral(*slot, term, (from, to), at, angle, scope),
                    Series::Iterate => iterate(*slot, term, (from, to), at, angle, scope),
                    Series::Escape => escape(*slot, term, (from, to), at, angle, scope),
                    // A family and an orbit are drawn or listed, never worked out
                    // into one number; the analysis takes them apart before
                    // anything asks.
                    Series::Family | Series::Orbit => f64::NAN,
                    Series::Sum | Series::Product => {
                        series(*kind, *slot, term, (from, to), at, angle, scope)
                    }
                }
            }
            Expr::Flow(flow) => {
                // A point of a plot is allowed what a picture needs; an answer
                // worked out once, what twelve digits need.
                let accuracy = if scope.terms > SAMPLE_TERMS {
                    Accuracy::ANSWER
                } else {
                    Accuracy::PICTURE
                };
                flowed(flow, at, angle, scope, accuracy)
                    .and_then(|ended| ended.first().copied())
                    .unwrap_or(f64::NAN)
            }
            Expr::Negate(inner) => -worked(inner, at, angle, scope),
            Expr::Factorial(inner) => factorial(worked(inner, at, angle, scope)),
            Expr::Binary { op, left, right } => {
                let left = worked(left, at, angle, scope);
                let right = worked(right, at, angle, scope);
                apply(*op, left, right)
            }
            Expr::Call {
                function,
                arguments,
            } => {
                let mut values = [f64::NAN; 8];
                let count = arguments.len().min(values.len());
                for (slot, argument) in values.iter_mut().zip(arguments.iter()).take(count) {
                    crate::work::checkpoint();
                    *slot = worked(argument, at, angle, scope);
                }
                call(*function, &values[..count], angle, &mut scope.terms)
            }
        }
    })
}

/// Evaluates a flow to its terminal `Flow::of` values (or `None` if it broke or stuck).
/// Binds `t` and flow variables into `scope.counted` slots while integrating so rates read live
/// state.
fn flowed(
    flow: &Flow,
    at: Point,
    angle: Angle,
    scope: &mut Scope,
    accuracy: Accuracy,
) -> Option<Vec<f64>> {
    crate::work::grow(|| {
        if flow.motion != crate::expr::Motion::Flow {
            return stepped(flow, at, angle, scope);
        }
        let from = worked(&flow.from, at, angle, scope);
        let to = worked(&flow.to, at, angle, scope);
        let to = (to - from).mul_add(at.along, from);
        let mut state: Vec<f64> = flow
            .start
            .iter()
            .map(|start| worked(start, at, angle, scope))
            .collect();
        let count = state.len();
        scope.counted.resize(flow.slot, f64::NAN);
        scope.counted.resize(flow.slot + 1 + count, f64::NAN);
        let ran = crate::flow::run(
            &mut |time: f64, now: &[f64], rates: &mut [f64]| {
                scope.counted[flow.slot] = time;
                scope.counted[flow.slot + 1..flow.slot + 1 + count].copy_from_slice(now);
                for (rate, part) in rates.iter_mut().zip(&flow.rates) {
                    *rate = worked(part, at, angle, scope);
                }
            },
            &mut state,
            (from, to),
            accuracy,
            &mut |_, _, _| {},
        );
        let ended = ran.ok().map(|()| {
            scope.counted[flow.slot] = to;
            scope.counted[flow.slot + 1..flow.slot + 1 + count].copy_from_slice(&state);
            flow.of
                .iter()
                .map(|of| worked(of, at, angle, scope))
                .collect()
        });
        scope.counted.truncate(flow.slot);
        ended
    })
}

/// Simultaneous multi-variable iteration returning final values or smooth escape count past
/// `ESCAPED`.
/// Each step charges one term to `scope.terms`, bounding plots identically to 1D escapes.
fn stepped(flow: &Flow, at: Point, angle: Angle, scope: &mut Scope) -> Option<Vec<f64>> {
    crate::work::grow(|| {
        let times = worked(&flow.to, at, angle, scope);
        let count = times_iterated(times)?;
        if count > scope.terms {
            scope.terms = 0;
            return None;
        }
        scope.terms -= count;
        let mut state: Vec<f64> = flow
            .start
            .iter()
            .map(|start| worked(start, at, angle, scope))
            .collect();
        let names = state.len();
        let escape = flow.motion == crate::expr::Motion::Escape;
        scope.counted.resize(flow.slot, f64::NAN);
        scope.counted.resize(flow.slot + 1 + names, f64::NAN);
        let mut next = vec![0.0; names];
        let mut answer = None;
        for step in 0..=count {
            crate::work::checkpoint();
            if escape {
                let size = state.iter().map(|value| value * value).sum::<f64>().sqrt();
                if size > ESCAPED || size.is_infinite() {
                    answer = Some(vec![smooth_escape(step, size)]);
                    break;
                }
                if size.is_nan() {
                    break;
                }
            }
            if step == count {
                break;
            }
            // Steps count in `t`, as time does in a flow.
            #[allow(clippy::cast_precision_loss)]
            let at_step = step as f64;
            scope.counted[flow.slot] = at_step;
            scope.counted[flow.slot + 1..flow.slot + 1 + names].copy_from_slice(&state);
            for (value, part) in next.iter_mut().zip(&flow.rates) {
                *value = worked(part, at, angle, scope);
            }
            state.copy_from_slice(&next);
            if !escape && state.iter().any(|value| value.is_nan()) {
                break;
            }
        }
        if !escape {
            #[allow(clippy::cast_precision_loss)]
            let ended = count as f64;
            scope.counted[flow.slot] = ended;
            scope.counted[flow.slot + 1..flow.slot + 1 + names].copy_from_slice(&state);
            answer = Some(
                flow.of
                    .iter()
                    .map(|of| worked(of, at, angle, scope))
                    .collect(),
            );
        }
        scope.counted.truncate(flow.slot);
        answer
    })
}

/// What a flow on its own answers at one point of the plane, as a picture
/// draws it: every value it answers, to the accuracy a picture needs.
pub fn flow_end(flow: &Flow, at: Point, angle: Angle) -> Option<Vec<f64>> {
    let mut scope = Scope {
        inside_table: RUNNING.with(|kept| kept.try_borrow_mut().is_err()),
        counted: Vec::new(),
        terms: SAMPLE_TERMS,
    };
    flowed(flow, at, angle, &mut scope, Accuracy::PICTURE)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Kept {
    pub time: f64,
    pub at: [f64; 3],
    pub rate: [f64; 3],
}

/// The steps a flow through space keeps from one start: its three rates read
/// `t` in slot zero and `x`, `y` and `z` in the three after it. The steps run
/// until `to`, or until the flow broke or stuck, which the second value says.
pub fn space_flow(
    rates: &[Expr],
    start: [f64; 3],
    (from, to): (f64, f64),
    angle: Angle,
    most: usize,
) -> (Vec<Kept>, Option<crate::flow::Stopped>) {
    let mut scope = Scope {
        inside_table: RUNNING.with(|kept| kept.try_borrow_mut().is_err()),
        counted: vec![f64::NAN; 4],
        terms: SAMPLE_TERMS,
    };
    let mut kept = Vec::new();
    let mut state = start;
    let mut full = false;
    let ran = crate::flow::run(
        &mut |time: f64, now: &[f64], out: &mut [f64]| {
            scope.counted[0] = time;
            scope.counted[1..4].copy_from_slice(now);
            for (rate, part) in out.iter_mut().zip(rates) {
                *rate = worked(part, Point::ORIGIN, angle, &mut scope);
            }
        },
        &mut state,
        (from, to),
        Accuracy::PICTURE,
        &mut |time, at, rate| {
            if kept.len() < most {
                kept.push(Kept {
                    time,
                    at: [at[0], at[1], at[2]],
                    rate: [rate[0], rate[1], rate[2]],
                });
            } else {
                full = true;
            }
        },
    );
    let stopped = ran.err().or(full.then_some(crate::flow::Stopped::Stuck));
    (kept, stopped)
}

/// The value of a part of a shape in space at one point of space: it reads
/// `x`, `y` and `z` in slots one to three.
pub fn space_value(expr: &Expr, [x, y, z]: [f64; 3], angle: Angle) -> f64 {
    let mut scope = Scope {
        inside_table: RUNNING.with(|kept| kept.try_borrow_mut().is_err()),
        counted: vec![f64::NAN, x, y, z],
        terms: SAMPLE_TERMS,
    };
    worked(expr, Point::ORIGIN, angle, &mut scope)
}

/// Where a path through space stands when its `t` is `t`: its three parts
/// read `t` in slot zero.
pub fn space_path(parts: &[Expr], t: f64, angle: Angle) -> [f64; 3] {
    let mut scope = Scope {
        inside_table: RUNNING.with(|kept| kept.try_borrow_mut().is_err()),
        counted: vec![t, f64::NAN, f64::NAN, f64::NAN],
        terms: SAMPLE_TERMS,
    };
    let mut at = [f64::NAN; 3];
    for (value, part) in at.iter_mut().zip(parts) {
        *value = worked(part, Point::ORIGIN, angle, &mut scope);
    }
    at
}

/// Where one point of the interval an integral is worked out over stands on
/// the line, and how much it is stretched, given the integral's two bounds.
pub(crate) type Placing = fn(f64, f64, f64) -> (f64, f64);

/// Returns the finite integration interval and `(u, stretch)` mapping for `(from, to)`.
/// Infinite bounds are compressed into a finite interval via a change of variables.
pub(crate) fn placing(from: f64, to: f64) -> (f64, f64, Placing) {
    match (from.is_finite(), to.is_finite()) {
        (true, true) => (from, to, |s, _, _| (s, 1.0)),
        (true, false) => (0.0, 1.0, |s, from, _| {
            (from + s / (1.0 - s), 1.0 / ((1.0 - s) * (1.0 - s)))
        }),
        (false, true) => (0.0, 1.0, |s, _, to| {
            (to - s / (1.0 - s), 1.0 / ((1.0 - s) * (1.0 - s)))
        }),
        (false, false) => (-1.0, 1.0, |s, _, _| {
            let inside = 1.0 - s * s;
            (s / inside, (1.0 + s * s) / (inside * inside))
        }),
    }
}

/// Evaluates an integral via `integrate`, charging every integrand sample to `scope.terms` so plot
/// integrals stay bounded like sums.
/// Infinite bounds are mapped onto a finite interval so `integrate` can resolve tail behavior.
fn integral(
    slot: usize,
    term: &Expr,
    (from, to): (f64, f64),
    at: Point,
    angle: Angle,
    scope: &mut Scope,
) -> f64 {
    crate::work::grow(|| {
        if from.is_nan() || to.is_nan() {
            return f64::NAN;
        }
        if from == to {
            return 0.0;
        }
        if from > to {
            return -integral(slot, term, (to, from), at, angle, scope);
        }
        let (low, high, place) = placing(from, to);
        let points = scope.terms.min(INTEGRAL_POINTS);
        if points < POINTS_PER_INTERVAL {
            scope.terms = 0;
            return f64::NAN;
        }
        scope.counted.resize(slot, f64::NAN);
        scope.counted.push(f64::NAN);
        let value = integrate(
            &mut |s: f64| {
                if scope.terms == 0 {
                    return f64::NAN;
                }
                scope.terms -= 1;
                let (u, stretch) = place(s, from, to);
                scope.counted[slot] = u;
                let value = worked(term, at, angle, scope);
                // Nothing stretched is still nothing, even where the stretch has
                // run off the end of the numbers.
                if value == 0.0 {
                    0.0
                } else {
                    value * stretch
                }
            },
            low,
            high,
            points,
        )
        .unwrap_or(f64::NAN);
        scope.counted.truncate(slot);
        value
    })
}

pub fn times_iterated(times: f64) -> Option<u64> {
    if !(0.0..COUNTABLE).contains(&times) || times.fract() != 0.0 {
        return None;
    }
    // Whole, not negative and in range by the check above.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some(times as u64)
}

/// One iteration: the term worked out with `w` standing for the value so
/// far, that many times, each time charged to the line as one term.
fn iterate(
    slot: usize,
    term: &Expr,
    (start, times): (f64, f64),
    at: Point,
    angle: Angle,
    scope: &mut Scope,
) -> f64 {
    crate::work::grow(|| {
        let Some(count) = times_iterated(times) else {
            return f64::NAN;
        };
        if count > scope.terms {
            scope.terms = 0;
            return f64::NAN;
        }
        scope.terms -= count;
        scope.counted.resize(slot, f64::NAN);
        scope.counted.push(start);
        let mut value = start;
        for _ in 0..count {
            crate::work::checkpoint();
            scope.counted[slot] = value;
            value = worked(term, at, angle, scope);
            if value.is_nan() {
                break;
            }
        }
        scope.counted.truncate(slot);
        value
    })
}

/// Returns the second half of an orbit's iteration steps (after transient settling), stopping on
/// nonfinite values.
/// Steps are charged to `terms`, returning empty if the requested count exceeds `terms`.
pub fn orbit(expr: &Expr, at: Point, angle: Angle, terms: u64) -> Vec<f64> {
    crate::work::grow(|| {
        let Expr::Series {
            kind: Series::Orbit,
            slot,
            term,
            from,
            to,
        } = expr
        else {
            return Vec::new();
        };
        let mut scope = Scope {
            inside_table: RUNNING.with(|kept| kept.try_borrow_mut().is_err()),
            counted: Vec::new(),
            terms,
        };
        let start = worked(from, at, angle, &mut scope);
        let times = worked(to, at, angle, &mut scope);
        let Some(count) = times_iterated(times) else {
            return Vec::new();
        };
        if count > scope.terms {
            return Vec::new();
        }
        scope.counted.resize(*slot, f64::NAN);
        scope.counted.push(start);
        let settling = count / 2;
        let mut values = Vec::new();
        let mut value = start;
        for step in 1..=count {
            crate::work::checkpoint();
            scope.counted[*slot] = value;
            value = worked(term, at, angle, &mut scope);
            if !value.is_finite() {
                break;
            }
            if step > settling {
                values.push(value);
            }
        }
        values
    })
}

/// Escape threshold (256 instead of 2): under `w^2 + z`, magnitudes past 256 are deep in the
/// squaring regime,
/// letting `smooth_escape` interpolate fractional step counts accurately.
pub(crate) const ESCAPED: f64 = 256.0;

/// The smooth count of steps for a value whose size first passed
/// [`ESCAPED`] after `steps` of them: `n + 1 − log₂ ln |w|`, which runs on
/// from one whole count to the next instead of standing still between them.
pub(crate) fn smooth_escape(steps: u64, size: f64) -> f64 {
    if steps == 0 {
        return 0.0;
    }
    (steps as f64 + 1.0 - size.ln().log2()).max(0.0)
}

fn escape(
    slot: usize,
    term: &Expr,
    (start, times): (f64, f64),
    at: Point,
    angle: Angle,
    scope: &mut Scope,
) -> f64 {
    crate::work::grow(|| {
        let Some(count) = times_iterated(times) else {
            return f64::NAN;
        };
        if count > scope.terms {
            scope.terms = 0;
            return f64::NAN;
        }
        scope.terms -= count;
        scope.counted.resize(slot, f64::NAN);
        scope.counted.push(start);
        let mut value = start;
        let mut answer = f64::NAN;
        for step in 0..=count {
            crate::work::checkpoint();
            if value.abs() > ESCAPED || value.is_infinite() {
                answer = smooth_escape(step, value.abs());
                break;
            }
            if step == count || value.is_nan() {
                break;
            }
            scope.counted[slot] = value;
            value = worked(term, at, angle, scope);
        }
        scope.counted.truncate(slot);
        answer
    })
}

/// Counts terms from `from` in unit steps not exceeding `to`.
/// Returns `None` for nonfinite bounds or magnitudes >= `COUNTABLE` where `+ 1.0` stops advancing.
pub fn term_count(from: f64, to: f64) -> Option<u64> {
    if !(from.abs() < COUNTABLE && to.abs() < COUNTABLE) {
        return None;
    }
    if to < from {
        return Some(0);
    }
    // In range by the check above, and never negative.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some((to - from).floor() as u64 + 1)
}

/// The most terms a running series keeps the value of: as far as a curve of
/// one counts in one go, and eight megabytes of values.
const RUNNING_TERMS: u64 = 1_000_000;

/// How many terms a series has to have before it is worth keeping: fewer are
/// counted out sooner than they are looked up.
const RUNNING_FROM: u64 = 256;

const RUNNING_KEPT: usize = 2;

/// Incremental prefix cache for series independent of `x`, `y`, and outer series indices, shared
/// across plot columns.
/// Preserves exact uncached evaluation order and rounding up to `RUNNING_TERMS`.
struct Running {
    key: String,
    values: Vec<f64>,
    total: f64,
    compensation: f64,
    /// The terms the series inside the term may still count between them,
    /// however many times the table has grown.
    inner: u64,
}

thread_local! {
    static RUNNING: RefCell<Vec<Running>> = const { RefCell::new(Vec::new()) };
}

fn running(kind: Series, slot: usize, term: &Expr, from: f64, count: u64, angle: Angle) -> f64 {
    crate::work::grow(|| {
        let key = format!("{kind:?} {} {angle:?} {term:?}", from.to_bits());
        let Ok(wanted) = usize::try_from(count) else {
            return f64::NAN;
        };
        RUNNING.with_borrow_mut(|kept| {
            let index = if let Some(index) = kept.iter().position(|table| table.key == key) {
                index
            } else {
                if kept.len() == RUNNING_KEPT {
                    kept.remove(0);
                }
                kept.push(Running {
                    key,
                    values: Vec::new(),
                    total: kind.empty(),
                    compensation: 0.0,
                    inner: ANSWER_TERMS,
                });
                kept.len() - 1
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let table = &mut kept[index];
                if table.values.len() < wanted && !table.total.is_nan() {
                    let mut scope = Scope {
                        inside_table: true,
                        counted: vec![f64::NAN; slot + 1],
                        terms: table.inner,
                    };
                    while table.values.len() < wanted && !table.total.is_nan() {
                        crate::work::checkpoint();
                        scope.counted[slot] = from + table.values.len() as f64;
                        let value = worked(term, Point::ORIGIN, angle, &mut scope);
                        if kind == Series::Sum {
                            let sum = table.total + value;
                            table.compensation += if table.total.abs() >= value.abs() {
                                (table.total - sum) + value
                            } else {
                                (value - sum) + table.total
                            };
                            table.total = sum;
                        } else {
                            table.total *= value;
                        }
                        table.values.push(
                            if kind == Series::Sum && table.compensation.is_finite() {
                                table.total + table.compensation
                            } else {
                                table.total
                            },
                        );
                    }
                    table.inner = scope.terms;
                }
                // A series that came to nothing a number stays that way.
                table.values.get(wanted - 1).copied().unwrap_or(f64::NAN)
            }));
            match result {
                Ok(value) => value,
                Err(panic) => {
                    // Only this table was being extended; finished tables stay.
                    kept.remove(index);
                    std::panic::resume_unwind(panic)
                }
            }
        })
    })
}

/// Keep the rounding residual of one addition. Ordinary real and complex
/// sums use this same Neumaier step, in their existing evaluation order.
pub(crate) fn compensated_add(total: &mut f64, compensation: &mut f64, value: f64) {
    let sum = *total + value;
    *compensation += if total.abs() >= value.abs() {
        (*total - sum) + value
    } else {
        (value - sum) + *total
    };
    *total = sum;
}

/// A nonfinite correction must not turn an otherwise defined infinite total
/// into NaN; preserve the real summation loop's existing fallback.
pub(crate) fn compensated_total(total: f64, compensation: f64) -> f64 {
    if compensation.is_finite() {
        total + compensation
    } else {
        total
    }
}

/// Evaluates a sum or product series.
/// Sums use Neumaier compensation to preserve rounding residuals and avoid drift over long series.
fn series(
    kind: Series,
    slot: usize,
    term: &Expr,
    (from, to): (f64, f64),
    at: Point,
    angle: Angle,
    scope: &mut Scope,
) -> f64 {
    crate::work::grow(|| {
        let Some(count) = term_count(from, to) else {
            return f64::NAN;
        };
        let on_its_own = || {
            term.variables().is_empty()
                && term
                    .outermost_index()
                    .is_none_or(|outermost| outermost >= slot)
        };
        if (RUNNING_FROM + 1..=RUNNING_TERMS).contains(&count)
        && matches!(kind, Series::Sum | Series::Product)
        && on_its_own()
        // A table holds the cache borrowed while working out its terms.
        // Nested series must use the uncached path and its shared allowance,
        // without first paying the one-term cost of a cache lookup.
        && !scope.inside_table
        {
            scope.terms = scope.terms.saturating_sub(1);
            return running(kind, slot, term, from, count, angle);
        }
        if count > scope.terms {
            scope.terms = 0;
            return f64::NAN;
        }
        scope.terms -= count;
        scope.counted.resize(slot, f64::NAN);
        scope.counted.push(from);
        let mut total = kind.empty();
        let mut compensation = 0.0;
        let mut step = from;
        for _ in 0..count {
            crate::work::checkpoint();
            scope.counted[slot] = step;
            let value = worked(term, at, angle, scope);
            match kind {
                Series::Sum => {
                    compensated_add(&mut total, &mut compensation, value);
                }
                Series::Product => total *= value,
                Series::Integral
                | Series::Iterate
                | Series::Escape
                | Series::Family
                | Series::Orbit => {
                    unreachable!("an integral, an iteration and a family are not counted out")
                }
            }
            if total.is_nan() {
                break;
            }
            step += 1.0;
        }
        scope.counted.truncate(slot);
        if kind == Series::Sum {
            compensated_total(total, compensation)
        } else {
            total
        }
    })
}

fn apply(op: BinaryOp, left: f64, right: f64) -> f64 {
    match op {
        BinaryOp::Add => left + right,
        BinaryOp::Subtract => left - right,
        BinaryOp::Multiply => left * right,
        BinaryOp::Divide => left / right,
        BinaryOp::Power => power(left, right),
        BinaryOp::OddRootPower { odd_numerator } => odd_root_power(left, right, odd_numerator),
        // The remainder is the one that is never negative, which is the one
        // that draws a sawtooth rather than two of them back to back.
        BinaryOp::Remainder => {
            if right == 0.0 {
                f64::NAN
            } else {
                left.rem_euclid(right)
            }
        }
    }
}

/// Power function returning the real branch for negative bases with odd-denominator rational
/// exponents.
/// Unlike `f64::powf` (which returns `NaN`), this lets curves like `(-8)^(1/3) = -2` plot.
pub(crate) fn power(base: f64, exponent: f64) -> f64 {
    if base >= 0.0 || exponent.fract() == 0.0 {
        return base.powf(exponent);
    }
    let reciprocal = 1.0 / exponent;
    let rounded = reciprocal.round();
    if (reciprocal - rounded).abs() < 1e-9 && rounded.abs() % 2.0 == 1.0 {
        return -(-base).powf(exponent);
    }
    f64::NAN
}

pub(crate) fn odd_root_power(base: f64, exponent: f64, odd_numerator: bool) -> f64 {
    if base < 0.0 {
        let magnitude = (-base).powf(exponent);
        if odd_numerator {
            -magnitude
        } else {
            magnitude
        }
    } else {
        base.powf(exponent)
    }
}

/// One function of the values given, paying out of `terms` for the one
/// function whose answer takes counting: how many primes there are.
pub(crate) fn call(function: Function, values: &[f64], angle: Angle, terms: &mut u64) -> f64 {
    let first = values.first().copied().unwrap_or(f64::NAN);
    let second = values.get(1).copied().unwrap_or(f64::NAN);
    match function {
        Function::Sin => angle.radians(first).sin(),
        Function::Cos => angle.radians(first).cos(),
        Function::Tan => angle.radians(first).tan(),
        Function::Asin => angle.angle(first.asin()),
        Function::Acos => angle.angle(first.acos()),
        Function::Atan => angle.angle(first.atan()),
        Function::Atan2 => angle.angle(first.atan2(second)),
        Function::Sinh => first.sinh(),
        Function::Cosh => first.cosh(),
        Function::Tanh => first.tanh(),
        Function::Exp => first.exp(),
        Function::Ln => first.ln(),
        Function::Log => {
            if values.len() >= 2 {
                second.log(first)
            } else {
                first.log10()
            }
        }
        Function::Log2 => first.log2(),
        Function::Sqrt => first.sqrt(),
        Function::Cbrt => first.cbrt(),
        Function::Abs => first.abs(),
        Function::Re | Function::Conj => first,
        Function::Im => first * 0.0,
        Function::Arg => {
            if first == 0.0 {
                f64::NAN
            } else {
                angle.angle(0.0_f64.atan2(first))
            }
        }
        Function::Sign => {
            if first.is_nan() || first == 0.0 {
                first
            } else {
                first.signum()
            }
        }
        Function::Floor => first.floor(),
        Function::Ceil => first.ceil(),
        Function::Round => first.round(),
        Function::Min => values.iter().copied().fold(f64::INFINITY, f64::min),
        Function::Max => values.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        Function::Modulo => {
            if second == 0.0 {
                f64::NAN
            } else {
                first.rem_euclid(second)
            }
        }
        Function::Hypot => first.hypot(second),
        Function::HypotSlope => {
            let da = values.get(2).copied().unwrap_or(f64::NAN);
            let db = values.get(3).copied().unwrap_or(f64::NAN);
            if [first, second, da, db].iter().all(|v| v.is_finite()) {
                crate::complex_range::finite_hypot_slope(
                    Complex::real(first),
                    Complex::real(second),
                    Complex::real(da),
                    Complex::real(db),
                )
                .re
            } else {
                (first * da + second * db) / first.hypot(second)
            }
        }
        Function::Midpoint => {
            if first.is_finite() && second.is_finite() {
                first.midpoint(second)
            } else {
                (first + second) * 0.5
            }
        }
        Function::QuotientReal | Function::QuotientImag => {
            let quotient = Complex::new(
                values.get(2).copied().unwrap_or(f64::NAN),
                values.get(3).copied().unwrap_or(f64::NAN),
            )
            .divided_by(Complex::new(first, second));
            if function == Function::QuotientReal {
                quotient.re
            } else {
                quotient.im
            }
        }
        Function::Gamma => gamma(first),
        Function::Zeta => zeta::real_zeta(first, terms),
        Function::BesselJ => bessel::bessel_j(first, second, terms),
        Function::IsPrime => whole::is_prime_value(first),
        Function::PrimePi => whole::prime_count_value(first, terms),
        Function::Mobius => whole::mobius_value(first),
        Function::Gcd => whole::gcd_value(values),
        Function::Lcm => whole::lcm_value(values),
    }
}

/// The most whole numbers whose factorial is still a number at all: 171! is
/// past the largest `f64`.
const LARGEST_EXACT_FACTORIAL: f64 = 170.0;

/// Computes integer factorials by exact multiplication (so `5!` is `120`, not `119.999999` from
/// gamma),
/// and delegates non-integers to Lanczos `gamma` for a smooth curve.
pub(crate) fn factorial(value: f64) -> f64 {
    if value.is_nan() {
        return f64::NAN;
    }
    if value.fract() == 0.0 && (0.0..=LARGEST_EXACT_FACTORIAL).contains(&value) {
        let mut product = 1.0_f64;
        let mut step = 2.0_f64;
        while step <= value {
            crate::work::checkpoint();
            product *= step;
            step += 1.0;
        }
        return product;
    }
    gamma(value + 1.0)
}

fn gamma(value: f64) -> f64 {
    if value.is_nan() || value == f64::NEG_INFINITY {
        return f64::NAN;
    }
    if value >= 172.0 {
        // Gamma(172) = 171! already overflows, and gamma increases here.
        // Classify it before any power can meet an underflowed exponential.
        return f64::INFINITY;
    }
    if value <= 0.0 && value.fract() == 0.0 {
        return f64::INFINITY;
    }
    if value < 0.5 {
        // Carry sign and log magnitude through the completed reflection.
        // Gamma(1-value) itself can overflow while its reciprocal is a
        // representable subnormal. Only the final exponential may underflow.
        let sine = sin_pi(value);
        let magnitude =
            (std::f64::consts::PI.ln() - sine.abs().ln() - log_gamma_positive(1.0 - value)).exp();
        return magnitude.copysign(sine);
    }
    let shifted = value - 1.0;
    let series = lanczos_series(shifted);
    let t = shifted + 7.5;
    let half_power = t.powf((shifted + 0.5) / 2.0);
    // Keep the established finite positive path and its rounding.
    (2.0 * std::f64::consts::PI).sqrt() * half_power * (-t).exp() * half_power * series
}

fn lanczos_series(shifted: f64) -> f64 {
    /// The g = 7, n = 9 coefficients, which hold about fifteen digits.
    const COEFFICIENTS: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    let mut series = COEFFICIENTS[0];
    for (index, coefficient) in COEFFICIENTS.iter().enumerate().skip(1) {
        crate::work::checkpoint();
        series += coefficient / (shifted + index as f64);
    }
    series
}

/// Log gamma on the positive reflection arguments, without materializing
/// its magnitude. The ordinary finite positive path above stays direct.
fn log_gamma_positive(value: f64) -> f64 {
    let shifted = value - 1.0;
    let t = shifted + 7.5;
    0.5 * (2.0 * std::f64::consts::PI).ln() + (shifted + 0.5) * t.ln() - t
        + lanczos_series(shifted).ln()
}

/// Reduce before multiplying by pi, retaining the side of a nearby pole.
/// The caller has already handled integer poles and nonfinite arguments.
fn sin_pi(value: f64) -> f64 {
    let nearest = value.round();
    let sine = (std::f64::consts::PI * (value - nearest)).sin();
    if nearest.abs() % 2.0 == 1.0 {
        -sine
    } else {
        sine
    }
}

#[cfg(test)]
mod tests {
    use super::{
        evaluate, evaluate_within, factorial, gamma, term_count, worked, Angle, Point, Scope,
        ANSWER_TERMS, RUNNING, RUNNING_KEPT, SAMPLE_TERMS,
    };
    use crate::analysis::Outcome;
    use crate::expr::{Expr, Function, Var};
    use crate::test_support::{
        analyse, assert_cancelled, assert_near, assert_rel_le, close_within, define, eval_at as at,
        eval_complex_in, eval_in, eval_rad as value, exact_rad, parse_expr, parse_using,
    };

    fn value_in_degrees(input: &str) -> f64 {
        eval_in(input, Angle::Degrees)
    }

    fn answered(input: &str) -> f64 {
        evaluate_within(
            &parse_expr(input),
            Point::ORIGIN,
            Angle::Radians,
            ANSWER_TERMS,
        )
    }

    fn close(left: f64, right: f64) -> bool {
        close_within(left, right, 1e-9)
    }

    fn run_scoped(expr: &Expr, point: Point, terms: u64, inside_table: bool) -> (f64, u64) {
        let mut scope = Scope {
            counted: Vec::new(),
            terms,
            inside_table,
        };
        let result = worked(expr, point, Angle::Radians, &mut scope);
        (result, scope.terms)
    }

    #[test]
    fn gamma_has_poles_at_every_nonpositive_integer() {
        for pole in [0.0, -0.0, -1.0, -2.0, -10.0, -100.0] {
            assert_eq!(gamma(pole), f64::INFINITY, "{pole}");
        }
        assert_near(gamma(-0.5), -2.0 * std::f64::consts::PI.sqrt(), 1e-12);
        assert_near(gamma(-1.5), 4.0 * std::f64::consts::PI.sqrt() / 3.0, 1e-12);
    }

    #[test]
    fn generated_real_derivative_helpers_keep_finite_range_and_argument_order() {
        let call =
            |function, values: &[f64]| super::call(function, values, Angle::Radians, &mut 1000);
        for (a, b, da, db, expected) in [
            (f64::MAX, f64::MAX, 1.0, 1.0, std::f64::consts::SQRT_2),
            (1e-300, 1e-300, 1.0, 1.0, std::f64::consts::SQRT_2),
            (1e308, 1e308, 1e308, -1e308, 0.0),
            (3.0, 4.0, 2.0, 1.0, 2.0),
        ] {
            let found = call(Function::HypotSlope, &[a, b, da, db]);
            if expected == 0.0 {
                assert_eq!(found, 0.0, "exactly cancelling slope products");
            } else {
                assert!(found.is_finite() && close(found, expected), "{found}");
            }
        }
        assert!(call(Function::HypotSlope, &[0.0, 0.0, 1.0, 1.0]).is_nan());
        assert_eq!(call(Function::Midpoint, &[f64::MAX, f64::MAX]), f64::MAX);
        assert_eq!(call(Function::Midpoint, &[f64::MAX, -f64::MAX]), 0.0);
        // Generated quotient arguments put the denominator first. Unequal
        // operands catch an inversion that equal-input range tests cannot.
        assert_eq!(call(Function::QuotientReal, &[1.0, 1.0, 3.0, 5.0]), 4.0);
        assert_eq!(call(Function::QuotientImag, &[1.0, 1.0, 3.0, 5.0]), 1.0);
        assert_eq!(call(Function::QuotientReal, &[1e308; 4]), 1.0);
        assert_eq!(call(Function::QuotientImag, &[1e308; 4]), 0.0);
    }

    #[test]
    fn exact_odd_denominators_keep_the_same_branch_in_values_and_plots() {
        for (exponent, expected) in [
            ("2/3", 4.0),
            ("4/6", 4.0),
            ("1/3", -2.0),
            ("-1/3", -0.5),
            ("-2/3", 0.25),
        ] {
            let curve = parse_expr(&format!("x^({exponent})"));
            assert!(close(exact_rad(&format!("(-8)^({exponent})")), expected));
            assert!(close(
                evaluate(&curve, Point::at(-8.0, 0.0), Angle::Radians),
                expected
            ));
            assert!(close(
                crate::complex::evaluate(
                    &curve,
                    Point::at(-8.0, 0.0),
                    Angle::Radians,
                    SAMPLE_TERMS
                )
                .re,
                expected
            ));
        }
        for exponent in ["1/2", "0.6667", "1/pi"] {
            assert!(at(&format!("x^({exponent})"), -8.0, 0.0).is_nan());
        }
        assert!(close(at("diff(x^(2/3), x)", -8.0, 0.0), -1.0 / 3.0));
        let expr = parse_using("f(x)", &[define("f(t)=t^(2/3)", &[])]);
        assert!(close(
            evaluate(&expr, Point::at(-8.0, 0.0), Angle::Radians),
            4.0
        ));
    }

    #[test]
    fn small_bessel_calls_use_the_allowance_left_by_earlier_expression_work() {
        let x = 1e-5_f64;
        for (order, spent, expected) in [
            (0, 1996, 1.0 - x * x / 4.0),
            (3, 1993, x.powi(3) / 48.0 * (1.0 - x * x / 16.0)),
        ] {
            // The sum depends on x, so it pays for its terms instead of
            // using a running table. Its zero result leaves Bessel visible.
            let expr = parse_expr(&format!("sum(x-x,n,1,{spent}) + besselj({order},x)"));
            for allowance in [SAMPLE_TERMS - 1, SAMPLE_TERMS, SAMPLE_TERMS + 1] {
                let (value, left) = run_scoped(&expr, Point::at(x, 0.0), allowance, false);
                if allowance < SAMPLE_TERMS {
                    assert!(value.is_nan(), "order {order}, allowance {allowance}");
                    assert_eq!(left, 0);
                } else {
                    assert_rel_le(value, expected, 4.0 * f64::EPSILON);
                    assert_eq!(left, allowance - SAMPLE_TERMS);
                }
            }
            assert!(evaluate(&expr, Point::at(x, 0.0), Angle::Radians).is_finite());
        }
    }

    #[test]
    fn sampled_large_order_bessel_calls_pay_only_until_prefactor_underflow() {
        let x = 1e-5;
        let mut steps = 0_u32;
        let mut prefactor = 1.0;
        while prefactor != 0.0 {
            steps += 1;
            prefactor *= (x / 2.0) / f64::from(steps);
        }
        for (order, argument, negative) in [(3000, x, false), (3001, -x, true)] {
            let expr = parse_expr(&format!("besselj({order},x)"));
            let (value, left) = run_scoped(&expr, Point::at(argument, 0.0), SAMPLE_TERMS, false);
            assert_eq!(value, 0.0);
            assert_eq!(value.is_sign_negative(), negative);
            assert_eq!(left, SAMPLE_TERMS - u64::from(steps));
            assert_eq!(
                evaluate(&expr, Point::at(argument, 0.0), Angle::Radians).to_bits(),
                value.to_bits()
            );
        }
    }

    #[test]
    fn arithmetic_comes_out_as_arithmetic() {
        for (input, expected) in [
            ("1 + 2 * 3", 7.0),
            ("(1 + 2) * 3", 9.0),
            ("10 - 3 - 2", 5.0),
            ("7 / 2", 3.5),
            ("2^10", 1024.0),
            ("-2^2", -4.0),
        ] {
            assert_eq!(value(input), expected, "{input}");
        }
        assert!(close(value("2^0.5"), std::f64::consts::SQRT_2));
    }

    #[test]
    fn the_names_a_calculation_uses_are_the_point_it_is_worked_out_at() {
        assert_eq!(at("x^2", 4.0, 0.0), 16.0);
        assert_eq!(at("x*y", 3.0, 5.0), 15.0);
        assert_eq!(at("x + y", -2.0, 2.0), 0.0);
        assert_eq!(
            evaluate(&parse_expr("y^2"), Point::of(Var::Y, 3.0), Angle::Radians),
            9.0
        );
    }

    #[test]
    fn the_angle_mode_decides_what_a_sine_is_the_sine_of() {
        for (input, expected) in [
            ("sin 30", 0.5),
            ("cos 60", 0.5),
            ("asin(0.5)", 30.0),
            ("atan2(1, 1)", 45.0),
        ] {
            assert!(close(value_in_degrees(input), expected), "{input}");
        }
        assert!(close(value("sin(pi/6)"), 0.5));
        assert!(
            (value("sin 30") - 0.5).abs() > 0.1,
            "thirty radians is not thirty degrees"
        );
        assert!(close(value("asin(0.5)"), std::f64::consts::PI / 6.0));
    }

    #[test]
    fn a_calculation_without_an_answer_answers_that_rather_than_a_number() {
        for input in ["sqrt(-1)", "ln(-1)", "0/0", "5 % 0"] {
            assert!(value(input).is_nan(), "{input}");
        }
        assert_eq!(value("1/0"), f64::INFINITY, "a pole is an infinity");
        assert_eq!(value("-1/0"), f64::NEG_INFINITY);
    }

    #[test]
    fn the_remainder_is_the_one_that_is_never_negative() {
        for (input, expected) in [
            ("7 % 3", 1.0),
            ("-7 % 3", 2.0),
            ("mod(-7, 3)", 2.0),
            ("7.5 % 2", 1.5),
        ] {
            assert_eq!(value(input), expected, "{input}");
        }
    }

    #[test]
    fn an_odd_root_of_a_negative_number_is_the_real_one_it_has() {
        assert!(close(value("(-8)^(1/3)"), -2.0));
        assert_eq!(value("cbrt(-8)"), -2.0);
        assert!(
            value("(-8)^(1/2)").is_nan(),
            "but an even root of a negative number is still not a number"
        );
        assert_eq!(value("(-2)^3"), -8.0, "and a whole power is unchanged");
    }

    #[test]
    fn a_factorial_is_exact_on_the_whole_numbers_and_smooth_between_them() {
        assert_eq!(value("0!"), 1.0);
        assert_eq!(value("5!"), 120.0);
        assert_eq!(value("10!"), 3_628_800.0);
        assert_eq!(factorial(20.0), 2_432_902_008_176_640_000.0);
        assert!(
            close(factorial(0.5), std::f64::consts::PI.sqrt() / 2.0),
            "a half factorial is half the square root of pi"
        );
        assert!(factorial(171.0).is_infinite(), "past the numbers there are");
        assert!(factorial(f64::NAN).is_nan());
        assert!(
            factorial(-1.0).is_infinite(),
            "the factorial has a pole at every negative whole number"
        );
    }

    #[test]
    fn gamma_keeps_finite_answers_when_the_unsplit_power_would_overflow() {
        let mut expected = 1.0;
        for integer in 2..=171 {
            expected *= f64::from(integer - 1);
            let found = gamma(f64::from(integer));
            assert!(found.is_finite(), "gamma({integer}) = {found}");
            assert!((found / expected - 1.0).abs() < 5e-13, "gamma({integer})");
        }
        assert!(gamma(172.0).is_infinite());
    }

    #[test]
    fn large_positive_gamma_and_factorial_are_overflow_rather_than_undefined() {
        for argument in [172.0, 1000.0, 1e300, f64::MAX, f64::INFINITY] {
            assert_eq!(gamma(argument), f64::INFINITY, "gamma({argument})");
            assert_eq!(factorial(argument), f64::INFINITY, "{argument}!");
        }
        assert_eq!(factorial(999.5), f64::INFINITY);
        assert!(gamma(f64::NEG_INFINITY).is_nan());
        assert!(factorial(f64::NEG_INFINITY).is_nan());
        for input in ["gamma(1000)", "999!", "999.5!"] {
            assert_eq!(exact_rad(input), f64::INFINITY);
            assert_eq!(analyse(input).outcome, Outcome::Value(f64::INFINITY));
        }
        assert_eq!(value("1/gamma(1000)"), 0.0);
    }

    #[test]
    fn reflected_gamma_retains_subnormals_and_only_underflows_at_the_final_result() {
        // Independent downward recurrence from Gamma(1/2), never forming
        // the positive overflowing denominator used by reflection.
        let mut expected = std::f64::consts::PI.sqrt();
        for step in 0..=176 {
            let argument = -f64::from(step) - 0.5;
            expected /= argument;
            let found = gamma(argument);
            assert_ne!(expected, 0.0, "reference at {argument}");
            assert_ne!(found, 0.0, "gamma({argument}) lost a finite result");
            assert_eq!(found.is_sign_negative(), expected.is_sign_negative());
            let tolerance = (expected.abs() * 2e-12).max(4.0 * f64::from_bits(1));
            assert!(
                (found - expected).abs() <= tolerance,
                "gamma({argument}): {found}, {expected}"
            );
        }
        // Further half-integers are below half the smallest subnormal.
        for (argument, negative) in [(-180.5, true), (-181.5, false), (-1000.5, true)] {
            let found = gamma(argument);
            assert_eq!(found, 0.0, "gamma({argument})");
            assert_eq!(found.is_sign_negative(), negative, "gamma({argument})");
        }
        let expected = gamma(-171.5);
        assert_eq!(factorial(-172.5), expected);
        for input in ["gamma(-171.5)", "(-172.5)!"] {
            assert_eq!(exact_rad(input), expected);
            assert_eq!(analyse(input).outcome, Outcome::Value(expected));
            let found = eval_complex_in(input, Angle::Radians, ANSWER_TERMS);
            assert_eq!((found.re, found.im), (expected, 0.0));
        }
        assert_ne!(value("gamma(-171.5)*1e300"), 0.0);
    }

    #[test]
    fn reflection_keeps_the_sign_and_residue_on_both_sides_of_poles() {
        let delta = 2.0_f64.powi(-40);
        for offset in [-delta, delta] {
            assert!((offset * gamma(offset) - 1.0).abs() < 4e-12);
            let argument = -1.0 + offset;
            assert!(((argument + 1.0) * gamma(argument) + 1.0).abs() < 4e-12);
        }
        for pole in [-2.0, -10.0, -170.0] {
            let left = gamma(pole - delta);
            let right = gamma(pole + delta);
            assert!(left.is_finite() && left < 0.0, "left of {pole}: {left}");
            assert!(right.is_finite() && right > 0.0, "right of {pole}: {right}");
        }
    }

    #[test]
    fn the_gamma_function_agrees_with_the_factorial_it_extends() {
        for whole in 1..10 {
            let expected = factorial(f64::from(whole - 1));
            assert!(
                close(gamma(f64::from(whole)), expected),
                "gamma({whole}) is {} and should be {expected}",
                gamma(f64::from(whole))
            );
        }
        assert!(close(gamma(0.5), std::f64::consts::PI.sqrt()));
        assert!(gamma(f64::NAN).is_nan());
    }

    #[test]
    fn the_functions_a_calculator_has_are_the_functions_it_answers_with() {
        for (input, expected) in [
            ("abs(-3)", 3.0),
            ("floor(2.7)", 2.0),
            ("ceil(2.1)", 3.0),
            ("round(2.5)", 3.0),
            ("sign(-4)", -1.0),
            ("sign(0)", 0.0),
            ("min(3, 1, 2)", 1.0),
            ("max(3, 1, 2)", 3.0),
            ("hypot(3, 4)", 5.0),
            ("log(100)", 2.0),
            ("log(2, 8)", 3.0),
            ("log2(8)", 3.0),
            ("sqrt(16)", 4.0),
        ] {
            assert_eq!(value(input), expected, "{input}");
        }
        assert!(close(value("ln(e)"), 1.0));
        assert!(close(value("exp(1)"), std::f64::consts::E));
    }

    #[test]
    fn the_angle_mode_says_which_one_it_is() {
        assert_eq!(Angle::default(), Angle::Radians);
        assert_eq!(Angle::Radians.label(), "RAD");
        assert_eq!(Angle::Radians.toggled(), Angle::Degrees);
        assert_eq!(Angle::Degrees.toggled().label(), "RAD");
    }

    #[test]
    fn a_series_counts_its_term_out_from_one_bound_to_the_other() {
        assert_eq!(value("sum(n, n, 1, 100)"), 5050.0);
        assert_eq!(value("prod(k, k, 1, 10)"), 3_628_800.0);
        assert_eq!(value("sum(2^n, n, 0, 9)"), 1023.0);
        assert_eq!(value("sum(n, n, 5, 1)"), 0.0, "an empty sum is nothing");
        assert_eq!(
            value("prod(n, n, 5, 1)"),
            1.0,
            "and an empty product is one"
        );
        assert_eq!(
            value("sum(n, n, 0.5, 3)"),
            0.5 + 1.5 + 2.5,
            "counting goes up in whole steps from wherever it starts"
        );
        assert!(
            value("sum(n, n, 1, inf)").is_nan(),
            "infinity cannot be counted to"
        );
        assert_eq!(
            value("sum(sum(1, m, 1, n), n, 1, 4)"),
            10.0,
            "an inner series may count to where the outer one stands"
        );
    }

    #[test]
    fn a_long_sum_comes_to_what_its_terms_come_to() {
        let basel = answered("sum(1/n^2, n, 1, 1000000)");
        let expected = std::f64::consts::PI.powi(2) / 6.0 - 1.0 / 1_000_000.5;
        assert!(
            (basel - expected).abs() < 1e-15,
            "{basel} should be {expected}"
        );
        let wallis = answered("2 prod(4k^2/(4k^2-1), k, 1, 100000)");
        assert!((wallis - std::f64::consts::PI).abs() < 1e-4, "{wallis}");
    }

    #[test]
    fn moving_sum_derivatives_pay_for_one_loop_and_keep_running_table_lifetimes() {
        RUNNING.with_borrow_mut(Vec::clear);
        let small = parse_expr("diff(sum(k*k,k,u,u+2),u,0.5)");
        assert_eq!(
            evaluate_within(&small, Point::ORIGIN, Angle::Radians, 3),
            9.0
        );
        assert!(evaluate_within(&small, Point::ORIGIN, Angle::Radians, 2).is_nan());

        {
            assert_eq!(
                analyse("diff(sum(k*k,k,u,u+256),u,0.5)").outcome,
                Outcome::Value(257.0 * 257.0)
            );
        }
        // Completed tables belong to the evaluator thread, surviving the
        // originating Analysis. Later equivalent trees extend the same key.
        let first_key = RUNNING.with_borrow(|kept| {
            assert_eq!(kept.len(), 1);
            assert_eq!(kept[0].values.len(), 257);
            kept[0].key.clone()
        });
        let curve = parse_expr("diff(sum(k*k,k,x,x+300),x)");
        for (start, expected) in [(0.5, 301.0 * 301.0), (1.5, 301.0 * 303.0)] {
            assert_eq!(
                evaluate_within(&curve, Point::at(start, 0.0), Angle::Radians, 1),
                expected
            );
        }
        let second_key = RUNNING.with_borrow(|kept| {
            assert_eq!(kept.len(), RUNNING_KEPT);
            assert_eq!(kept[0].key, first_key);
            assert_eq!(kept[0].values.len(), 301);
            assert_ne!(kept[1].key, first_key, "starting bits are part of the key");
            kept[1].key.clone()
        });
        let growing = parse_expr("diff(sum(k*k,k,x,x+100000),x)");
        assert_cancelled(30, || {
            evaluate(&growing, Point::at(0.5, 0.0), Angle::Radians)
        });
        RUNNING.with_borrow(|kept| {
            assert_eq!(kept.len(), 1);
            assert_eq!(
                kept[0].key, second_key,
                "only the extending table is discarded"
            );
        });
        assert_eq!(
            evaluate(&curve, Point::at(0.5, 0.0), Angle::Radians),
            301.0 * 301.0
        );
        assert_eq!(answered("sum(3,k,0,300)"), 903.0);
        RUNNING.with_borrow(|kept| {
            assert_eq!(kept.len(), RUNNING_KEPT);
            assert_eq!(kept[0].key, first_key);
            assert!(
                kept.iter().all(|table| table.key != second_key),
                "the oldest completed table is evicted"
            );
        });
    }

    #[test]
    fn nested_long_series_are_finite_on_both_sides_of_the_cache_threshold() {
        for count in [256, 257] {
            let sum = (1..=count).map(|m| 1.0 / f64::from(m).powi(2)).sum::<f64>();
            let product = (1..=count)
                .map(|m| 1.0 + 1.0 / f64::from(m).powi(2))
                .product::<f64>();
            for (inner, expected) in [("sum(1/m^2", sum), ("prod(1+1/m^2", product)] {
                for outer in ["sum", "prod"] {
                    RUNNING.with_borrow_mut(Vec::clear);
                    let input = format!("{outer}({inner}, m, 1, {count}), n, 1, 300)");
                    let expected = if outer == "sum" {
                        300.0 * expected
                    } else {
                        expected.powi(300)
                    };
                    let actual = answered(&input);
                    assert!(
                        actual.is_finite() && close(actual, expected),
                        "{input}: {actual}"
                    );
                }
            }
        }
    }

    #[test]
    fn nested_cached_series_can_depend_on_the_outer_index_in_their_bounds() {
        let basel = (1..=1000)
            .map(|m| f64::from(1001 - m) / f64::from(m).powi(2))
            .sum::<f64>();
        let products = (1..=300)
            .map(|n| f64::from(n + 257) / f64::from(n))
            .sum::<f64>();
        for (input, expected) in [
            ("sum(sum(1, m, 1, 300), n, 1, 300)", 90_000.0),
            ("sum(sum(1/m^2, m, 1, n), n, 1, 1000)", basel),
            ("sum(sum(1, m, n, n+256), n, 1, 300)", 77_100.0),
            ("sum(prod((m+1)/m, m, n, n+256), n, 1, 300)", products),
        ] {
            RUNNING.with_borrow_mut(Vec::clear);
            let actual = exact_rad(input);
            assert!(
                actual.is_finite() && close(actual, expected),
                "{input}: {actual}"
            );
        }
    }

    #[test]
    fn nested_cached_series_keep_hits_growth_and_the_retained_table_limit() {
        RUNNING.with_borrow_mut(Vec::clear);
        let expr = parse_expr("sum(sum(1, m, 1, 257), n, 1, x)");
        for count in [300, 305, 257, 305] {
            let inside_table = RUNNING.with(|kept| kept.try_borrow_mut().is_err());
            let (result, left) =
                run_scoped(&expr, Point::at(f64::from(count), 0.0), 2, inside_table);
            assert_eq!(result, f64::from(count * 257));
            assert_eq!(left, 1, "a table costs one lookup even when it grows");
        }
        RUNNING.with_borrow(|kept| {
            assert_eq!(kept.len(), 1, "nested series do not retain another table");
            assert_eq!(kept[0].values.len(), 305, "hits retain the longest count");
            assert_eq!(kept[0].inner, ANSWER_TERMS - 305 * 257);
        });
        assert_eq!(answered("sum(2, n, 1, 300)"), 600.0);
        assert_eq!(answered("prod(1, n, 1, 300)"), 1.0);
        RUNNING.with_borrow(|kept| assert_eq!(kept.len(), RUNNING_KEPT));
    }

    #[test]
    fn reentered_series_charge_only_the_uncached_work_and_share_the_allowance() {
        RUNNING.with_borrow_mut(Vec::clear);
        RUNNING.with_borrow_mut(|_| {
            for count in [256_u32, 257] {
                for (kind, expected) in [("sum", f64::from(count)), ("prod", 1.0)] {
                    let expr = parse_expr(&format!("{kind}(1, m, 1, {count})"));
                    for extra in [0, 1] {
                        let inside_table = RUNNING.with(|kept| kept.try_borrow_mut().is_err());
                        let (result, left) = run_scoped(
                            &expr,
                            Point::ORIGIN,
                            u64::from(count) + extra,
                            inside_table,
                        );
                        assert_eq!(result, expected);
                        assert_eq!(left, extra, "fallback must not also pay for a lookup");
                    }
                    assert!(evaluate_within(
                        &expr,
                        Point::ORIGIN,
                        Angle::Radians,
                        u64::from(count) - 1
                    )
                    .is_nan());
                }
            }
            let expr = parse_expr("sum(1, m, 1, 257) + prod(1, m, 1, 257)");
            assert_eq!(
                evaluate_within(&expr, Point::ORIGIN, Angle::Radians, 514),
                258.0
            );
            assert!(evaluate_within(&expr, Point::ORIGIN, Angle::Radians, 513).is_nan());
        });
        let input = "sum(sum(sum(1, k, 1, 10000001), m, 1, 257), n, 1, 300)";
        assert!(
            answered(input).is_nan(),
            "nested work cannot exceed the table's allowance"
        );
        assert!(
            answered(input).is_nan(),
            "a cache hit cannot replenish exhausted work"
        );
        RUNNING.with_borrow(|kept| assert_eq!(kept[0].inner, 0));
    }

    #[test]
    fn a_stack_continuation_preserves_the_running_tables_shared_allowance() {
        let shallow = "sum(sum(1,m,1,257),n,1,300)";
        let deep = format!(
            "sum({}sum(1,m,1,257){},n,1,300)",
            "-(".repeat(200),
            ")".repeat(200)
        );
        let mut remaining = Vec::new();
        for input in [shallow, &deep] {
            RUNNING.with_borrow_mut(Vec::clear);
            assert_eq!(answered(input), 77100.0);
            remaining.push(RUNNING.with_borrow(|kept| kept[0].inner));
        }
        assert_eq!(remaining, vec![ANSWER_TERMS - 77100; 2]);
    }

    #[test]
    fn cancellation_discards_only_the_table_being_extended() {
        RUNNING.with_borrow_mut(Vec::clear);
        assert_eq!(answered("sum(1,n,1,300)"), 300.0);
        let finished = RUNNING.with_borrow(|kept| kept[0].key.clone());
        let expr = parse_expr("sum(sin(n),n,1,100000)");
        assert_cancelled(30, || evaluate(&expr, Point::ORIGIN, Angle::Radians));
        RUNNING.with_borrow(|kept| {
            assert_eq!(kept.len(), 1);
            assert_eq!(kept[0].key, finished);
            assert_eq!(kept[0].values.len(), 300);
        });
    }

    #[test]
    fn reentered_sums_preserve_compensation() {
        RUNNING.with_borrow_mut(Vec::clear);
        // The first and third terms cancel; only compensation keeps the one
        // between them. The remaining terms are zero.
        assert_eq!(
            answered("sum(sum(min(1,max(0,4-m))*(1e16*(2-m)+1), m, 1, 257), n, 1, 300)"),
            300.0
        );
    }

    #[test]
    fn a_series_with_a_name_in_it_is_a_curve_like_any_other() {
        let square = at("sum(sin((2k-1) x)/(2k-1), k, 1, 200)", 1.0, 0.0);
        assert!(
            (square - std::f64::consts::FRAC_PI_4).abs() < 1e-2,
            "{square}"
        );
        assert_eq!(at("sum(1, n, 1, x)", 4.5, 0.0), 4.0, "a staircase");
    }

    #[test]
    fn a_series_past_its_allowance_has_no_answer_rather_than_a_long_wait() {
        let limit = format!("sum(1, n, 1, {SAMPLE_TERMS})");
        assert_eq!(value(&limit), SAMPLE_TERMS as f64);
        assert!(
            value(&format!("sum(x + 1, n, 0, {SAMPLE_TERMS})")).is_nan(),
            "a term that moves with the plot is counted out at every point"
        );
        assert_eq!(
            value(&format!("sum(1, n, 0, {SAMPLE_TERMS})")),
            SAMPLE_TERMS as f64 + 1.0,
            "and one that stands on its own once, and looked up after"
        );
        assert!(
            value("sum(sum(1, m, 1, 100), n, 1, 100)").is_nan(),
            "the allowance is shared by every series in the line"
        );
        assert_eq!(answered("sum(sum(1, m, 1, 100), n, 1, 100)"), 10_000.0);
        assert_eq!(term_count(1.0, 10.0), Some(10));
        assert_eq!(term_count(1.0, 0.0), Some(0));
        assert_eq!(term_count(0.0, 1e300), None);
        assert_eq!(term_count(f64::NAN, 1.0), None);
    }

    #[test]
    fn an_integral_is_worked_out_from_its_term_however_far_it_runs() {
        for (input, expected) in [
            ("int(u^2, u, 0, 1)", 1.0 / 3.0),
            ("int(e^(-u), u, 0, inf)", 1.0),
            ("int(e^u, u, -inf, 0)", 1.0),
            ("int(1/(1+u^2), u, -inf, inf)", std::f64::consts::PI),
            ("int(int(u v, v, 0, u), u, 0, 1)", 1.0 / 8.0),
            ("\u{222b}(sin u, u, 0, pi)", 2.0),
        ] {
            assert!(close(answered(input), expected), "{input}");
        }
        assert_near(
            answered("int(e^(-u^2), u, -inf, inf)"),
            std::f64::consts::PI.sqrt(),
            1e-12,
        );
        assert_eq!(
            answered("int(u, u, 1, 0)"),
            -0.5,
            "backwards is the other sign"
        );
        assert_eq!(answered("int(u, u, 3, 3)"), 0.0);
        assert!(answered("int(u, u, 0, 0/0)").is_nan());
    }

    #[test]
    fn an_integral_with_a_name_in_its_bounds_is_a_curve() {
        // The error function, drawn: its value at one is known to every digit
        // shown, and a point of a plot is allowed enough to show it.
        let erf = at("2/sqrt(pi) int(e^(-u^2), u, 0, x)", 1.0, 0.0);
        assert!((erf - 0.842_700_792_949_714_9).abs() < 1e-12, "{erf}");
        assert!(at("int(1, u, 0, x)", -2.0, 0.0) == -2.0);
        assert!(
            value("sum(int(1, u, 0, 1), n, 1, 200)").is_nan(),
            "every point an integral asks for is charged to the line"
        );
    }
}
