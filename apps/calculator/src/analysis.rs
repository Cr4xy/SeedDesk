//! Single source of truth for a typed line: 0 names gives an answer, 1 a curve, 2 a field, and `=`
//! a question.
//! The answer line, plot, and **Point at...** report all query this value so they never disagree.

use std::sync::Arc;

use crate::complex::{self, Complex};
use crate::derive::{self, By};
use crate::eval::{
    self, evaluate, evaluate_along, evaluate_within, term_count, times_iterated, Angle, Point,
    ANSWER_TERMS, SAMPLE_TERMS,
};
use crate::exact;
use crate::expr::{
    read_line_with_answer_info, Answer, BinaryOp, Constant, Definition, Expr, Function, Line, Path,
    ReadFlags, Series, Solid, Space, Statement, Var, Vectors,
};
use crate::format;
use crate::solve::{
    self, difference, from_search, solve, BoundKind, ConstantTruth, Limitation, Region, Solution,
};
use crate::whole;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Truth {
    True,
    False,
    Checked,
    Undefined,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Nothing,
    Trouble {
        message: crate::locale::Error,
        start: usize,
        end: usize,
    },
    /// A deliberately labelled offline measurement or civil-date query.
    Query(crate::queries::Answer),
    Value(f64),
    /// A calculation over the complex numbers whose answer is not real.
    Complex {
        re: f64,
        im: f64,
    },
    /// The exact attribution phrase was entered.
    Credit,
    Truth(Truth),
    Curve {
        var: Var,
        zeros: Solution,
    },
    Field,
    Solved {
        var: Var,
        solution: Solution,
    },
    Implicit,
    Identity {
        proven: bool,
    },
    Path {
        from: f64,
        to: f64,
    },
    Domain {
        equation: bool,
    },
    Escape,
    Family {
        var: Var,
        count: usize,
        from: f64,
    },
    Vectors,
    /// One value for every member of a family with no names in it, or for
    /// every value of the cycle an orbit with none settles into.
    List(Listed),
    /// An orbit with no names in it that settles into no cycle short enough
    /// to list: more than [`MOST_SETTLED`] different values, of which only
    /// the smallest and the largest are kept.
    Unsettled {
        steps: u64,
        count: usize,
        low: f64,
        high: f64,
    },
    Orbit {
        var: Var,
    },
    Attractor(Vec<Complex>),
    Points(Vec<Complex>),
    Phase,
    /// Curves through space as `t` runs from `from` to `to`: the paths a flow
    /// takes from each of its starts, or one path. `stopped` is the soonest
    /// time a flow broke or stuck before it was done, when one did.
    Space {
        from: f64,
        to: f64,
        flows: bool,
        curves: usize,
        stopped: Option<f64>,
    },
    /// A shape in space looked for in the box `reach` from nought along
    /// every axis: the inside of an escape counting `escape` steps, or a
    /// surface.
    Solid {
        reach: f64,
        escape: Option<f64>,
    },
}

#[derive(Debug, PartialEq)]
pub struct Spatial {
    pub curves: Vec<SpaceCurve>,
    pub low: [f64; 3],
    pub high: [f64; 3],
}

#[derive(Debug, PartialEq)]
pub struct SpaceCurve {
    pub points: Vec<[f64; 3]>,
    pub times: Vec<f64>,
}

/// The most points all the curves of one line through space are kept as:
/// enough for a strange attractor wound round a few thousand times, and a
/// few megabytes.
pub const MOST_SPACE_POINTS: usize = 240_000;

/// How many points a path through space is first cut into.
const SPACE_PATH_STEPS: usize = 4_096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drawing {
    Curve(Var),
    /// The two sides of a one-name equation, graphed separately.
    Equation(Var),
    Field,
    Contour,
    Path,
    /// A complex value at every point of the plane, drawn as colour: its
    /// direction as the hue, and its size as the brightness.
    Domain,
    /// How many steps every point of the plane takes to run away, drawn in
    /// bands of colour, with the points that never do left dark.
    Escape,
    /// A curve for every member of a family, each in its own colour.
    Family(Var),
    /// Arrows that follow a flow, coloured by how fast it goes.
    Vectors,
    /// A dot for every value an iteration settles into, over every value of
    /// one name, brighter where it comes back more often.
    Orbit(Var),
    /// A dot for every point of the plane a complex iteration settles onto,
    /// or a complex family takes, brighter where they crowd.
    Cloud,
    /// A flow run from every point of the plane, coloured by where its first
    /// two names end, each read as an angle: how a double pendulum let go
    /// from every pair of angles has swung after a while.
    Phase,
    Space,
    Solid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EquationSide {
    Left,
    Right,
}

#[derive(Clone, Debug)]
pub struct Analysis {
    pub statement: Option<Statement>,
    pub path: Option<Path>,
    /// Defined name when the line is a definition; the rest of `Analysis` then holds its preview
    /// (constant value, 1-arg curve over x, or 2-arg field over x and y).
    pub definition: Option<Definition>,
    pub complex: bool,
    pub members: Vec<Expr>,
    pub vectors: Option<Vectors>,
    /// The curves through space the line draws, worked out once here so
    /// that turning the camera about them works out nothing again.
    pub space: Option<Arc<Spatial>>,
    /// Simplified, angle-mode-invariant symbolic provenance for `ANS`, computed on the worker.
    pub(crate) symbolic_answer: Option<Expr>,
    /// Whether the scalar answer is exact even when `symbolic_answer` is `None`.
    pub(crate) answer_is_exact: bool,
    pub outcome: Outcome,
    pub angle: Angle,
}

/// The values of a list answer, shared rather than copied between the
/// answer, the history entry it is kept as and a copy of it being written
/// out. Two lists are the same when every value has the same bits.
#[derive(Clone, Debug)]
pub struct Listed(Arc<[Complex]>);

impl From<Vec<Complex>> for Listed {
    fn from(values: Vec<Complex>) -> Self {
        Self(values.into())
    }
}

impl std::ops::Deref for Listed {
    type Target = [Complex];

    fn deref(&self) -> &[Complex] {
        &self.0
    }
}

impl PartialEq for Listed {
    fn eq(&self, other: &Self) -> bool {
        let bits = |value: &Complex| [value.re.to_bits(), value.im.to_bits()];
        self.len() == other.len() && self.iter().map(bits).eq(other.iter().map(bits))
    }
}

impl Eq for Listed {}

impl Listed {
    /// Every value written out as a copy keeps it: in full, in the fixed
    /// form that reads back exactly, and in order.
    pub fn copied(&self) -> String {
        copied_list(self)
    }
}

/// Original numeric results, retained so display conventions can change without calculating again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryValue {
    Real {
        bits: u64,
        signature: Option<String>,
    },
    Complex {
        re: u64,
        im: u64,
        signature: Option<String>,
    },
    List(Listed),
    Conversion {
        quantity: u64,
        source: &'static str,
        target: &'static str,
        result: u64,
    },
}
impl HistoryValue {
    pub fn display(&self) -> String {
        let (value, signature) = match self {
            Self::Real { bits, signature } => (format::number(f64::from_bits(*bits)), signature),
            Self::Complex { re, im, signature } => (
                format::complex(f64::from_bits(*re), f64::from_bits(*im)),
                signature,
            ),
            Self::List(values) => return listed_with(values, format::complex),
            Self::Conversion {
                quantity,
                source,
                target,
                result,
            } => {
                return crate::locale::render(
                    &crate::queries::Answer::Conversion {
                        quantity: f64::from_bits(*quantity),
                        source,
                        target,
                        result: f64::from_bits(*result),
                    }
                    .message(format::number),
                );
            }
        };
        signature
            .as_ref()
            .map_or(value.clone(), |signature| format!("{signature} = {value}"))
    }
}

enum Readout {
    Fixed(String),
    Owned(seeddesk_app_services::regional::OwnedMessage),
    Detailed(seeddesk_app_services::regional::OwnedMessage, String),
}
impl Readout {
    fn render(self) -> String {
        match self {
            Self::Fixed(text) => text,
            Self::Owned(message) => crate::locale::render(&message),
            Self::Detailed(message, detail) => {
                format!("{}\n{detail}", crate::locale::render(&message))
            }
        }
    }
}

impl Analysis {
    pub fn of(input: &str, angle: Angle) -> Self {
        Self::after(None, input, angle, &[])
    }

    pub fn after(
        answer: Option<f64>,
        input: &str,
        angle: Angle,
        definitions: &[Definition],
    ) -> Self {
        let answer = answer.map(Answer::from_value);
        Self::after_answer(answer.as_ref(), input, angle, definitions)
    }

    pub fn after_answer(
        answer: Option<&Answer>,
        input: &str,
        angle: Angle,
        definitions: &[Definition],
    ) -> Self {
        match std::panic::catch_unwind(|| Self::after_inner(answer, input, angle, definitions)) {
            Ok(analysis) => analysis,
            Err(panic) => {
                match panic.downcast::<seeddesk_app_storage::guarded_stack::Unavailable>() {
                    Ok(reason) => {
                        let mut analysis = Self::after_inner(None, "", angle, &[]);
                        analysis.outcome = Outcome::Trouble {
                            message: reason.0.into(),
                            start: 0,
                            end: input.len(),
                        };
                        analysis
                    }
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
        }
    }

    fn after_inner(
        answer: Option<&Answer>,
        input: &str,
        angle: Angle,
        definitions: &[Definition],
    ) -> Self {
        let empty = Self {
            statement: None,
            path: None,
            definition: None,
            complex: false,
            members: Vec::new(),
            vectors: None,
            space: None,
            symbolic_answer: None,
            answer_is_exact: false,
            outcome: Outcome::Nothing,
            angle,
        };
        if input.trim().is_empty() {
            return empty;
        }
        if input.eq_ignore_ascii_case("made by") {
            return Self {
                outcome: Outcome::Credit,
                ..empty
            };
        }
        if let Some(query) = crate::queries::read(input) {
            return Self {
                outcome: match query {
                    Ok(answer) => Outcome::Query(answer),
                    Err(message) => Outcome::Trouble {
                        message,
                        start: 0,
                        end: input.len(),
                    },
                },
                ..empty
            };
        }
        match read_line_with_answer_info(input, answer, definitions) {
            Ok((Line::Statement(statement), flags)) => {
                Self::worked_out(statement, input, angle, flags)
            }
            Ok((Line::Path(path), _)) => Self::traced(path, input, angle),
            Ok((Line::Vectors(vectors), _)) => Self::flowing(vectors, angle),
            Ok((Line::Space(space), _)) => Self::through_space(space, input, angle),
            Ok((Line::Solid(solid), _)) => Self::in_space(solid, input, angle),
            Ok((Line::Definition(definition), flags)) => {
                Self::defining(definition, input, angle, flags)
            }
            Err(error) => Self {
                outcome: Outcome::Trouble {
                    message: error.message,
                    start: error.start,
                    end: error.end,
                },
                ..empty
            },
        }
    }

    fn defining(definition: Definition, input: &str, angle: Angle, flags: ReadFlags) -> Self {
        let axes = [Expr::Variable(Var::X), Expr::Variable(Var::Y)];
        let shown = match definition.parameters.len() {
            count @ 0..=2 => Self::worked_out(
                Statement {
                    left: definition.placed(&axes[..count], 0),
                    right: None,
                },
                input,
                angle,
                flags,
            ),
            _ => Self {
                statement: None,
                path: None,
                definition: None,
                complex: false,
                members: Vec::new(),
                vectors: None,
                space: None,
                symbolic_answer: None,
                answer_is_exact: false,
                outcome: Outcome::Nothing,
                angle,
            },
        };
        if matches!(shown.outcome, Outcome::Trouble { .. }) {
            return shown;
        }
        Self {
            definition: Some(definition),
            ..shown
        }
    }

    fn worked_out(mut statement: Statement, input: &str, angle: Angle, flags: ReadFlags) -> Self {
        if let Some(analysis) = Self::family(&statement, input, angle) {
            return analysis;
        }
        if let Some(analysis) = Self::orbiting(&statement, input, angle) {
            return analysis;
        }
        if statement.is_complex() {
            return Self::worked_out_in_the_plane(statement, input, angle, flags);
        }
        let empty = Self {
            statement: None,
            path: None,
            definition: None,
            complex: false,
            members: Vec::new(),
            vectors: None,
            space: None,
            symbolic_answer: None,
            answer_is_exact: false,
            outcome: Outcome::Nothing,
            angle,
        };
        let variables = statement.variables();
        let sides = [Some(&statement.left), statement.right.as_ref()];
        if let Some(message) = overlong_counting(sides.into_iter().flatten(), false, angle) {
            return Self {
                outcome: Outcome::Trouble {
                    message,
                    start: 0,
                    end: input.len(),
                },
                ..empty
            };
        }
        if !variables.is_empty() {
            settle_counting(&mut statement.left, angle);
            crate::expr::classify_powers(&mut statement.left);
            if let Some(right) = &mut statement.right {
                settle_counting(right, angle);
                crate::expr::classify_powers(right);
            }
        }
        let outcome = match (
            statement.is_equation(),
            variables.single(),
            variables.count(),
        ) {
            (false, _, 0) => Outcome::Value(exact::value(&statement.left, angle)),
            (false, Some(var), _) if flags.used_lossy_literal => Outcome::Curve {
                var,
                zeros: from_search(|value| difference(&statement, Point::of(var, value), angle)),
            },
            (false, Some(var), _) => Outcome::Curve {
                var,
                zeros: solve(&statement, var, angle),
            },
            (false, _, _) if is_escape(&statement.left) => Outcome::Escape,
            (false, _, _) if is_phase(&statement.left) => Outcome::Phase,
            (false, _, _) => Outcome::Field,
            (true, _, 0) => Outcome::Truth(truth(&statement, angle, flags)),
            (true, Some(var), _) if flags.used_lossy_literal => Outcome::Solved {
                var,
                solution: from_search(|value| difference(&statement, Point::of(var, value), angle)),
            },
            (true, Some(var), _) => Outcome::Solved {
                var,
                solution: solve(&statement, var, angle),
            },
            (true, _, _) if flags.used_lossy_literal => Outcome::Implicit,
            (true, _, _) => match solve::solve_two_var_identity(&statement, angle, false) {
                Some(proven) => Outcome::Identity { proven },
                None => Outcome::Implicit,
            },
        };
        let (symbolic_answer, answer_is_exact) =
            compute_symbolic_answer(&statement, &outcome, angle, flags);
        Self {
            statement: Some(statement),
            path: None,
            definition: None,
            complex: false,
            members: Vec::new(),
            vectors: None,
            space: None,
            symbolic_answer,
            answer_is_exact,
            outcome,
            angle,
        }
    }

    /// Evaluates a statement over the complex numbers (constants give complex values/equality; 2
    /// vars or `z` give a plane field).
    /// 1-var curves are drawn and root-searched where real, and 1-var equations where both sides
    /// equal the same real number.
    fn worked_out_in_the_plane(
        mut statement: Statement,
        input: &str,
        angle: Angle,
        flags: ReadFlags,
    ) -> Self {
        let variables = statement.variables();
        let sides = [Some(&statement.left), statement.right.as_ref()];
        if let Some(message) = overlong_counting(sides.into_iter().flatten(), false, angle) {
            return Self {
                statement: None,
                path: None,
                definition: None,
                complex: false,
                members: Vec::new(),
                vectors: None,
                space: None,
                symbolic_answer: None,
                answer_is_exact: false,
                outcome: Outcome::Trouble {
                    message,
                    start: 0,
                    end: input.len(),
                },
                angle,
            };
        }
        if !variables.is_empty() {
            settle_counting(&mut statement.left, angle);
            crate::expr::classify_powers(&mut statement.left);
            if let Some(right) = &mut statement.right {
                settle_counting(right, angle);
                crate::expr::classify_powers(right);
            }
        }
        let outcome = match (
            statement.is_equation(),
            variables.single(),
            variables.count(),
        ) {
            (false, _, 0) => {
                let value = worked_in_the_plane(&statement.left, angle);
                if value.is_real() {
                    Outcome::Value(value.re)
                } else {
                    Outcome::Complex {
                        re: value.re,
                        im: value.im,
                    }
                }
            }
            (true, _, 0) => Outcome::Truth(truth_in_the_plane(&statement, angle, flags)),
            (false, Some(var), _) => Outcome::Curve {
                var,
                zeros: searched_in_the_plane(&statement, var, angle),
            },
            (true, Some(var), _) if flags.used_lossy_literal => Outcome::Solved {
                var,
                solution: searched_in_the_plane(&statement, var, angle),
            },
            (true, Some(var), _) => Outcome::Solved {
                var,
                solution: solve::solve_complex_1d(&statement, var, angle)
                    .unwrap_or_else(|| searched_in_the_plane(&statement, var, angle)),
            },
            (false, _, _) if is_escape(&statement.left) => Outcome::Escape,
            (false, _, _) if crate::realness::real(&statement.left) => Outcome::Field,
            (true, _, _) if flags.used_lossy_literal => Outcome::Domain { equation: true },
            (true, _, _) => match solve::solve_two_var_identity(&statement, angle, true) {
                Some(proven) => Outcome::Identity { proven },
                None => Outcome::Domain { equation: true },
            },
            (false, _, _) => Outcome::Domain { equation: false },
        };
        Self {
            statement: Some(statement),
            path: None,
            definition: None,
            complex: true,
            members: Vec::new(),
            vectors: None,
            space: None,
            symbolic_answer: None,
            answer_is_exact: false,
            outcome,
            angle,
        }
    }

    /// A line that is an orbit — or what is wrong with it. Nothing when the
    /// line holds no orbit at all. With `x` or `y` in it, it is drawn; with
    /// neither, its answer is the cycle it settles into, each value once.
    fn orbiting(statement: &Statement, input: &str, angle: Angle) -> Option<Self> {
        const WHOLE_LINE: &str = "An orbit is the whole line, never part of a calculation";
        let trouble = |message: crate::locale::Error| Self {
            statement: None,
            path: None,
            definition: None,
            complex: false,
            members: Vec::new(),
            vectors: None,
            space: None,
            symbolic_answer: None,
            answer_is_exact: false,
            outcome: Outcome::Trouble {
                message,
                start: 0,
                end: input.len(),
            },
            angle,
        };
        let mut nested = false;
        let mut look = |expr: &Expr| {
            nested |= matches!(
                expr,
                Expr::Series {
                    kind: Series::Orbit,
                    ..
                }
            );
        };
        let Expr::Series {
            kind: Series::Orbit,
            term,
            from,
            to,
            ..
        } = &statement.left
        else {
            visit(&statement.left, &mut look);
            if let Some(right) = &statement.right {
                visit(right, &mut look);
            }
            return nested.then(|| trouble(crate::locale::error(WHOLE_LINE, &[])));
        };
        for part in [term, from, to] {
            crate::work::checkpoint();
            visit(part, &mut look);
        }
        if nested || statement.right.is_some() {
            return Some(trouble(crate::locale::error(WHOLE_LINE, &[])));
        }
        let complex = statement.left.is_complex();
        let variables = statement.left.variables();
        if complex && !variables.is_empty() {
            return Some(trouble(
                crate::locale::error("An orbit with i in it is drawn as points of the plane from its one start, so it cannot also use x, y or z", &[])
                    .to_owned(),
            ));
        }
        if variables.count() == 2 {
            return Some(trouble(
                crate::locale::error(
                    "An orbit is drawn as dots over x or over y, so it may use one but not both",
                    &[],
                )
                .to_owned(),
            ));
        }
        if let Some(message) = overlong_counting([&statement.left], false, angle) {
            return Some(trouble(message));
        }
        if complex {
            let steps = times_iterated(evaluate_within(to, Point::ORIGIN, angle, ANSWER_TERMS));
            if let Some(steps) = steps.filter(|steps| *steps > MOST_STEPS_IN_THE_PLANE) {
                return Some(trouble(crate::locale::error(
                    "An orbit in the plane takes at most {limit} steps, and this one takes {count}",
                    &[
                        (
                            "limit",
                            &(format::number(MOST_STEPS_IN_THE_PLANE as f64)).to_string(),
                        ),
                        ("count", &(format::number(steps as f64)).to_string()),
                    ],
                )));
            }
        }
        let outcome = match variables.single() {
            Some(var) => Outcome::Orbit { var },
            None if complex => {
                Outcome::Attractor(complex::orbit(&statement.left, angle, ANSWER_TERMS))
            }
            None => {
                let values = cycle(eval::orbit(
                    &statement.left,
                    Point::ORIGIN,
                    angle,
                    ANSWER_TERMS,
                ));
                match (values.first(), values.last()) {
                    (Some(&low), Some(&high)) if values.len() > MOST_SETTLED => {
                        Outcome::Unsettled {
                            steps: times_iterated(evaluate_within(
                                to,
                                Point::ORIGIN,
                                angle,
                                ANSWER_TERMS,
                            ))
                            .unwrap_or_default(),
                            count: values.len(),
                            low,
                            high,
                        }
                    }
                    _ => Outcome::List(
                        values
                            .into_iter()
                            .map(Complex::real)
                            .collect::<Vec<_>>()
                            .into(),
                    ),
                }
            }
        };
        Some(Self {
            statement: Some(statement.clone()),
            path: None,
            definition: None,
            complex,
            members: Vec::new(),
            vectors: None,
            space: None,
            symbolic_answer: None,
            answer_is_exact: false,
            outcome,
            angle,
        })
    }

    fn family(statement: &Statement, input: &str, angle: Angle) -> Option<Self> {
        const MOST: u64 = 64;
        let trouble = |message: crate::locale::Error| Self {
            statement: None,
            path: None,
            definition: None,
            complex: false,
            members: Vec::new(),
            vectors: None,
            space: None,
            symbolic_answer: None,
            answer_is_exact: false,
            outcome: Outcome::Trouble {
                message,
                start: 0,
                end: input.len(),
            },
            angle,
        };
        let mut nested = false;
        let mut look = |expr: &Expr| {
            nested |= matches!(
                expr,
                Expr::Series {
                    kind: Series::Family,
                    ..
                }
            );
        };
        let Expr::Series {
            kind: Series::Family,
            slot,
            term,
            from,
            to,
        } = &statement.left
        else {
            visit(&statement.left, &mut look);
            if let Some(right) = &statement.right {
                visit(right, &mut look);
            }
            return nested.then(|| {
                trouble(crate::locale::error(
                    "A family is the whole line, never part of a calculation",
                    &[],
                ))
            });
        };
        visit(term, &mut look);
        if nested || statement.right.is_some() {
            return Some(trouble(crate::locale::error(
                "A family is the whole line, never part of a calculation",
                &[],
            )));
        }
        let fixed =
            |bound: &Expr| bound.variables().is_empty() && bound.outermost_index().is_none();
        if !fixed(from) || !fixed(to) {
            return Some(trouble(crate::locale::error(
                "Where a family starts and stops counting have to be numbers",
                &[],
            )));
        }
        let first = exact::value(from, angle);
        let Some(count) = term_count(first, exact::value(to, angle)) else {
            return Some(trouble(crate::locale::error(
                "Where a family starts and stops counting have to be numbers",
                &[],
            )));
        };
        let variables = term.variables();
        let complex = term.is_complex();
        // A few complex values are listed; too many to list are drawn, as
        // the points of the plane they are.
        if complex && variables.is_empty() && count > MOST {
            if count > MOST_STEPS_IN_THE_PLANE {
                return Some(trouble(crate::locale::error(
                    "family draws at most {limit} points of the plane, and this one has {count}",
                    &[
                        (
                            "limit",
                            &(format::number(MOST_STEPS_IN_THE_PLANE as f64)).to_string(),
                        ),
                        ("count", &(format::number(count as f64)).to_string()),
                    ],
                )));
            }
            let points = complex::members(term, *slot, first, count, angle, ANSWER_TERMS);
            return Some(Self {
                statement: None,
                path: None,
                definition: None,
                complex: true,
                members: Vec::new(),
                vectors: None,
                space: None,
                symbolic_answer: None,
                answer_is_exact: false,
                outcome: Outcome::Points(points),
                angle,
            });
        }
        if count > MOST {
            return Some(trouble(crate::locale::error(
                "family draws at most {MOST} members, and this one has {count}",
                &[
                    ("MOST", &(MOST).to_string()),
                    ("count", &(count).to_string()),
                ],
            )));
        }
        if variables.count() == 2 {
            return Some(trouble(crate::locale::error(
                "A family is drawn as curves, so its term may use x or y but not both",
                &[],
            )));
        }
        // Every member is a copy of the term, and all of them together are
        // held to what one line may copy into itself.
        let mut allowance = crate::expr::LINE_EXPANSION;
        let members: Option<Vec<Expr>> = (0..count)
            .map(|step| {
                let mut member = derive::substitute_within(
                    term,
                    By::Index(*slot),
                    &Expr::Number(first + step as f64),
                    derive::Substitution {
                        source_depth: *slot,
                        destination_depth: *slot,
                        eliminated: Some(*slot),
                    },
                    &mut allowance,
                )?;
                settle_counting(&mut member, angle);
                crate::expr::classify_powers(&mut member);
                Some(member)
            })
            .collect();
        let Some(members) = members else {
            return Some(trouble(crate::locale::error(
                "{name} grows too large to work out here",
                &[("name", Series::Family.name())],
            )));
        };
        let outcome = match variables.single() {
            Some(var) => Outcome::Family {
                var,
                count: members.len(),
                from: first,
            },
            None => Outcome::List(
                members
                    .iter()
                    .map(|member| {
                        if complex {
                            worked_in_the_plane(member, angle)
                        } else {
                            Complex::real(exact::value(member, angle))
                        }
                    })
                    .collect::<Vec<_>>()
                    .into(),
            ),
        };
        Some(Self {
            statement: None,
            path: None,
            definition: None,
            complex,
            members,
            vectors: None,
            space: None,
            symbolic_answer: None,
            answer_is_exact: false,
            outcome,
            angle,
        })
    }

    /// A field of arrows, with every series in it that the plane does not
    /// move worked out once.
    fn flowing(mut vectors: Vectors, angle: Angle) -> Self {
        settle_counting(&mut vectors.x, angle);
        crate::expr::classify_powers(&mut vectors.x);
        settle_counting(&mut vectors.y, angle);
        crate::expr::classify_powers(&mut vectors.y);
        for (across, up) in &mut vectors.starts {
            crate::work::checkpoint();
            *across = Expr::Number(exact::value(across, angle));
            *up = Expr::Number(exact::value(up, angle));
        }
        Self {
            statement: None,
            path: None,
            definition: None,
            complex: false,
            members: Vec::new(),
            vectors: Some(vectors),
            space: None,
            symbolic_answer: None,
            answer_is_exact: false,
            outcome: Outcome::Vectors,
            angle,
        }
    }

    fn through_space(space: Space, input: &str, angle: Angle) -> Self {
        let trouble = |message: crate::locale::Error| Self {
            statement: None,
            path: None,
            definition: None,
            complex: false,
            members: Vec::new(),
            vectors: None,
            space: None,
            symbolic_answer: None,
            answer_is_exact: false,
            outcome: Outcome::Trouble {
                message,
                start: 0,
                end: input.len(),
            },
            angle,
        };
        let parts = || {
            space
                .parts
                .iter()
                .chain(space.starts.iter().flatten())
                .chain([&space.from, &space.to])
        };
        if parts().any(Expr::is_complex) {
            return trouble(crate::locale::error(
                "A curve through space is drawn over the real numbers, with no i in it",
                &[],
            ));
        }
        if let Some(message) = overlong_counting(parts(), true, angle) {
            return trouble(message);
        }
        let from = exact::value(&space.from, angle);
        let to = exact::value(&space.to, angle);
        if !(from.is_finite() && to.is_finite()) {
            return trouble(crate::locale::error(
                "Where t starts and stops have to be numbers",
                &[],
            ));
        }
        if to < from {
            return trouble(crate::locale::error(
                "t has to stop after it starts, and {end} is before {start}",
                &[
                    ("end", &(format::number(to)).to_string()),
                    ("start", &(format::number(from)).to_string()),
                ],
            ));
        }
        let mut parts: Vec<Expr> = space.parts;
        for part in &mut parts {
            settle_counting(part, angle);
            crate::expr::classify_powers(part);
        }
        let mut curves = Vec::new();
        let mut stopped: Option<f64> = None;
        if space.flows {
            let each = MOST_SPACE_POINTS / space.starts.len().max(1);
            for start in &space.starts {
                crate::work::checkpoint();
                let start = [0, 1, 2].map(|part| exact::value(&start[part], angle));
                let (kept, broke) =
                    eval::space_flow(&parts, start, (from, to), angle, each / SPACE_SMOOTHING);
                if broke.is_some() {
                    let at = kept.last().map_or(from, |kept| kept.time);
                    stopped = Some(stopped.map_or(at, |earlier: f64| earlier.min(at)));
                }
                curves.push(smoothed(&kept, each));
            }
        } else {
            let mut curve = SpaceCurve {
                points: Vec::with_capacity(SPACE_PATH_STEPS + 1),
                times: Vec::with_capacity(SPACE_PATH_STEPS + 1),
            };
            for step in 0..=SPACE_PATH_STEPS {
                crate::work::checkpoint();
                let t = (to - from).mul_add(step as f64 / SPACE_PATH_STEPS as f64, from);
                curve.points.push(eval::space_path(&parts, t, angle));
                curve.times.push(t);
            }
            curves.push(curve);
        }
        let mut low = [f64::INFINITY; 3];
        let mut high = [f64::NEG_INFINITY; 3];
        for point in curves.iter().flat_map(|curve| &curve.points) {
            if point.iter().all(|value| value.is_finite()) {
                for axis in 0..3 {
                    low[axis] = low[axis].min(point[axis]);
                    high[axis] = high[axis].max(point[axis]);
                }
            }
        }
        let count = curves.len();
        Self {
            statement: None,
            path: None,
            definition: None,
            complex: false,
            members: Vec::new(),
            vectors: None,
            space: Some(Arc::new(Spatial { curves, low, high })),
            symbolic_answer: None,
            answer_is_exact: false,
            outcome: Outcome::Space {
                from,
                to,
                flows: space.flows,
                curves: count,
                stopped,
            },
            angle,
        }
    }

    fn in_space(solid: Solid, input: &str, angle: Angle) -> Self {
        let trouble = |message: crate::locale::Error| Self {
            statement: None,
            path: None,
            definition: None,
            complex: false,
            members: Vec::new(),
            vectors: None,
            space: None,
            symbolic_answer: None,
            answer_is_exact: false,
            outcome: Outcome::Trouble {
                message,
                start: 0,
                end: input.len(),
            },
            angle,
        };
        let mut statement = solid.statement;
        if statement.is_complex() {
            return trouble(crate::locale::error(
                "A shape in space is drawn over the real numbers, with no i in it",
                &[],
            ));
        }
        let sides = [Some(&statement.left), statement.right.as_ref()];
        if let Some(message) = overlong_counting(sides.into_iter().flatten(), true, angle) {
            return trouble(message);
        }
        let reach = exact::value(&solid.reach, angle);
        if !(reach.is_finite() && reach > 0.0) {
            return trouble(crate::locale::error(
                "How far a shape in space reaches has to be a number above nought",
                &[],
            ));
        }
        settle_counting(&mut statement.left, angle);
        crate::expr::classify_powers(&mut statement.left);
        if let Some(right) = &mut statement.right {
            settle_counting(right, angle);
            crate::expr::classify_powers(right);
        }
        let escape = match (&statement.left, &statement.right) {
            (Expr::Flow(flow), None) if flow.motion == crate::expr::Motion::Escape => {
                Some(exact::value(&flow.to, angle)).filter(|times| times.is_finite())
            }
            _ => None,
        };
        Self {
            statement: Some(statement),
            path: None,
            definition: None,
            complex: false,
            members: Vec::new(),
            vectors: None,
            space: None,
            symbolic_answer: None,
            answer_is_exact: false,
            outcome: Outcome::Solid { reach, escape },
            angle,
        }
    }

    /// How far below nought a shape in space is at one point of it: inside
    /// where it is below nought, as the card's `shape` is.
    pub fn shape_at(&self, point: [f64; 3]) -> f64 {
        let (Some(statement), Outcome::Solid { escape, .. }) = (&self.statement, &self.outcome)
        else {
            return f64::NAN;
        };
        let side = |expr: &Expr| eval::space_value(expr, point, self.angle);
        match (&statement.right, escape) {
            (Some(right), _) => side(&statement.left) - side(right),
            (None, Some(times)) => {
                let steps = side(&statement.left);
                if steps.is_nan() {
                    -0.5
                } else {
                    (times - 0.5) - steps
                }
            }
            (None, None) => side(&statement.left),
        }
    }

    pub fn space_box(&self) -> Option<([f64; 3], [f64; 3])> {
        match (&self.space, &self.outcome) {
            (Some(spatial), _) => Some((spatial.low, spatial.high)),
            (None, Outcome::Solid { reach, .. }) => Some(([-reach; 3], [*reach; 3])),
            _ => None,
        }
    }

    pub fn starts(&self) -> Vec<(f64, f64)> {
        self.vectors.as_ref().map_or_else(Vec::new, |vectors| {
            vectors
                .starts
                .iter()
                .map(|(across, up)| {
                    (
                        evaluate(across, Point::ORIGIN, self.angle),
                        evaluate(up, Point::ORIGIN, self.angle),
                    )
                })
                .collect()
        })
    }

    pub fn arrow(&self, at: Point) -> (f64, f64) {
        self.vectors
            .as_ref()
            .map_or((f64::NAN, f64::NAN), |vectors| {
                (
                    evaluate(&vectors.x, at, self.angle),
                    evaluate(&vectors.y, at, self.angle),
                )
            })
    }

    pub fn member(&self, index: usize, at: Point) -> f64 {
        let Some(member) = self.members.get(index) else {
            return f64::NAN;
        };
        if self.complex {
            real_part(complex::evaluate(member, at, self.angle, SAMPLE_TERMS))
        } else {
            evaluate(member, at, self.angle)
        }
    }

    /// The complex difference between the two sides at one point of the
    /// plane, or the value there when there is one side.
    pub fn sample_complex(&self, at: Point) -> Complex {
        let Some(statement) = &self.statement else {
            return Complex::real(f64::NAN);
        };
        let left = complex::evaluate(&statement.left, at, self.angle, SAMPLE_TERMS);
        statement.right.as_ref().map_or(left, |right| {
            left.minus(complex::evaluate(right, at, self.angle, SAMPLE_TERMS))
        })
    }

    /// A path: where its `t` runs, and its parts with every series in them
    /// that `t` does not move worked out once.
    fn traced(mut path: Path, input: &str, angle: Angle) -> Self {
        let trouble = |message: crate::locale::Error| Self {
            statement: None,
            path: None,
            definition: None,
            complex: false,
            members: Vec::new(),
            vectors: None,
            space: None,
            symbolic_answer: None,
            answer_is_exact: false,
            outcome: Outcome::Trouble {
                message,
                start: 0,
                end: input.len(),
            },
            angle,
        };
        if let Some(message) =
            overlong_counting([&path.x, &path.y, &path.from, &path.to], true, angle)
        {
            return trouble(message);
        }
        let from = exact::value(&path.from, angle);
        let to = exact::value(&path.to, angle);
        if !(from.is_finite() && to.is_finite()) {
            return trouble(crate::locale::error(
                "Where t starts and stops have to be numbers",
                &[],
            ));
        }
        if to < from {
            return trouble(crate::locale::error(
                "t has to stop after it starts, and {end} is before {start}",
                &[
                    ("end", &(format::number(to)).to_string()),
                    ("start", &(format::number(from)).to_string()),
                ],
            ));
        }
        settle_counting(&mut path.x, angle);
        crate::expr::classify_powers(&mut path.x);
        settle_counting(&mut path.y, angle);
        crate::expr::classify_powers(&mut path.y);
        Self {
            statement: None,
            path: Some(path),
            definition: None,
            complex: false,
            members: Vec::new(),
            vectors: None,
            space: None,
            symbolic_answer: None,
            answer_is_exact: false,
            outcome: Outcome::Path { from, to },
            angle,
        }
    }

    /// Time bounds for the plot's time slider: a `Space` curve's range, or a `Phase`/`Field` flow
    /// whose start and stop times are constant across the plane.
    pub fn time_span(&self) -> Option<(f64, f64)> {
        match &self.outcome {
            Outcome::Space { from, to, .. } => Some((*from, *to)),
            Outcome::Phase | Outcome::Field => {
                let Some(Statement {
                    left: Expr::Flow(flow),
                    right: None,
                }) = &self.statement
                else {
                    return None;
                };
                // Only a flow runs through time; an iteration counts steps.
                if flow.motion != crate::expr::Motion::Flow {
                    return None;
                }
                let fixed = |bound: &Expr| {
                    (bound.variables().is_empty() && bound.outermost_index().is_none())
                        .then(|| evaluate(bound, Point::ORIGIN, self.angle))
                        .filter(|value| value.is_finite())
                };
                Some((fixed(&flow.from)?, fixed(&flow.to)?))
            }
            _ => None,
        }
    }

    pub fn phase(&self, at: Point) -> Option<(f64, f64)> {
        let Some(Statement {
            left: Expr::Flow(flow),
            ..
        }) = &self.statement
        else {
            return None;
        };
        let ended = eval::flow_end(flow, at, self.angle)?;
        Some((ended[0], *ended.get(1)?))
    }

    pub fn trace(&self, t: f64) -> (f64, f64) {
        self.path.as_ref().map_or((f64::NAN, f64::NAN), |path| {
            (
                evaluate_along(&path.x, t, self.angle),
                evaluate_along(&path.y, t, self.angle),
            )
        })
    }

    pub const fn path_range(&self) -> Option<(f64, f64)> {
        match self.outcome {
            Outcome::Path { from, to } => Some((from, to)),
            _ => None,
        }
    }

    /// Difference `LHS - RHS` (or expression value) needed for solving and implicit contours;
    /// one-name equations draw [`Self::side`] twice instead.
    pub fn sample(&self, at: Point) -> f64 {
        if self.complex {
            return real_part(self.sample_complex(at));
        }
        self.statement
            .as_ref()
            .map_or(f64::NAN, |statement| difference(statement, at, self.angle))
    }

    pub fn points(&self) -> &[Complex] {
        match &self.outcome {
            Outcome::Attractor(points) | Outcome::Points(points) => points,
            _ => &[],
        }
    }

    pub fn orbit(&self, along: f64) -> Vec<f64> {
        let (Some(statement), Outcome::Orbit { var }) = (&self.statement, &self.outcome) else {
            return Vec::new();
        };
        eval::orbit(
            &statement.left,
            Point::of(*var, along),
            self.angle,
            SAMPLE_TERMS,
        )
    }

    pub fn side(&self, side: EquationSide, at: Point) -> f64 {
        let Some(statement) = &self.statement else {
            return f64::NAN;
        };
        let expression = match side {
            EquationSide::Left => &statement.left,
            EquationSide::Right => {
                let Some(right) = &statement.right else {
                    return f64::NAN;
                };
                right
            }
        };
        if self.complex {
            return real_part(complex::evaluate(expression, at, self.angle, SAMPLE_TERMS));
        }
        evaluate(expression, at, self.angle)
    }

    pub const fn drawing(&self) -> Option<Drawing> {
        match &self.outcome {
            Outcome::Curve { var, .. } => Some(Drawing::Curve(*var)),
            Outcome::Solved { var, .. } => Some(Drawing::Equation(*var)),
            Outcome::Field => Some(Drawing::Field),
            Outcome::Implicit => Some(Drawing::Contour),
            Outcome::Path { .. } => Some(Drawing::Path),
            Outcome::Domain { .. } => Some(Drawing::Domain),
            Outcome::Escape => Some(Drawing::Escape),
            Outcome::Family { var, .. } => Some(Drawing::Family(*var)),
            Outcome::Vectors => Some(Drawing::Vectors),
            Outcome::Orbit { var } => Some(Drawing::Orbit(*var)),
            Outcome::Attractor(_) | Outcome::Points(_) => Some(Drawing::Cloud),
            Outcome::Phase => Some(Drawing::Phase),
            Outcome::Space { .. } => Some(Drawing::Space),
            Outcome::Solid { .. } => Some(Drawing::Solid),
            _ => None,
        }
    }

    pub fn marked(&self) -> &[f64] {
        match &self.outcome {
            Outcome::Curve { zeros, .. }
            | Outcome::Solved {
                solution: zeros, ..
            } => match zeros {
                Solution::Values { values, .. } | Solution::Certified { values, .. } => values,
                // A count that could not be written as numbers marks nothing:
                // any place it marked would be one the solver did not find.
                Solution::EveryDefinedValue
                | Solution::CheckedValues
                | Solution::NoValue
                | Solution::Regions { .. }
                | Solution::OnIntervals
                | Solution::Unresolved { .. } => &[],
            },
            _ => &[],
        }
    }

    /// Unique solution as `Some(f64)` only when certified to have total count == 1; an uncertified
    /// search finding one root returns `None`.
    pub fn single_solution(&self) -> Option<f64> {
        let Outcome::Solved { solution, .. } = &self.outcome else {
            return None;
        };
        match solution {
            Solution::Certified {
                values, total: 1, ..
            } => match values.as_slice() {
                [only] if only.is_finite() => Some(*only),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn answer(&self) -> String {
        self.answer_with(false)
    }

    fn answer_with(&self, copied: bool) -> String {
        if copied {
            let mut preferences = seeddesk_app_services::regional::preferences();
            preferences.language = seeddesk_app_services::regional::Language::English;
            return seeddesk_app_services::regional::with_preferences(&preferences, || {
                self.answer_display(true).render()
            });
        }
        self.answer_display(false).render()
    }
    fn answer_display(&self, copied: bool) -> Readout {
        let number = if copied {
            format::copied_number
        } else {
            format::number
        };
        let complex = if copied {
            format::copied_complex
        } else {
            format::complex
        };
        if let Some(definition) = &self.definition {
            let signature = definition.signature();
            let value = if copied {
                self.copied_value()
            } else {
                self.shown_value_with(number, complex)
            };
            if !copied
                && (signature.len() > 4096
                    || value.as_ref().is_some_and(|value| value.len() > 4096))
            {
                let detail = value.map_or_else(
                    || signature.clone(),
                    |value| format!("{signature} = {value}"),
                );
                return Readout::Detailed(
                    crate::locale::owned("Press Enter to keep this definition.", &[], None),
                    detail,
                );
            }
            return match value {
                Some(value) => Readout::Owned(crate::locale::owned(
                    "{signature} = {value} — enter keeps it",
                    &[
                        ("signature", &(definition.signature()).to_string()),
                        ("value", &(value).to_string()),
                    ],
                    None,
                )),
                None => Readout::Owned(crate::locale::owned(
                    "{signature} — enter keeps it",
                    &[("signature", &(definition.signature()).to_string())],
                    None,
                )),
            };
        }
        match &self.outcome {
            Outcome::Nothing => Readout::Fixed(String::new()),
            Outcome::Trouble { message, .. } => Readout::Fixed(crate::locale::owned_error(message)),
            Outcome::Query(answer) => Readout::Owned(answer.message(number)),
            Outcome::Value(value) => Readout::Fixed(format!("= {}", number(*value))),
            Outcome::Complex { re, im } => Readout::Fixed(format!("= {}", complex(*re, *im))),
            Outcome::Credit => Readout::Fixed("Brotcrunsher".to_owned()),
            Outcome::Truth(Truth::True) => Readout::Owned(crate::locale::owned("true", &[], None)),
            Outcome::Truth(Truth::False) => Readout::Owned(crate::locale::owned("false", &[], None)),
            Outcome::Truth(Truth::Checked) => Readout::Owned(crate::locale::owned(
                "true to every digit checked; not proven",
                &[],
                None,
            )),
            Outcome::Truth(Truth::Undefined) => Readout::Owned(crate::locale::owned("neither true nor false", &[], None)),
            Outcome::Curve { var, zeros } => curve_answer(*var, zeros, copied),
            Outcome::Field => {
                Readout::Owned(crate::locale::owned("a value at every point — drawn as colour, with its zero line", &[], None))
            }
            Outcome::Solved { var, solution } => solution_answer(*var, solution, copied),
            Outcome::Implicit => Readout::Owned(crate::locale::owned("drawn where the two sides are equal", &[], None)),
            Outcome::Identity { proven: true } => Readout::Owned(crate::locale::owned(
                "true wherever both original sides are defined",
                &[],
                None,
            )),
            Outcome::Identity { proven: false } => Readout::Owned(crate::locale::owned(
                "holds at every value checked; not proven",
                &[],
                None,
            )),
            Outcome::Path { from, to } => Readout::Owned(crate::locale::owned("a path, traced as t runs from {start} to {end}", &[("start", &(number(*from)).to_string()), ("end", &(number(*to)).to_string())], None)),
            Outcome::Domain { equation: false } => {
                Readout::Owned(crate::locale::owned("a complex value at every point — its direction as hue, its size as brightness", &[], None))
            }
            Outcome::Domain { equation: true } => {
                Readout::Owned(crate::locale::owned("the two sides are equal where every colour meets", &[], None))
            }
            Outcome::Escape => {
                Readout::Owned(crate::locale::owned("how many steps each point takes to run away — the dark ones never do", &[], None))
            }
            Outcome::Family { count, from, .. } => Readout::Owned(crate::locale::owned("{count} curves, counting from {start} to {end}", &[("count", &(count).to_string()), ("start", &(number(*from)).to_string()), ("end", &(number(*from + (*count as f64 - 1.0))).to_string())], Some(*count as u64))),
            Outcome::List(values) => Readout::Fixed(format!("= {}", if copied {
                copied_list(values)
            } else {
                listed_with(values, complex)
            })),
            Outcome::Unsettled { steps, count, low, high } => Readout::Owned(crate::locale::owned("no repeating cycle within {steps} steps; {count} different values between {low} and {high}", &[("steps", &(number(*steps as f64)).to_string()), ("count", &(number(*count as f64)).to_string()), ("low", &(number(*low)).to_string()), ("high", &(number(*high)).to_string())], None)),
            Outcome::Points(points) => Readout::Owned(crate::locale::owned("{count} points of the plane, one for every member with a value — brighter where they crowd", &[("count", &(number(points.len() as f64)).to_string())], Some(points.len() as u64))),
            Outcome::Attractor(points) => Readout::Owned(crate::locale::owned("where the iteration settles in the plane — {count} points, brighter where it comes back more often", &[("count", &(number(points.len() as f64)).to_string())], Some(points.len() as u64))),
            Outcome::Orbit { var } => Readout::Owned(crate::locale::owned("where the iteration settles, for every {variable} — brighter where it comes back more often", &[("variable", var.name())], None)),
            Outcome::Solid {
                escape: Some(_), ..
            } => Readout::Owned(crate::locale::owned(
                "the points of space that never run away — drag to turn them",
                &[],
                None,
            )),
            Outcome::Solid { .. } => Readout::Owned(crate::locale::owned(
                "a shape in space — drag to turn it",
                &[],
                None,
            )),
            Outcome::Phase => Readout::Owned(crate::locale::owned(
                "a flow from every point, coloured by the two values it ends at",
                &[],
                None,
            )),
            Outcome::Space {
                from,
                to,
                flows: false,
                ..
            } => Readout::Owned(crate::locale::owned(
                "a path through space, traced as t runs from {start} to {end}",
                &[("start", &number(*from)), ("end", &number(*to))],
                None,
            )),
            Outcome::Space {
                from,
                to,
                curves: 1,
                ..
            } => Readout::Owned(crate::locale::owned(
                "the path a flow takes through space as t runs from {start} to {end}",
                &[("start", &number(*from)), ("end", &number(*to))],
                None,
            )),
            Outcome::Space {
                from, to, curves, ..
            } => Readout::Owned(crate::locale::owned(
                "the paths a flow takes through space from {count} starts as t runs from {start} to {end}",
                &[
                    ("count", &curves.to_string()),
                    ("start", &number(*from)),
                    ("end", &number(*to)),
                ],
                None,
            )),
            Outcome::Vectors => match self.starts().as_slice() {
                [] => Readout::Owned(crate::locale::owned("a direction at every point — the arrows follow it, gold where it is fast", &[], None)),
                [(across, up)] => Readout::Owned(crate::locale::owned("a direction at every point, and the path through it from ({x}, {y})", &[("x", &(number(*across)).to_string()), ("y", &(number(*up)).to_string())], None)),
                starts => Readout::Owned(crate::locale::owned("a direction at every point, and the paths through it from {count} places", &[("count", &(starts.len()).to_string())], None)),
            },
        }
    }

    fn shown_value_with(
        &self,
        number: fn(f64) -> String,
        complex: fn(f64, f64) -> String,
    ) -> Option<String> {
        match &self.outcome {
            Outcome::Value(value) => Some(number(*value)),
            Outcome::Complex { re, im } => Some(complex(*re, *im)),
            Outcome::List(values) => Some(listed_with(values, complex)),
            _ => None,
        }
    }

    /// The complete numeric value for copying, independent of the screen's
    /// short list summary.
    fn copied_value(&self) -> Option<String> {
        match &self.outcome {
            Outcome::Value(value) => Some(format::copied_number(*value)),
            Outcome::Complex { re, im } => Some(format::copied_complex(*re, *im)),
            Outcome::List(values) => Some(copied_list(values)),
            _ => None,
        }
    }

    /// The quieter second line, for what the answer above it could not say in
    /// one line: where a search looked, and whether it found everything.
    pub fn note(&self) -> Option<String> {
        // A definition's answer is the name it keeps, so there is nothing
        // above for a note about zeros to be about.
        if self.definition.is_some() {
            return None;
        }
        if let Outcome::Space {
            stopped: Some(at), ..
        } = &self.outcome
        {
            return Some(crate::locale::message(
                "the flow could not go on past t = {time}: it ran off the end of the numbers or stood still",
                &[("time", &format::number(*at))],
            ));
        }
        let (solution, equation) = match &self.outcome {
            Outcome::Solved { solution, .. } => (solution, true),
            Outcome::Curve { zeros, .. } => (zeros, false),
            _ => return None,
        };
        match solution {
            Solution::Certified { values, total, .. } if *total > values.len() => {
                return Some(crate::locale::render(&crate::locale::owned(
                    "the {shown} nearest zero, of {count} in all",
                    &[("shown", &values.len().to_string())],
                    Some(*total as u64),
                )));
            }
            Solution::Unresolved {
                distinct_count: Some(count),
                ..
            } => {
                let key = if equation {
                    "exactly {count} distinct solutions"
                } else {
                    "exactly {count} distinct zeros"
                };
                return Some(crate::locale::render(&crate::locale::owned(
                    key,
                    &[],
                    Some(*count as u64),
                )));
            }
            _ => {}
        }
        let Solution::Values {
            values,
            complete,
            searched,
            more,
        } = solution
        else {
            return None;
        };
        let (from, to) = (*searched)?;
        if *complete {
            return None;
        }
        let key = if *more {
            "the ones nearest zero — searched from {start} to {end}"
        } else if values.is_empty() {
            "nothing found — searched from {start} to {end}"
        } else {
            "searched from {start} to {end}"
        };
        Some(crate::locale::message(
            key,
            &[
                ("start", &format::number(from)),
                ("end", &format::number(to)),
            ],
        ))
    }

    /// Whether the window should show the answer in full height.
    pub const fn is_plain_answer(&self) -> bool {
        self.definition.is_none()
            && matches!(
                self.outcome,
                Outcome::Value(_)
                    | Outcome::Complex { .. }
                    | Outcome::Truth(Truth::True | Truth::False | Truth::Undefined)
                    | Outcome::Credit
            )
    }

    pub const fn trouble_span(&self) -> Option<(usize, usize)> {
        match &self.outcome {
            Outcome::Trouble { start, end, .. } => Some((*start, *end)),
            _ => None,
        }
    }

    /// What this line would put on the clipboard, or leave behind in the
    /// history: an answer is its number, and a drawing is the line itself.
    pub fn recordable(&self) -> Option<String> {
        self.recordable_with(true)
    }

    /// The values of a list answer, which a copy writes out in full away
    /// from the window: there can be a million of them.
    pub fn listed(&self) -> Option<&Listed> {
        match &self.outcome {
            Outcome::List(values) if self.definition.is_none() => Some(values),
            _ => None,
        }
    }

    /// History copy of an entered line: same as [`Analysis::recordable`], except lists return an
    /// empty string because their values are stored in [`HistoryValue`] and formatted only on copy.
    pub fn kept_answer(&self) -> Option<String> {
        if self.listed().is_some() {
            return Some(String::new());
        }
        self.recordable()
    }

    pub fn history_value(&self) -> Option<HistoryValue> {
        let signature = self.definition.as_ref().map(Definition::signature);
        match &self.outcome {
            Outcome::Query(crate::queries::Answer::Conversion {
                quantity,
                source,
                target,
                result,
            }) => Some(HistoryValue::Conversion {
                quantity: quantity.to_bits(),
                source,
                target,
                result: result.to_bits(),
            }),
            Outcome::Value(value) => Some(HistoryValue::Real {
                bits: value.to_bits(),
                signature,
            }),
            Outcome::Complex { re, im } => Some(HistoryValue::Complex {
                re: re.to_bits(),
                im: im.to_bits(),
                signature,
            }),
            Outcome::List(values) if signature.is_none() => {
                Some(HistoryValue::List(values.clone()))
            }
            _ => None,
        }
    }
    pub fn history_message(&self) -> Option<seeddesk_app_services::regional::OwnedMessage> {
        if let Some(definition) = &self.definition {
            return self
                .shown_value_with(format::number, format::complex)
                .is_none()
                .then(|| {
                    if definition.signature().len() > 4096 {
                        return crate::locale::owned(
                            "Defined the following expression.",
                            &[],
                            None,
                        );
                    }
                    crate::locale::owned(
                        "defines {signature}",
                        &[("signature", &definition.signature())],
                        None,
                    )
                });
        }
        match self.answer_display(false) {
            Readout::Owned(message) => Some(message),
            Readout::Fixed(_) | Readout::Detailed(_, _) => None,
        }
    }
    pub fn history_detail(&self) -> Option<String> {
        self.definition
            .as_ref()
            .filter(|definition| definition.signature().len() > 4096)
            .filter(|_| {
                self.shown_value_with(format::number, format::complex)
                    .is_none()
            })
            .map(Definition::signature)
    }
    /// The same history entry painted on screen, in the person's region.
    pub fn history_display(&self) -> Option<String> {
        self.recordable_with(false)
    }

    fn recordable_with(&self, copied: bool) -> Option<String> {
        let value = || {
            if copied {
                self.copied_value()
            } else {
                self.shown_value_with(format::number, format::complex)
            }
        };
        if let Some(definition) = &self.definition {
            return Some(match value() {
                Some(value) => format!("{} = {value}", definition.signature()),
                None if copied => format!("defines {}", definition.signature()),
                None if definition.signature().len() > 4096 => format!(
                    "{}\n{}",
                    crate::locale::text("Defined the following expression."),
                    definition.signature()
                ),
                None => crate::locale::message(
                    "defines {signature}",
                    &[("signature", &definition.signature())],
                ),
            });
        }
        match &self.outcome {
            Outcome::Nothing | Outcome::Trouble { .. } => None,
            Outcome::Value(_) | Outcome::Complex { .. } | Outcome::List(_) => value(),
            _ => Some(self.answer_with(copied)),
        }
    }
}

/// How many points each step a flow through space keeps is drawn with: the
/// step's end, and the cubic through it and the end before it ([`flow::between`])
/// at the points between.
const SPACE_SMOOTHING: usize = 4;

/// The points a curve through space is drawn along, from the steps its flow
/// kept: each step's end, and between two ends the cubic that passes through
/// both at the speeds there, so a long step bends as the flow did.
fn smoothed(kept: &[eval::Kept], most: usize) -> SpaceCurve {
    let mut curve = SpaceCurve {
        points: Vec::with_capacity((kept.len() * SPACE_SMOOTHING).min(most)),
        times: Vec::with_capacity((kept.len() * SPACE_SMOOTHING).min(most)),
    };
    let Some(first) = kept.first() else {
        return curve;
    };
    curve.points.push(first.at);
    curve.times.push(first.time);
    for pair in kept.windows(2) {
        crate::work::checkpoint();
        let (before, after) = (&pair[0], &pair[1]);
        let length = after.time - before.time;
        for share in 1..SPACE_SMOOTHING {
            let share = share as f64 / SPACE_SMOOTHING as f64;
            let at = crate::flow::between(
                (&before.at, &after.at),
                (&before.rate, &after.rate),
                length,
                share,
            );
            curve.points.push([at[0], at[1], at[2]]);
            curve.times.push(length.mul_add(share, before.time));
        }
        curve.points.push(after.at);
        curve.times.push(after.time);
    }
    curve
}

/// Pre-evaluate series and prime counts with no `x`, `y`, or outer series variable once before
/// plotting.
/// Otherwise per-pixel evaluation hits [`SAMPLE_TERMS`] on expressions like `x·sum(1/n², n, 1,
/// 10⁶)` and fails to draw.
fn settle_counting(expr: &mut Expr, angle: Angle) {
    crate::work::grow(|| {
        let settled = match &*expr {
            Expr::Series { slot, .. } => {
                expr.variables().is_empty()
                    && expr
                        .outermost_index()
                        .is_none_or(|outermost| outermost >= *slot)
            }
            Expr::Flow(flow) => {
                expr.variables().is_empty()
                    && expr
                        .outermost_index()
                        .is_none_or(|outermost| outermost >= flow.slot)
            }
            Expr::Call {
                function: Function::PrimePi,
                ..
            } => expr.variables().is_empty() && expr.outermost_index().is_none(),
            _ => false,
        };
        if settled {
            *expr = if expr.is_complex() {
                constant_in_the_plane(complex::evaluate(expr, Point::ORIGIN, angle, ANSWER_TERMS))
            } else {
                Expr::Number(exact::value(expr, angle))
            };
            return;
        }
        match expr {
            Expr::Number(_)
            | Expr::Decimal { .. }
            | Expr::Constant(_)
            | Expr::Variable(_)
            | Expr::Index(_)
            | Expr::AngleUnit
            | Expr::Imaginary => {}
            Expr::Series { term, from, to, .. } => {
                settle_counting(term, angle);
                settle_counting(from, angle);
                settle_counting(to, angle);
            }
            Expr::Flow(flow) => {
                for part in flow
                    .rates
                    .iter_mut()
                    .chain(&mut flow.start)
                    .chain([&mut flow.from, &mut flow.to])
                    .chain(&mut flow.of)
                {
                    settle_counting(part, angle);
                }
            }
            Expr::Negate(inner) | Expr::Factorial(inner) => settle_counting(inner, angle),
            Expr::Binary { left, right, .. } => {
                settle_counting(left, angle);
                settle_counting(right, angle);
            }
            Expr::Call { arguments, .. } => {
                for argument in arguments {
                    crate::work::checkpoint();
                    settle_counting(argument, angle);
                }
            }
        }
    })
}

/// Report fixed-bound series or prime counts exceeding [`SAMPLE_TERMS`] (if using `x`, `y`, or path
/// `t`) or [`ANSWER_TERMS`] instead of returning nothing.
/// Moving-bound series are skipped here because they only fail at points where their count runs too
/// far.
fn overlong_counting<'a>(
    parts: impl IntoIterator<Item = &'a Expr> + Send,
    traced: bool,
    angle: Angle,
) -> Option<crate::locale::Error> {
    crate::work::grow(|| {
        let mut found = None;
        let fixed =
            |bound: &Expr| bound.variables().is_empty() && bound.outermost_index().is_none();
        let mut look = |expr: &Expr| {
            if found.is_some() {
                return;
            }
            if let Expr::Call {
                function: Function::PrimePi,
                arguments,
            } = expr
            {
                let up_to = arguments
                    .first()
                    .filter(|argument| fixed(argument))
                    .map(|argument| evaluate_within(argument, Point::ORIGIN, angle, ANSWER_TERMS));
                let largest = whole::largest_counted(ANSWER_TERMS);
                if let Some(up_to) = up_to.filter(|up_to| up_to.floor() > largest) {
                    found = Some(crate::locale::error(
                        "primepi counts the primes up to {limit} at most, and this is {value}",
                        &[
                            ("limit", &(format::number(largest)).to_string()),
                            ("value", &(format::number(up_to.floor())).to_string()),
                        ],
                    ));
                }
                return;
            }
            let Expr::Series {
                kind,
                slot,
                from,
                to,
                ..
            } = expr
            else {
                return;
            };
            if *kind == Series::Integral || !fixed(from) || !fixed(to) {
                return;
            }
            let from = evaluate_within(from, Point::ORIGIN, angle, ANSWER_TERMS);
            let to = evaluate_within(to, Point::ORIGIN, angle, ANSWER_TERMS);
            let count = if matches!(kind, Series::Iterate | Series::Escape | Series::Orbit) {
                times_iterated(to)
            } else {
                term_count(from, to)
            };
            let Some(count) = count else {
                return;
            };
            let settled = expr.variables().is_empty()
                && expr
                    .outermost_index()
                    .is_none_or(|outermost| outermost >= *slot);
            let (allowed, where_) = if !expr.variables().is_empty() || (traced && !settled) {
                (SAMPLE_TERMS, true)
            } else {
                (ANSWER_TERMS, false)
            };
            if count > allowed {
                found = Some(crate::locale::error(
                    if where_ {
                        "{name} counts at most {limit} terms at every point of a plot, and this one has {count}"
                    } else {
                        "{name} counts at most {limit} terms, and this one has {count}"
                    },
                    &[
                        ("name", kind.name()),
                        ("limit", &allowed.to_string()),
                        ("count", &count.to_string()),
                    ],
                ));
            }
        };
        for part in parts {
            crate::work::checkpoint();
            visit(part, &mut look);
        }
        found
    })
}

/// Max steps for a planar orbit and max members for a point family; every point is kept in memory
/// for redraws when the view moves.
/// A million points is 16 MB and a picture that has long stopped changing.
const MOST_STEPS_IN_THE_PLANE: u64 = 2_000_000;

/// Max distinct settled orbit values shown as a list; longer cycles are summarized by count and
/// bounds instead.
/// Avoids storing and displaying millions of values with each entered line.
pub const MOST_SETTLED: usize = 1_000_000;

fn cycle(mut values: Vec<f64>) -> Vec<f64> {
    values.retain(|value| value.is_finite());
    values.sort_by(f64::total_cmp);
    values.dedup_by(|later, earlier| same_cycle_value(*later, *earlier));
    values
}

/// Group relative settling noise without merging different small states.
fn same_cycle_value(left: f64, right: f64) -> bool {
    if left == right {
        return true;
    }
    if left.is_sign_negative() != right.is_sign_negative() {
        return false;
    }
    let scale = left.abs().max(right.abs());
    (left / scale - right / scale).abs() <= 1e-9
}

fn visit(expr: &Expr, with: &mut (impl FnMut(&Expr) + Send)) {
    crate::work::grow(|| {
        with(expr);
        match expr {
            Expr::Number(_)
            | Expr::Decimal { .. }
            | Expr::Constant(_)
            | Expr::Variable(_)
            | Expr::Index(_)
            | Expr::AngleUnit
            | Expr::Imaginary => {}
            Expr::Series { term, from, to, .. } => {
                visit(from, with);
                visit(to, with);
                visit(term, with);
            }
            Expr::Flow(flow) => {
                for part in flow.parts() {
                    visit(part, with);
                }
            }
            Expr::Negate(inner) | Expr::Factorial(inner) => visit(inner, with),
            Expr::Binary { left, right, .. } => {
                visit(left, with);
                visit(right, with);
            }
            Expr::Call { arguments, .. } => {
                for argument in arguments {
                    crate::work::checkpoint();
                    visit(argument, with);
                }
            }
        }
    })
}

/// Whether a line is a flow on its own answering two values, which is drawn
/// by the colour of both rather than as a field of one.
fn is_phase(expr: &Expr) -> bool {
    matches!(expr, Expr::Flow(flow) if flow.of.len() == 2 && flow.motion != crate::expr::Motion::Escape)
}

/// Whether a line is how fast points escape, which is drawn in bands rather
/// than as a field of values.
fn is_escape(expr: &Expr) -> bool {
    match expr {
        Expr::Series {
            kind: Series::Escape,
            ..
        } => true,
        Expr::Flow(flow) => flow.motion == crate::expr::Motion::Escape,
        _ => false,
    }
}

fn listed_with(values: &[Complex], complex: fn(f64, f64) -> String) -> String {
    const SHOWN: usize = 12;
    let mut written: Vec<String> = values
        .iter()
        .take(SHOWN)
        .map(|value| complex(value.re, value.im))
        .collect();
    if values.len() > SHOWN {
        written.push(format!("\u{2026} {} more", values.len() - SHOWN));
    }
    written.join(", ")
}

fn copied_list(values: &[Complex]) -> String {
    let mut written = String::new();
    for (index, value) in values.iter().enumerate() {
        crate::work::checkpoint();
        if index > 0 {
            written.push_str(", ");
        }
        written.push_str(&format::copied_complex(value.re, value.im));
    }
    written
}

fn constant_in_the_plane(value: Complex) -> Expr {
    if value.is_real() {
        return Expr::Number(value.re);
    }
    Expr::Binary {
        op: crate::expr::BinaryOp::Add,
        left: Box::new(Expr::Number(value.re)),
        right: Box::new(Expr::Binary {
            op: crate::expr::BinaryOp::Multiply,
            left: Box::new(Expr::Number(value.im)),
            right: Box::new(Expr::Imaginary),
        }),
    }
}

/// Relative rounding allowance when projecting a complex curve onto the
/// real line or comparing the two sides of an equation.
pub(crate) const ROUNDING_IN_THE_PLANE: f64 = 1e-14;

/// Where a complex line in one name is nought, or its two sides the same,
/// along the stretches of that name where it is real — which is where it is
/// drawn.
fn searched_in_the_plane(statement: &Statement, var: Var, angle: Angle) -> Solution {
    from_search(|value| {
        let at = Point::of(var, value);
        let side = |expr: &Expr| real_part(complex::evaluate(expr, at, angle, SAMPLE_TERMS));
        side(&statement.left) - statement.right.as_ref().map_or(0.0, side)
    })
}

fn worked_in_the_plane(expr: &Expr, angle: Angle) -> Complex {
    complex::evaluate(expr, Point::ORIGIN, angle, ANSWER_TERMS)
}

fn real_part(value: Complex) -> f64 {
    if value.im.abs() <= ROUNDING_IN_THE_PLANE * value.re.abs().max(1.0) {
        value.re
    } else {
        f64::NAN
    }
}

fn truth_in_the_plane(statement: &Statement, angle: Angle, flags: ReadFlags) -> Truth {
    let left = complex::evaluate(&statement.left, Point::ORIGIN, angle, ANSWER_TERMS);
    let Some(right_expr) = statement.right.as_ref() else {
        return Truth::Undefined;
    };
    let right = complex::evaluate(right_expr, Point::ORIGIN, angle, ANSWER_TERMS);
    if left.is_nan() || right.is_nan() {
        return Truth::Undefined;
    }
    if !left.re.is_finite()
        || !left.im.is_finite()
        || !right.re.is_finite()
        || !right.im.is_finite()
    {
        return if left == right {
            Truth::True
        } else {
            Truth::False
        };
    }
    // Scale before hypot so even finite components near the range limit
    // leave a finite tolerance.
    let room = (1e-12 * left.re)
        .hypot(1e-12 * left.im)
        .max((1e-12 * right.re).hypot(1e-12 * right.im))
        .max(1e-12);
    if !flags.used_lossy_literal {
        match solve::prove_constant_complex(&statement.left, right_expr, angle) {
            ConstantTruth::True => return Truth::True,
            ConstantTruth::False => {
                if flags.used_approx_answer && left.minus(right).norm() <= room {
                    return Truth::True;
                }
                return Truth::False;
            }
            ConstantTruth::Undefined => return Truth::Undefined,
            ConstantTruth::AgreesUnproven => {
                return if flags.used_approx_answer {
                    Truth::True
                } else {
                    Truth::Checked
                };
            }
            ConstantTruth::Inconclusive => {}
        }
        if statement.left == *right_expr {
            return Truth::True;
        }
    }
    if left == right || left.minus(right).norm() <= room {
        if flags.used_approx_answer && !flags.used_lossy_literal {
            Truth::True
        } else {
            Truth::Checked
        }
    } else {
        Truth::False
    }
}

/// Decide variable-free equations via exact symbolic equivalence and high-precision software ball
/// arithmetic.
/// Avoids a flat `1e-12` tolerance so near-identities like `1 = 1 + 1e-13` are faithfully reported
/// false.
fn truth(statement: &Statement, angle: Angle, flags: ReadFlags) -> Truth {
    let Some(right_expr) = statement.right.as_ref() else {
        return Truth::Undefined;
    };
    let left = exact::value(&statement.left, angle);
    let right = exact::value(right_expr, angle);
    if left.is_nan() || right.is_nan() {
        return Truth::Undefined;
    }
    if !left.is_finite() || !right.is_finite() {
        return if left == right {
            Truth::True
        } else {
            Truth::False
        };
    }
    let room = 1e-12 * left.abs().max(right.abs()).max(1.0);
    if !flags.used_lossy_literal {
        match solve::prove_constant_real(&statement.left, right_expr, angle) {
            ConstantTruth::True => return Truth::True,
            ConstantTruth::False => {
                if flags.used_approx_answer && (left - right).abs() <= room {
                    return Truth::True;
                }
                return Truth::False;
            }
            ConstantTruth::Undefined => return Truth::Undefined,
            ConstantTruth::AgreesUnproven => {
                return if flags.used_approx_answer {
                    Truth::True
                } else {
                    Truth::Checked
                };
            }
            ConstantTruth::Inconclusive => {}
        }
        if statement.left == *right_expr {
            return Truth::True;
        }
    }
    if left == right || (left - right).abs() <= room {
        if flags.used_approx_answer && !flags.used_lossy_literal {
            Truth::True
        } else {
            Truth::Checked
        }
    } else {
        Truth::False
    }
}

fn format_regions(var: Var, regions: &[Region], copied: bool) -> String {
    let name = var.name();
    let number = if copied {
        format::copied_number
    } else {
        format::number
    };
    let format_one = |region: &Region| match region {
        Region::Point(value) => format!("{name} = {}", number(*value)),
        Region::Interval { low, high } => match (low, high) {
            (None, None) => format!("{name} \u{2208} \u{211d}"),
            (Some((lo, BoundKind::Closed)), None) => format!("{name} \u{2265} {}", number(*lo)),
            (Some((lo, BoundKind::Open)), None) => {
                let gt = '>';
                format!("{name} {gt} {}", number(*lo))
            }
            (None, Some((hi, BoundKind::Closed))) => format!("{name} \u{2264} {}", number(*hi)),
            (None, Some((hi, BoundKind::Open))) => format!("{name} < {}", number(*hi)),
            (Some((lo, low_kind)), Some((hi, high_kind))) => {
                let left_op = if *low_kind == BoundKind::Closed {
                    "\u{2264}"
                } else {
                    "<"
                };
                let right_op = if *high_kind == BoundKind::Closed {
                    "\u{2264}"
                } else {
                    "<"
                };
                format!(
                    "{} {left_op} {name} {right_op} {}",
                    number(*lo),
                    number(*hi)
                )
            }
        },
    };
    let mut iter = regions.iter().map(format_one);
    let Some(mut acc) = iter.next() else {
        return String::new();
    };
    for part in iter {
        acc = crate::locale::message("{left} or {right}", &[("left", &acc), ("right", &part)]);
    }
    acc
}

const MAX_ANS_NODES: usize = 256;

/// Compute bounded, simplified, angle-mode-invariant symbolic `ANS` provenance
/// on the worker thread alongside analysis.
fn compute_symbolic_answer(
    statement: &Statement,
    outcome: &Outcome,
    angle: Angle,
    flags: ReadFlags,
) -> (Option<Expr>, bool) {
    const MAX_SOURCE_NODES: usize = 1024;
    if flags.used_approx_answer || flags.used_lossy_literal {
        return (None, false);
    }
    match outcome {
        Outcome::Value(value) if value.is_finite() && statement.right.is_none() => {
            if matches!(statement.left, Expr::Number(n) if n.to_bits() == value.to_bits()) {
                return (None, true);
            }
            if expr_node_count_bounded(&statement.left, MAX_SOURCE_NODES + 1) > MAX_SOURCE_NODES {
                return (None, false);
            }
            if let Some(rational) = exact::exact_rational_expr(&statement.left) {
                if matches!(rational, Expr::Number(n) if n.to_bits() == value.to_bits()) {
                    return (None, true);
                }
                if expr_node_count_bounded(&rational, MAX_ANS_NODES + 1) <= MAX_ANS_NODES {
                    return (Some(rational), true);
                }
                return (None, false);
            }
            if has_expensive_ans_op(&statement.left) {
                return (None, false);
            }
            let simplified = crate::simplify::simplify(&statement.left);
            let base = simplified.as_ref().unwrap_or(&statement.left);
            let frozen = freeze_angle_mode(base, angle);
            if matches!(frozen, Expr::Number(n) if n.to_bits() == value.to_bits()) {
                return (None, true);
            }
            if expr_node_count_bounded(&frozen, MAX_ANS_NODES + 1) <= MAX_ANS_NODES {
                (Some(frozen), true)
            } else {
                (None, false)
            }
        }
        Outcome::Solved {
            var,
            solution: Solution::Certified {
                values, total: 1, ..
            },
        } => {
            let [only] = values.as_slice() else {
                return (None, false);
            };
            if !only.is_finite() {
                return (None, false);
            }
            if expr_node_count_bounded(&statement.left, MAX_SOURCE_NODES + 1) > MAX_SOURCE_NODES
                || statement.right.as_ref().is_some_and(|right| {
                    expr_node_count_bounded(right, MAX_SOURCE_NODES + 1) > MAX_SOURCE_NODES
                })
            {
                return (None, false);
            }
            let Some(expr) = solve::exact_linear_root(statement, *var, angle) else {
                return (None, false);
            };
            if matches!(expr, Expr::Number(n) if n.to_bits() == only.to_bits()) {
                return (None, true);
            }
            if expr_node_count_bounded(&expr, MAX_ANS_NODES + 1) <= MAX_ANS_NODES {
                (Some(expr), true)
            } else {
                (None, false)
            }
        }
        _ => (None, false),
    }
}

/// Whether `expr` is admissible as a stored symbolic `ANS` expression (used on recovery decode).
pub(crate) fn is_valid_symbolic_ans(expr: &Expr) -> bool {
    !has_expensive_ans_op(expr) && expr_node_count_bounded(expr, MAX_ANS_NODES + 1) <= MAX_ANS_NODES
}

/// Whether `expr` contains an iterative, series, complex, expensive special, or
/// unbound operation that must not be expanded into future `ANS` references.
fn has_expensive_ans_op(expr: &Expr) -> bool {
    crate::work::grow(|| match expr {
        Expr::Series { .. }
        | Expr::Flow(_)
        | Expr::Variable(_)
        | Expr::Index(_)
        | Expr::Imaginary => true,
        Expr::Call {
            function:
                Function::PrimePi
                | Function::Gamma
                | Function::Zeta
                | Function::BesselJ
                | Function::IsPrime
                | Function::Mobius,
            ..
        } => true,
        Expr::Number(_) | Expr::Decimal { .. } | Expr::Constant(_) | Expr::AngleUnit => false,
        Expr::Negate(inner) | Expr::Factorial(inner) => has_expensive_ans_op(inner),
        Expr::Binary { left, right, .. } => {
            has_expensive_ans_op(left) || has_expensive_ans_op(right)
        }
        Expr::Call { arguments, .. } => arguments.iter().any(has_expensive_ans_op),
    })
}

fn expr_node_count_bounded(expr: &Expr, limit: usize) -> usize {
    fn count(expr: &Expr, limit: usize, acc: &mut usize) {
        if *acc >= limit {
            return;
        }
        *acc += 1;
        if *acc >= limit {
            return;
        }
        crate::work::grow(|| match expr {
            Expr::Number(_)
            | Expr::Decimal { .. }
            | Expr::Constant(_)
            | Expr::Variable(_)
            | Expr::Index(_)
            | Expr::AngleUnit
            | Expr::Imaginary => {}
            Expr::Negate(inner) | Expr::Factorial(inner) => count(inner, limit, acc),
            Expr::Binary { left, right, .. } => {
                count(left, limit, acc);
                count(right, limit, acc);
            }
            Expr::Call { arguments, .. } => {
                for arg in arguments {
                    count(arg, limit, acc);
                    if *acc >= limit {
                        break;
                    }
                }
            }
            Expr::Series { term, from, to, .. } => {
                count(term, limit, acc);
                count(from, limit, acc);
                count(to, limit, acc);
            }
            Expr::Flow(flow) => {
                for part in flow.parts() {
                    count(part, limit, acc);
                    if *acc >= limit {
                        break;
                    }
                }
            }
        });
    }
    let mut acc = 0;
    count(expr, limit, &mut acc);
    acc
}

/// Freeze the current `Angle` mode into `expr` using [`Expr::AngleUnit`] so
/// evaluating the returned expression yields the same mathematical value
/// regardless of whether the calculator is later in RAD or DEG mode.
fn freeze_angle_mode(expr: &Expr, angle: Angle) -> Expr {
    crate::work::grow(|| match expr {
        Expr::Number(n) => Expr::Number(*n),
        Expr::Decimal {
            value,
            digits,
            exp10,
        } => Expr::Decimal {
            value: *value,
            digits: digits.clone(),
            exp10: *exp10,
        },
        Expr::Constant(c) => Expr::Constant(*c),
        Expr::Variable(v) => Expr::Variable(*v),
        Expr::Index(slot) => Expr::Index(*slot),
        Expr::Imaginary => Expr::Imaginary,
        Expr::AngleUnit => match angle {
            Angle::Radians => Expr::Number(1.0),
            Angle::Degrees => Expr::Binary {
                op: BinaryOp::Divide,
                left: Box::new(Expr::Constant(Constant::Pi)),
                right: Box::new(Expr::Number(180.0)),
            },
        },
        Expr::Negate(inner) => Expr::Negate(Box::new(freeze_angle_mode(inner, angle))),
        Expr::Factorial(inner) => Expr::Factorial(Box::new(freeze_angle_mode(inner, angle))),
        Expr::Binary {
            op: BinaryOp::Multiply,
            left,
            right,
        } if matches!(right.as_ref(), Expr::AngleUnit)
            && matches!(
                left.as_ref(),
                Expr::Call {
                    function: Function::Asin
                        | Function::Acos
                        | Function::Atan
                        | Function::Atan2
                        | Function::Arg,
                    ..
                }
            ) =>
        {
            // Already angle-frozen inverse trig `inv(a) * AngleUnit`.
            if let Expr::Call {
                function,
                arguments,
            } = left.as_ref()
            {
                let args = arguments
                    .iter()
                    .map(|a| freeze_angle_mode(a, angle))
                    .collect();
                Expr::Binary {
                    op: BinaryOp::Multiply,
                    left: Box::new(Expr::Call {
                        function: *function,
                        arguments: args,
                    }),
                    right: Box::new(Expr::AngleUnit),
                }
            } else {
                unreachable!()
            }
        }
        Expr::Binary { op, left, right } => Expr::Binary {
            op: *op,
            left: Box::new(freeze_angle_mode(left, angle)),
            right: Box::new(freeze_angle_mode(right, angle)),
        },
        Expr::Call {
            function,
            arguments,
        } => {
            match function {
                Function::Sin | Function::Cos | Function::Tan if arguments.len() == 1 => {
                    // Preserve already-frozen `trig(inner / AngleUnit)` without stacking.
                    let rad_arg = match &arguments[0] {
                        Expr::Binary {
                            op: BinaryOp::Divide,
                            left,
                            right,
                        } if matches!(right.as_ref(), Expr::AngleUnit) => {
                            freeze_angle_mode(left, angle)
                        }
                        arg => {
                            let frozen_arg = freeze_angle_mode(arg, angle);
                            match angle {
                                Angle::Radians => frozen_arg,
                                Angle::Degrees => Expr::Binary {
                                    op: BinaryOp::Multiply,
                                    left: Box::new(frozen_arg),
                                    right: Box::new(Expr::Binary {
                                        op: BinaryOp::Divide,
                                        left: Box::new(Expr::Constant(Constant::Pi)),
                                        right: Box::new(Expr::Number(180.0)),
                                    }),
                                },
                            }
                        }
                    };
                    Expr::Call {
                        function: *function,
                        arguments: vec![Expr::Binary {
                            op: BinaryOp::Divide,
                            left: Box::new(rad_arg),
                            right: Box::new(Expr::AngleUnit),
                        }],
                    }
                }
                Function::Asin
                | Function::Acos
                | Function::Atan
                | Function::Atan2
                | Function::Arg => {
                    let args = arguments
                        .iter()
                        .map(|a| freeze_angle_mode(a, angle))
                        .collect();
                    let rad_val = Expr::Binary {
                        op: BinaryOp::Multiply,
                        left: Box::new(Expr::Call {
                            function: *function,
                            arguments: args,
                        }),
                        right: Box::new(Expr::AngleUnit),
                    };
                    match angle {
                        Angle::Radians => rad_val,
                        Angle::Degrees => Expr::Binary {
                            op: BinaryOp::Multiply,
                            left: Box::new(rad_val),
                            right: Box::new(Expr::Binary {
                                op: BinaryOp::Divide,
                                left: Box::new(Expr::Number(180.0)),
                                right: Box::new(Expr::Constant(Constant::Pi)),
                            }),
                        },
                    }
                }
                _ => Expr::Call {
                    function: *function,
                    arguments: arguments
                        .iter()
                        .map(|a| freeze_angle_mode(a, angle))
                        .collect(),
                },
            }
        }
        Expr::Series { .. } | Expr::Flow(_) => expr.clone(),
    })
}

/// What to say about a curve: where it is zero, which is the one thing about
/// a graph that is worth reading rather than looking at.
fn curve_answer(var: Var, zeros: &Solution, copied: bool) -> Readout {
    let name = var.name();
    let along = if var == Var::X { "y" } else { "x" };
    match zeros {
        Solution::EveryDefinedValue => Readout::Owned(crate::locale::owned(
            "zero wherever the original expression is defined",
            &[],
            None,
        )),
        Solution::CheckedValues => Readout::Owned(crate::locale::owned(
            "zero at every value checked; not proven",
            &[],
            None,
        )),
        Solution::NoValue => Readout::Owned(crate::locale::owned(
            "drawn as {along} against {name} — never zero",
            &[("along", along), ("name", name)],
            None,
        )),
        Solution::Regions { regions, .. } => {
            let condition = format_regions(var, regions, copied);
            Readout::Owned(crate::locale::owned(
                "drawn as {along} against {name} — zero for {condition}",
                &[("along", along), ("name", name), ("condition", &condition)],
                None,
            ))
        }
        Solution::OnIntervals => Readout::Owned(crate::locale::owned(
            "drawn as {along} against {name} — zero on intervals rather than at isolated values",
            &[("along", along), ("name", name)],
            None,
        )),
        Solution::Values { values, .. } if values.is_empty() => {
            Readout::Owned(crate::locale::owned(
                "drawn as {along} against {name} — no zero found",
                &[("along", along), ("name", name)],
                None,
            ))
        }
        Solution::Values { values, more, .. } => Readout::Owned(crate::locale::owned(
            "drawn as {along} against {name} — zero at {zeros}",
            &[
                ("along", along),
                ("name", name),
                ("zeros", &(list(values, *more, copied)).to_string()),
            ],
            None,
        )),
        Solution::Certified { values, total, .. } => Readout::Owned(crate::locale::owned(
            "drawn as {along} against {name} — zero at {zeros}",
            &[
                ("along", along),
                ("name", name),
                ("zeros", &list(values, *total > values.len(), copied)),
            ],
            None,
        )),
        Solution::Unresolved { reason, .. } => Readout::Owned(crate::locale::owned(
            unresolved(*reason, false),
            &[("along", along), ("name", name)],
            None,
        )),
    }
}

fn solution_answer(var: Var, solution: &Solution, copied: bool) -> Readout {
    let name = var.name();
    match solution {
        Solution::EveryDefinedValue => Readout::Owned(crate::locale::owned(
            "true wherever both original sides are defined",
            &[],
            None,
        )),
        Solution::CheckedValues => Readout::Owned(crate::locale::owned(
            "holds at every value checked; not proven",
            &[],
            None,
        )),
        Solution::NoValue => Readout::Owned(crate::locale::owned(
            "no {name} makes this true",
            &[("name", name)],
            None,
        )),
        Solution::Regions { regions, complete } => {
            let condition = format_regions(var, regions, copied);
            let key = if *complete {
                "true for {condition}, false otherwise"
            } else {
                "true for {condition}"
            };
            Readout::Owned(crate::locale::owned(
                key,
                &[("condition", &condition)],
                None,
            ))
        }
        Solution::OnIntervals => Readout::Owned(crate::locale::owned(
            "holds on intervals rather than at isolated values",
            &[],
            None,
        )),
        Solution::Values {
            values, complete, ..
        } => {
            if values.is_empty() {
                return Readout::Owned(crate::locale::owned(
                    "no {name} found that makes this true",
                    &[("name", name)],
                    None,
                ));
            }
            let sign = if *complete { '=' } else { '\u{2248}' };
            Readout::Fixed(format!("{name} {sign} {}", list(values, false, copied)))
        }
        // Every solution is counted; those not shown are the ones furthest
        // from zero, and the note underneath says how many there are.
        Solution::Certified { values, total, .. } => Readout::Fixed(format!(
            "{name} = {}",
            list(values, *total > values.len(), copied)
        )),
        Solution::Unresolved { reason, .. } => Readout::Owned(crate::locale::owned(
            unresolved(*reason, true),
            &[("name", name)],
            None,
        )),
    }
}

/// Why the solutions of an equation, or the zeros of a curve, could not be
/// written out as numbers. An equation names its unknown with `{name}`; a
/// curve's line also says what is drawn against what.
const fn unresolved(reason: Limitation, equation: bool) -> &'static str {
    match (reason, equation) {
        (Limitation::Resource, true) => "not enough memory to finish solving for {name}",
        (Limitation::Arithmetic, true) => "could not finish working out the solutions for {name}",
        (Limitation::OutsideFiniteRange, true) => {
            "a solution for {name} is too large to write as a number"
        }
        (Limitation::Collision, true) => {
            "solutions for {name} lie too close together to write apart"
        }
        (Limitation::RoundedToZero, true) => {
            "a solution for {name} is too close to 0 to write as a number"
        }
        (Limitation::RoundedOnGuard, true) => {
            "a solution for {name} is too close to where a side has no value to write as a number"
        }
        (Limitation::Resource, false) => {
            "drawn as {along} against {name} — not enough memory to finish finding its zeros"
        }
        (Limitation::Arithmetic, false) => {
            "drawn as {along} against {name} — could not finish finding its zeros"
        }
        (Limitation::OutsideFiniteRange, false) => {
            "drawn as {along} against {name} — a zero is too large to write as a number"
        }
        (Limitation::Collision, false) => {
            "drawn as {along} against {name} — some zeros lie too close together to write apart"
        }
        (Limitation::RoundedToZero, false) => {
            "drawn as {along} against {name} — a zero is too close to 0 to write as a number"
        }
        (Limitation::RoundedOnGuard, false) => {
            "drawn as {along} against {name} — a zero is too close to where it has no value to write as a number"
        }
    }
}

/// Format values for display: a single answer is written in full, while multiple values are
/// shortened to 8 digits.
/// Eight digits distinguish multiple roots (e.g. `sin x = ½`) without doubling display room for
/// twelve.
fn list(values: &[f64], more: bool, copied: bool) -> String {
    let mut written = String::new();
    for (index, value) in values.iter().enumerate() {
        crate::work::checkpoint();
        if index > 0 {
            written.push_str(", ");
        }
        if copied {
            written.push_str(&format::copied_number(*value));
        } else if values.len() == 1 {
            written.push_str(&format::number(*value));
        } else {
            written.push_str(&format::with_digits(*value, 8));
        }
    }
    if more {
        written.push_str(", \u{2026}");
    }
    written
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{Analysis, Drawing, EquationSide, HistoryValue, Outcome, Truth};
    use crate::complex::Complex;
    use crate::eval::{Angle, Point, ANSWER_TERMS};
    use crate::expr::Var;
    use crate::format;
    use crate::test_support::{
        analyse as read, assert_near, c, define, define_all, eval_complex_in, exact_rad,
        nested_unary_postfix, with_all_regions, with_region,
    };
    use seeddesk_app_services::regional::Region;

    fn after(definitions: &[crate::expr::Definition], input: &str) -> Analysis {
        Analysis::after(None, input, Angle::Radians, definitions)
    }

    #[track_caller]
    fn value_in(input: &str, angle: Angle) -> f64 {
        match Analysis::of(input, angle).outcome {
            Outcome::Value(value) => value,
            other => panic!("{input}: {other:?}"),
        }
    }

    #[track_caller]
    fn value_of(input: &str) -> f64 {
        value_in(input, Angle::Radians)
    }

    #[track_caller]
    fn assert_value_near(input: &str, expected: f64, tol: f64) {
        assert_near(value_of(input), expected, tol);
    }

    #[track_caller]
    fn trouble(input: &str) -> String {
        match read(input).outcome {
            Outcome::Trouble { message, .. } => message.to_string(),
            other => panic!("{input}: {other:?}"),
        }
    }

    #[track_caller]
    fn assert_truths(equations: &[&str], expected: Truth) {
        for &equation in equations {
            assert_eq!(
                read(equation).outcome,
                Outcome::Truth(expected),
                "{equation}"
            );
        }
    }

    #[track_caller]
    fn assert_answers(cases: &[(&str, &str)]) {
        for &(input, expected) in cases {
            assert_eq!(read(input).answer(), expected, "{input}");
        }
    }

    #[track_caller]
    fn assert_values(cases: &[(&str, f64)]) {
        for &(input, expected) in cases {
            assert_eq!(read(input).outcome, Outcome::Value(expected), "{input}");
        }
    }

    #[test]
    fn numerical_identity_and_fixed_copy_have_distinct_display_text() {
        assert_eq!(
            read("sin(x)^2 + cos(x)^2 = 1").answer(),
            "true wherever both original sides are defined"
        );
        assert_eq!(
            read("(1 - cos(x)^2)^10 = sin(x)^20").answer(),
            "holds at every value checked; not proven"
        );
        with_region(Region::Germany, || {
            let answer = read("1234.5");
            assert_eq!(answer.recordable().as_deref(), Some("1.2345e3"));
            assert!(answer.answer().contains("1.234,5"));
            assert_eq!(read("x=1.5").recordable().as_deref(), Some("x = 1.5e0"));
            assert_eq!(
                read("1/3").recordable().as_deref(),
                Some("3.333333333333333e-1")
            );
        });
    }

    #[test]
    fn constant_infinities_equal_only_the_same_infinity() {
        assert_truths(
            &[
                "inf = 1",
                "1 = inf",
                "-inf = 1",
                "1 = -inf",
                "inf = -inf",
                "1 = 1 + 1e-13",
            ],
            Truth::False,
        );
        assert_truths(&["inf = inf", "-inf = -inf"], Truth::True);
        assert_eq!(read("0/0 = inf").outcome, Outcome::Truth(Truth::Undefined));
    }

    #[test]
    fn complex_infinities_equal_only_the_same_infinity() {
        assert_truths(
            &[
                "inf+0i = 1+0i",
                "1+0i = inf+0i",
                "inf+0i = -inf+0i",
                "-inf+0i = inf+0i",
                "1.7e308+1.7e308i = -1.7e308-1.7e308i",
                "1+i = 1+1e-13+i",
            ],
            Truth::False,
        );
        assert_truths(&["inf+0i = inf+0i", "-inf+0i = -inf+0i"], Truth::True);
        assert_eq!(
            read("0/0+0i = inf+0i").outcome,
            Outcome::Truth(Truth::Undefined)
        );
    }

    #[test]
    fn an_orbit_that_never_repeats_is_summed_up_past_a_million_values() {
        use super::MOST_SETTLED;
        // w + 1 never comes back, so the second half of its steps are as
        // many different values: just the most a list keeps, and one more.
        let listed = read(&format!("orbit(w + 1, w, 0, {})", 2 * MOST_SETTLED));
        let Some(values) = listed.listed() else {
            panic!("a million values are listed: {:?}", listed.answer());
        };
        assert_eq!(values.len(), MOST_SETTLED);
        let steps = 2 * MOST_SETTLED + 2;
        let summed = read(&format!("orbit(w + 1, w, 0, {steps})"));
        assert_eq!(
            summed.outcome,
            Outcome::Unsettled {
                steps: steps as u64,
                count: MOST_SETTLED + 1,
                low: (MOST_SETTLED + 2) as f64,
                high: steps as f64,
            }
        );
        assert!(summed.listed().is_none());
        assert!(summed.history_value().is_none());
        let answer = summed.answer();
        assert!(answer.starts_with("no repeating cycle within"), "{answer}");
        assert_eq!(
            summed.kept_answer().as_deref(),
            summed.recordable().as_deref()
        );
    }

    #[test]
    fn a_list_answer_is_kept_in_the_history_without_being_copied_or_written_out() {
        let family = read("family(n, n, 1, 20)");
        let Some(values) = family.listed() else {
            panic!("a family of numbers is a list");
        };
        let Some(HistoryValue::List(kept)) = family.history_value() else {
            panic!("a list is kept as its values");
        };
        assert!(
            std::sync::Arc::ptr_eq(&values.0, &kept.0),
            "the history shares the answer's values"
        );
        assert_eq!(family.kept_answer().as_deref(), Some(""));
        assert_eq!(
            HistoryValue::List(kept.clone()).display(),
            family.history_display().unwrap()
        );
        assert!(family
            .history_display()
            .unwrap()
            .ends_with("\u{2026} 8 more"));
        assert_eq!(kept.copied(), family.recordable().unwrap());
    }

    #[test]
    fn a_family_holds_all_its_members_to_one_line_allowance() {
        let ones = crate::derive::LARGEST.div_ceil(2);
        let definitions = [define(&format!("a={}", vec!["1"; ones].join("+")), &[])];
        let family =
            |members: usize| after(&definitions, &format!("family(a + n, n, 1, {members})"));
        let term = ones * 2 + 1;
        let fits = crate::expr::LINE_EXPANSION / term;
        assert!(
            fits < 64,
            "the allowance refuses, not the most members a family has"
        );
        let Outcome::List(values) = family(fits).outcome else {
            panic!("a family that fits is listed");
        };
        assert_eq!(values.len(), fits);
        let Outcome::Trouble { message, .. } = family(fits + 1).outcome else {
            panic!("one member past the allowance");
        };
        assert_eq!(
            message.to_string(),
            "family grows too large to work out here"
        );
    }

    #[test]
    fn identities_qualify_the_domain_of_the_original_expressions() {
        for input in [
            "x/x=1",
            "0/x=0",
            "ln(x)=ln(x)",
            "sqrt(x)=sqrt(x)",
            "x/(1/x)=x^2",
            "x+x=2x",
            "sin(x)=sin(x)",
        ] {
            let analysis = read(input);
            assert_eq!(
                analysis.answer(),
                "true wherever both original sides are defined",
                "{input}"
            );
            assert_eq!(
                analysis.recordable().as_deref(),
                Some("true wherever both original sides are defined")
            );
        }
        let curve = read("0/x");
        assert_eq!(
            curve.answer(),
            "zero wherever the original expression is defined"
        );
        assert!(read("x/x").sample(Point::ORIGIN).is_nan());
        assert_eq!(read("x/x").sample(Point::of(Var::X, 1.0)), 1.0);
    }

    #[test]
    fn a_repeated_nonbinary_root_reaches_the_equation_answer() {
        let analysis = read("(10*x-1)^2*(x+1)=0");
        assert_eq!(analysis.marked().len(), 2);
        let answer = analysis.answer();
        assert!(answer.contains("−1") && answer.contains("0.1"), "{answer}");
    }

    #[test]
    fn close_quadratic_roots_both_reach_the_answer() {
        for input in ["(x-1)^2=1e-15", "(x-1)^2=2^-48"] {
            let analysis = read(input);
            assert_eq!(analysis.marked().len(), 2);
            assert!(analysis.marked()[0] < 1.0 && analysis.marked()[1] > 1.0);
            assert!(analysis.answer().starts_with("x ="));
        }
    }

    #[test]
    fn settled_and_substituted_powers_keep_their_real_branch() {
        for (input, x, expected) in [
            ("x^(2/3)", -8.0, 4.0),
            ("x^(2/3)", 8.0, 4.0),
            ("x^(2/3)", 0.0, 0.0),
            ("x^2", -8.0, 64.0),
            ("diff(x^(5/3),x)", -8.0, 20.0 / 3.0),
            ("x^(2/sum(n,n,1,2))", -8.0, 4.0),
        ] {
            assert_near(read(input).sample(Point::at(x, 0.0)), expected, 1e-12);
        }
        let family = read("family(x^(n/3),n,1,4)");
        for (i, expected) in [-2.0, 4.0, -8.0, 16.0].into_iter().enumerate() {
            assert_near(family.member(i, Point::at(-8.0, 0.0)), expected, 1e-12);
        }
        for input in ["(-8)^(1/2)", "(-8)^0.6667", "(-8)^(1/pi)"] {
            assert!(exact_rad(input).is_nan(), "{input}");
        }
    }

    #[test]
    fn a_calculation_with_no_names_in_it_is_an_answer() {
        let analysis = read("2 + 2");
        assert_eq!(analysis.outcome, Outcome::Value(4.0));
        assert_eq!(analysis.answer(), "= 4");
        assert_eq!(analysis.drawing(), None);
        assert!(analysis.is_plain_answer());
        assert_eq!(analysis.recordable().as_deref(), Some("4e0"));
    }

    #[test]
    fn one_name_makes_it_a_curve_and_two_make_it_a_field() {
        for (input, drawing) in [
            ("x^2 - 4", Drawing::Curve(Var::X)),
            ("y^2", Drawing::Curve(Var::Y)),
            ("x*y", Drawing::Field),
            ("x^2 + y^2 = 9", Drawing::Contour),
            ("x + 3 = 0", Drawing::Equation(Var::X)),
        ] {
            assert_eq!(read(input).drawing(), Some(drawing), "{input}");
        }
        assert!(!read("x^2").is_plain_answer());
    }

    #[test]
    fn a_curve_says_where_it_crosses_zero() {
        let analysis = read("x^2 - 4");
        assert_eq!(analysis.marked(), &[-2.0, 2.0]);
        assert_eq!(
            analysis.answer(),
            "drawn as y against x \u{2014} zero at \u{2212}2, 2"
        );
        assert_eq!(
            read("x^2 + 1").answer(),
            "drawn as y against x \u{2014} never zero"
        );
    }

    #[test]
    fn a_calculation_that_cancels_is_answered_with_what_it_cancels_to() {
        // Fifty-one square roots of two, squared fifty-one times: worked out
        // in floating point from the start this answers 1.6487.
        let input = nested_unary_postfix("\u{221a}(", "2", 51, "\u{b2}", 51);
        assert_answers(&[
            (&input, "= 2"),
            ("(1/3) * 3", "= 1"),
            ("\u{221a}2 * \u{221a}2 = 2", "true"),
        ]);
        assert_eq!(
            read("x = (\u{221a}2)\u{b2}").answer(),
            "x = 2",
            "and an equation is worked out from the same exact coefficients"
        );
    }

    #[test]
    fn an_equation_with_no_names_is_simply_true_or_false() {
        assert_eq!(read("2 + 2 = 4").outcome, Outcome::Truth(Truth::True));
        assert_answers(&[
            ("3 = 0", "false"),
            ("0.1 + 0.2 = 0.3", "true"),
            ("0/0 = 0", "neither true nor false"),
            ("1/0 = 1/0", "true"),
        ]);
    }

    #[test]
    fn an_equation_in_one_name_is_solved_for_it() {
        let analysis = read("x + 3 = 0");
        assert_eq!(analysis.answer(), "x = \u{2212}3");
        assert_eq!(analysis.marked(), &[-3.0]);
        assert_eq!(analysis.note(), None, "an exact answer needs no footnote");
        assert_answers(&[
            ("x = x + 1", "no x makes this true"),
            (
                "x + x = 2x",
                "true wherever both original sides are defined",
            ),
            ("2y = 5", "y = 2.5"),
        ]);
    }

    #[test]
    fn an_answer_that_was_searched_for_says_so_underneath() {
        let analysis = read("sin(x) = 0");
        assert!(analysis.answer().starts_with("x \u{2248} "));
        let note = analysis
            .note()
            .expect("a searched answer says where it looked");
        assert!(note.contains("nearest zero"));
        let Outcome::Solved {
            solution:
                crate::solve::Solution::Values {
                    searched: Some((from, to)),
                    ..
                },
            ..
        } = &analysis.outcome
        else {
            panic!("a searched equation records its range");
        };
        assert!(*from < -100.0 && *to > 100.0 && *to < 200.0);
        assert!(note.contains(&format!(
            "searched from {} to {}",
            crate::format::number(*from),
            crate::format::number(*to)
        )));
    }

    #[test]
    fn a_line_that_cannot_be_read_says_what_is_wrong_and_where() {
        let analysis = read("2 + foo");
        assert_eq!(analysis.answer(), "foo is not a name this calculator knows");
        assert_eq!(analysis.trouble_span(), Some((4, 7)));
        assert_eq!(analysis.drawing(), None);
        assert_eq!(analysis.recordable(), None);
        assert!(analysis.sample(Point::ORIGIN).is_nan());
    }

    #[test]
    fn an_empty_line_is_not_a_failure() {
        let analysis = read("   ");
        assert_eq!(analysis.outcome, Outcome::Nothing);
        assert_eq!(analysis.answer(), "");
        assert_eq!(analysis.trouble_span(), None);
    }

    #[test]
    fn equations_keep_their_two_sides_as_well_as_their_difference() {
        let circle = read("x^2 + y^2 = 9");
        assert_eq!(circle.sample(Point::at(3.0, 0.0)), 0.0);
        assert_eq!(circle.sample(Point::at(0.0, 0.0)), -9.0);
        let curve = read("x^2 - 4");
        assert_eq!(curve.sample(Point::at(2.0, 0.0)), 0.0);
        assert_eq!(curve.sample(Point::at(0.0, 0.0)), -4.0);

        let equation = read("3x = 10");
        let at = Point::at(2.0, 0.0);
        assert_eq!(equation.sample(at), -4.0, "the solver sees the difference");
        assert_eq!(equation.side(EquationSide::Left, at), 6.0);
        assert_eq!(equation.side(EquationSide::Right, at), 10.0);
    }

    #[test]
    fn the_angle_mode_is_carried_all_the_way_through() {
        let degrees = Analysis::of("sin(30)", Angle::Degrees);
        assert_eq!(degrees.answer(), "= 0.5");
        assert_eq!(
            Analysis::of("sin(30)", Angle::Radians).answer(),
            "= \u{2212}0.988031624093"
        );
    }

    #[test]
    fn a_series_with_no_names_in_it_is_an_answer_and_with_one_is_a_curve() {
        assert_eq!(read("sum(n, n, 1, 100)").outcome, Outcome::Value(5050.0));
        let fourier = read("sum(sin((2k-1)x)/(2k-1), k, 1, 50)");
        assert_eq!(fourier.drawing(), Some(Drawing::Curve(Var::X)));
        assert!(fourier.sample(Point::at(1.0, 0.0)).is_finite());
        assert_eq!(
            read("x = sum(n, n, 1, 4)").answer(),
            "x = 10",
            "a series beside a name is a number to solve with"
        );
    }

    #[test]
    fn a_series_a_plot_cannot_change_is_worked_out_once_rather_than_at_every_point() {
        // A million terms is far past what one point of a plot may count, so
        // this is only drawn because it was worked out before the drawing.
        let analysis = read("x sum(1/n^2, n, 1, 1000000)");
        assert_near(
            analysis.sample(Point::at(1.0, 0.0)),
            std::f64::consts::PI.powi(2) / 6.0,
            1e-5,
        );
        // An inner series that reads the outer one's name is the outer one's
        // to count, at every point.
        let nested = read("sum(x sum(1, m, 1, n), n, 1, 3)");
        assert_eq!(nested.sample(Point::at(2.0, 0.0)), 12.0);
    }

    #[test]
    fn a_series_too_long_to_count_says_so_rather_than_answering_nothing() {
        assert_answers(&[
            (
                "sum(1, n, 1, 10^8)",
                "sum counts at most 10000000 terms, and this one has 100000000",
            ),
            (
                "prod(x, n, 1, 5000)",
                "prod counts at most 2000 terms at every point of a plot, and this one has 5000",
            ),
        ]);
        assert_eq!(read("sum(1, n, 1, 10^7)").outcome, Outcome::Value(1e7));
    }

    #[test]
    fn a_path_is_traced_from_where_t_starts_to_where_it_stops() {
        let circle = read("(cos t, sin t)");
        assert_eq!(circle.drawing(), Some(Drawing::Path));
        assert_eq!(
            circle.answer(),
            "a path, traced as t runs from 0 to 6.28318530718"
        );
        let (x, y) = circle.trace(std::f64::consts::FRAC_PI_2);
        assert!(x.abs() < 1e-12 && (y - 1.0).abs() < 1e-12);
        assert_eq!(read("(t, t), 0 <= t <= 2").path_range(), Some((0.0, 2.0)));
        assert!(!circle.is_plain_answer());
        assert_eq!(circle.history_display(), Some(circle.answer()));
        assert_eq!(
            circle.recordable().as_deref(),
            Some("a path, traced as t runs from 0 to 6.283185307179586e0")
        );
    }

    #[test]
    fn a_path_with_a_range_it_cannot_run_says_why() {
        assert_answers(&[
            (
                "(t, t), 3 <= t <= 1",
                "t has to stop after it starts, and 1 is before 3",
            ),
            (
                "(t, t), 0 <= t <= inf",
                "Where t starts and stops have to be numbers",
            ),
            (
                "(sum(cos(k t), k, 1, 5000), 0)",
                "sum counts at most 2000 terms at every point of a plot, and this one has 5000",
            ),
        ]);
    }

    #[test]
    fn a_series_in_a_path_that_t_does_not_move_is_worked_out_once() {
        let analysis = read("(t sum(1/n^2, n, 1, 1000000), 0), 0 <= t <= 1");
        let (x, _) = analysis.trace(1.0);
        assert_near(x, std::f64::consts::PI.powi(2) / 6.0, 1e-5);
        let epicycles = read("(sum(cos(k t)/k, k, 1, 3), sum(sin(k t)/k, k, 1, 3))");
        let (x, y) = epicycles.trace(0.0);
        assert_near(x, 1.0 + 0.5 + 1.0 / 3.0, 1e-12);
        assert_eq!(y, 0.0);
    }

    #[test]
    fn an_integral_answers_drawn_or_not() {
        assert_value_near("int(e^(-u^2), u, -inf, inf)^2", std::f64::consts::PI, 1e-12);
        assert_eq!(
            read("int(e^(-u^2), u, 0, x)").drawing(),
            Some(Drawing::Curve(Var::X))
        );
        // A million points is far past one point of a plot, so this is drawn
        // only because the integral was worked out before the drawing.
        let scaled = read("x int(sin(u)^2, u, 0, 1000 pi)");
        assert_near(
            scaled.sample(Point::at(1.0, 0.0)),
            500.0 * std::f64::consts::PI,
            1e-6,
        );
        let Outcome::Solved {
            solution: crate::solve::Solution::Values { values, .. },
            ..
        } = read("int(u, u, 0, x) = 2").outcome
        else {
            panic!("solutions");
        };
        assert_eq!(values.len(), 2, "both sides of nought: {values:?}");
        assert!(values.iter().all(|value| (value.abs() - 2.0).abs() < 1e-6));
    }

    #[test]
    fn the_sine_integral_is_nought_only_at_nought() {
        // Its oscillations die away towards a half pi either side, and an
        // integral too long to work out at a far point of the search must
        // not look like one that crosses zero there.
        assert_eq!(read("int(sin(u)/u, u, 0, x)").marked(), &[0.0]);
    }

    #[test]
    fn the_slope_of_a_polynomial_is_solved_exactly_where_it_is_flat() {
        assert_eq!(read("diff(x^3 - 3x, x) = 0").answer(), "x = \u{2212}1, 1");
        assert_eq!(read("diff(x^3, x, 2)").outcome, Outcome::Value(12.0));
        assert_near(
            value_in("diff(sin u, u, 0)", Angle::Degrees),
            std::f64::consts::PI / 180.0,
            1e-15,
        );
        assert_value_near(
            "diff(int(e^(-u^2), u, 0, v), v, 1)",
            (-1.0_f64).exp(),
            1e-12,
        );
        assert_value_near(
            "int(sqrt(diff(cos s, s, t)^2 + diff(sin s, s, t)^2), t, 0, 2pi)",
            std::f64::consts::TAU,
            1e-12,
        );
    }

    #[test]
    fn a_definition_is_shown_as_what_it_stands_for() {
        let constant = read("a = 6 * 7");
        assert_eq!(constant.answer(), "a = 42 \u{2014} enter keeps it");
        assert_eq!(constant.recordable().as_deref(), Some("a = 4.2e1"));
        assert!(!constant.is_plain_answer());
        let function = read("r(s) = 1 + cos(s)");
        assert_eq!(function.drawing(), Some(Drawing::Curve(Var::X)));
        assert_eq!(function.answer(), "r(s) \u{2014} enter keeps it");
        assert_eq!(function.recordable().as_deref(), Some("defines r(s)"));
        assert_eq!(read("w(s) = sin s").note(), None);
        assert_eq!(read("h(u, v) = u v").drawing(), Some(Drawing::Field));
        assert_eq!(read("g(a, b, c) = a b c").drawing(), None);
        assert_eq!(
            read("q = nonsense").answer(),
            "nonsense is not a name this calculator knows"
        );
    }

    #[test]
    fn a_defined_name_is_used_wherever_a_calculation_can_go() {
        let definitions = define_all(&["r(s) = e^cos(s) - 2cos(4s) - sin(s/12)^5", "v = 3"]);
        let read = |input: &str| after(&definitions, input);
        let butterfly = read("(r(t) sin t, r(t) cos t), 0 <= t <= 12pi");
        assert_eq!(butterfly.drawing(), Some(Drawing::Path));
        let Outcome::Value(length) =
            read("int(sqrt(diff(r(s) sin s, s, t)^2 + diff(r(s) cos s, s, t)^2), t, 0, 12pi)")
                .outcome
        else {
            panic!("an answer");
        };
        assert_near(length, 211.713_078_703_27, 1e-8);
        assert_eq!(read("v^2 + v").outcome, Outcome::Value(12.0));
        assert_eq!(read("x = v").answer(), "x = 3");
    }

    #[test]
    fn a_line_that_names_i_is_worked_out_over_the_complex_numbers() {
        assert_answers(&[
            ("(1 + 2i)(3 - i)", "= 5 + 5i"),
            ("sqrt(-4) + 0i", "= 2i"),
            ("1 - i", "= 1 \u{2212} i"),
            ("w = 1 + i", "w = 1 + i \u{2014} enter keeps it"),
        ]);
        assert_eq!(read("i^2").outcome, Outcome::Value(-1.0));
        assert_eq!(
            read("e^(i pi)").answer(),
            "= \u{2212}1",
            "rounding is not an answer"
        );
        assert_eq!(
            read("e^(i pi) + 1 = 0").outcome,
            Outcome::Truth(Truth::True),
            "Euler's identity"
        );
        assert!(
            value_of("sqrt(-4)").is_nan(),
            "nobody asked for the complex numbers here"
        );
        assert_eq!(
            read("sum(i, i, 1, 3)").outcome,
            Outcome::Value(6.0),
            "a series counting with i means its own i"
        );
    }

    #[test]
    fn a_complex_value_at_every_point_is_drawn_as_colour() {
        let cube = read("z^3 - 1");
        assert_eq!(cube.drawing(), Some(Drawing::Domain));
        let at_one = cube.sample_complex(Point::at(1.0, 0.0));
        assert!(at_one.norm() < 1e-15, "a root of unity: {at_one:?}");
        let at_i = cube.sample_complex(Point::at(0.0, 1.0));
        assert!((at_i.re + 1.0).abs() < 1e-15 && (at_i.im + 1.0).abs() < 1e-15);
        assert_eq!(
            read("z^2 = -1").answer(),
            "the two sides are equal where every colour meets"
        );
        let real_curve = read("(x + i)(x - i)");
        assert_eq!(real_curve.drawing(), Some(Drawing::Curve(Var::X)));
        assert_eq!(
            real_curve.sample(Point::at(2.0, 0.0)),
            5.0,
            "a curve is drawn where its value is real"
        );
        assert!(read("x + i").sample(Point::at(2.0, 0.0)).is_nan());
    }

    #[test]
    fn an_iteration_puts_its_term_in_place_of_its_value_again_and_again() {
        // Newton's square root of two stays a ratio of whole numbers for all
        // six steps, and only the last one is rounded.
        assert_values(&[
            ("iterate((w + 2/w)/2, w, 1, 6)", std::f64::consts::SQRT_2),
            ("iterate(w, w, 3, 0)", 3.0),
        ]);
        assert_value_near("iterate(cos w, w, 1, 200)", 0.739_085_133_215_160_6, 1e-12);
        assert_value_near("iterate(1 + 1/w, w, 1, 60)", 1.618_033_988_749_895, 1e-15);
        assert!(
            value_of("iterate(w, w, 3, 1.5)").is_nan(),
            "a step and a half is not a number of steps"
        );
        assert_eq!(
            read("iterate(w + 1, w, 0, 10^8)").answer(),
            "iterate counts at most 10000000 terms, and this one has 100000000"
        );
        assert_eq!(
            read("iterate(x w (1 - w), w, 0.5, 100)").drawing(),
            Some(Drawing::Curve(Var::X)),
            "the logistic map, drawn against its rate"
        );
    }

    #[test]
    fn an_iteration_in_the_plane_draws_a_mandelbrot_set() {
        let mandelbrot = read("iterate(w^2 + z, w, 0, 40)");
        assert_eq!(mandelbrot.drawing(), Some(Drawing::Domain));
        assert!(
            !mandelbrot.sample_complex(Point::at(-1.0, 0.0)).is_nan(),
            "inside"
        );
        assert!(
            !mandelbrot.sample_complex(Point::at(0.25, 0.0)).is_nan(),
            "the cusp"
        );
        assert!(
            mandelbrot.sample_complex(Point::at(1.0, 1.0)).is_nan(),
            "outside, where the value ran off to infinity"
        );
        assert_eq!(
            read("iterate(w^2 + i, w, 0, 2)").answer(),
            "= \u{2212}1 + i"
        );
    }

    #[test]
    fn how_fast_a_point_escapes_is_a_count_with_no_value_inside_the_set() {
        let outside = read("escape(w^2 + z, w, 0, 100)");
        assert_eq!(outside.drawing(), Some(Drawing::Escape));
        assert!(
            outside.sample(Point::at(0.0, 0.0)).is_nan(),
            "never escapes"
        );
        assert!(outside.sample(Point::at(-1.0, 0.0)).is_nan());
        let far = outside.sample(Point::at(2.0, 2.0));
        assert_near(far, 1.787_649_393_356_925_7, 1e-12);
        let near = outside.sample(Point::at(-0.75, 0.1));
        assert_near(near, 33.953_334_233_507_41, 1e-9);
        assert!(
            far.is_finite() && near.is_finite() && far < near,
            "a point far out runs away sooner: {far} and {near}"
        );
        // Smooth: two points close together escape after nearly as long.
        let a = outside.sample(Point::at(0.4, 0.3));
        let b = outside.sample(Point::at(0.4005, 0.3));
        assert!((a - b).abs() < 0.5, "{a} and {b}");
        assert_eq!(read("abs(z)").drawing(), Some(Drawing::Field));
        assert_eq!(read("abs(z)").sample(Point::at(3.0, 4.0)), 5.0);
        assert!(
            value_of("escape(2w, w, 1, 5)").is_nan(),
            "doubling from one is still within reach after five steps"
        );
        // Past 256 at the ninth step, at 512.
        assert_value_near("escape(2w, w, 1, 10)", 10.0 - 512_f64.ln().log2(), 1e-12);
    }

    #[test]
    fn a_family_is_a_curve_for_every_member_or_a_list_of_values() {
        let taylor = read("family(sum((-1)^k x^(2k+1)/(2k+1)!, k, 0, n), n, 0, 4)");
        assert_eq!(taylor.drawing(), Some(Drawing::Family(Var::X)));
        assert_eq!(taylor.answer(), "5 curves, counting from 0 to 4");
        assert_eq!(taylor.members.len(), 5);
        assert_eq!(taylor.member(0, Point::at(0.5, 0.0)), 0.5, "the first is x");
        let fifth = taylor.member(4, Point::at(0.5, 0.0));
        // Short of sin by no more than the next term, 0.5¹¹/11!.
        let next = 0.5_f64.powi(11) / 39_916_800.0;
        assert!(
            (fifth - 0.5_f64.sin()).abs() <= next,
            "the last is all but sin: {fifth}"
        );
        assert!(taylor.member(5, Point::at(0.5, 0.0)).is_nan());

        let factorials = read("family(n!, n, 1, 6)");
        assert_eq!(factorials.answer(), "= 1, 2, 6, 24, 120, 720");
        assert_eq!(
            factorials.recordable().as_deref(),
            Some("1, 2e0, 6e0, 2.4e1, 1.2e2, 7.2e2")
        );
        assert_eq!(
            read("family(i^n, n, 0, 3)").answer(),
            "= 1, i, \u{2212}1, \u{2212}i"
        );
        assert_eq!(
            read("family(n, n, 1, 20)").answer(),
            "= 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, \u{2026} 8 more"
        );
    }

    #[test]
    fn a_family_written_where_it_cannot_be_says_why() {
        assert_answers(&[
            (
                "1 + family(n, n, 1, 3)",
                "A family is the whole line, never part of a calculation",
            ),
            (
                "family(n, n, 1, 3) = 2",
                "A family is the whole line, never part of a calculation",
            ),
            (
                "family(x y n, n, 1, 3)",
                "A family is drawn as curves, so its term may use x or y but not both",
            ),
            (
                "family(n x, n, 1, x)",
                "Where a family starts and stops counting have to be numbers",
            ),
            (
                "family(n x, n, 1, 100)",
                "family draws at most 64 members, and this one has 100",
            ),
        ]);
    }

    #[test]
    fn copied_lists_keep_every_member_without_changing_the_screen_summary() {
        with_all_regions(|_| {
            for count in [0, 1, 12, 13, 20, 64] {
                let values: Vec<_> = (0..count)
                    .map(|index| c(index as f64 - 16.0, 0.25))
                    .collect();
                let mut analysis = read("");
                analysis.outcome = Outcome::List(values.clone().into());
                let copied = analysis.recordable().expect("a list can be copied");
                assert!(!copied.contains('\u{2026}'), "{copied}");
                let members: Vec<_> = if copied.is_empty() {
                    Vec::new()
                } else {
                    copied.split(", ").collect()
                };
                assert_eq!(members.len(), count);
                for (written, expected) in members.iter().zip(&values) {
                    let actual = eval_complex_in(written, Angle::Radians, ANSWER_TERMS);
                    assert_eq!(actual, *expected, "{written}");
                }
                assert_eq!(analysis.answer_with(true), format!("= {copied}"));
                if count > 12 {
                    assert!(analysis.answer().contains('\u{2026}'));
                    assert!(analysis.history_display().unwrap().contains('\u{2026}'));
                    assert!(analysis
                        .history_value()
                        .unwrap()
                        .display()
                        .contains('\u{2026}'));
                }
            }
        });

        let family = read("family(n, n, 1, 20)");
        let copied = family.recordable().unwrap();
        assert_eq!(copied.split(", ").count(), 20);
        assert_eq!(
            copied.split(", ").last(),
            Some(format::copied_number(20.0).as_str())
        );
        assert_eq!(
            family.answer(),
            "= 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, \u{2026} 8 more"
        );
    }

    #[test]
    fn a_point_in_x_and_y_is_a_field_of_arrows() {
        let pendulum = read("(y, -sin x)");
        assert_eq!(pendulum.drawing(), Some(Drawing::Vectors));
        assert_eq!(
            pendulum.answer(),
            "a direction at every point \u{2014} the arrows follow it, gold where it is fast"
        );
        let (across, up) = pendulum.arrow(Point::at(std::f64::consts::FRAC_PI_2, 2.0));
        assert_eq!((across, up), (2.0, -1.0));
        assert!(read("(cos t, sin t)").arrow(Point::ORIGIN).0.is_nan());
    }

    #[test]
    fn a_field_with_starting_points_says_where_its_paths_start() {
        assert_eq!(
            read("(y, -sin x), (2.5, 0)").answer(),
            "a direction at every point, and the path through it from (2.5, 0)"
        );
        let several = read("(y, -sin x), (1, 0), (2, 0), (0, 2 + 0.5)");
        assert_eq!(
            several.answer(),
            "a direction at every point, and the paths through it from 3 places"
        );
        assert_eq!(several.starts(), vec![(1.0, 0.0), (2.0, 0.0), (0.0, 2.5)]);
    }

    #[test]
    fn primes_are_counted_and_divisors_shared_exactly() {
        assert_values(&[
            ("sum(isprime(n), n, 2, 100)", 25.0),
            ("sum(isprime(n), n, 2, 100000)", 9592.0),
            ("gcd(12, 18)", 6.0),
            ("lcm(4, 6, 10)", 60.0),
            ("gcd(2^40, 6^20)", 1_048_576.0),
        ]);
        assert_eq!(
            read("family(n, n, 1, 30) ").answer(),
            "= 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, \u{2026} 18 more"
        );
        let primes = read("sum(isprime(n), n, 2, x) = x/ln(x)");
        assert_eq!(primes.drawing(), Some(Drawing::Equation(Var::X)));
        assert_eq!(primes.side(EquationSide::Left, Point::at(30.5, 0.0)), 10.0);
    }

    #[test]
    fn an_orbit_in_the_plane_is_the_points_it_settles_onto() {
        let points = |input: &str| {
            let analysis = read(input);
            assert_eq!(analysis.drawing(), Some(Drawing::Cloud), "{input}");
            let Outcome::Attractor(points) = analysis.outcome else {
                unreachable!("an attractor's drawing comes from its outcome");
            };
            points
        };
        let ikeda = points("orbit(1 + 0.9w*exp(i*(0.4 - 6/(1 + abs(w)^2))), w, 0, 4000)");
        assert_eq!(ikeda.len(), 2000, "the second half of the steps");
        assert!(ikeda.iter().all(|point| point.norm() < 10.0));
        let henon = points("orbit(1 - 1.4re(w)^2 + im(w) + 0.3*re(w)*i, w, 0, 4000)");
        assert!(henon
            .iter()
            .all(|point| point.re.abs() < 1.3 && point.im.abs() < 0.4));
        assert_eq!(
            points("orbit(i*w, w, 1, 8)"),
            [Complex::I, Complex::real(-1.0), c(0.0, -1.0), Complex::ONE]
        );
        assert!(trouble("orbit(w^2 + z, w, 0, 100)").contains("cannot also use"));
        assert!(trouble("orbit(i*w, w, 1, 3000000)").contains("at most"));
    }

    #[test]
    fn a_family_of_complex_values_is_the_points_of_the_plane_they_are() {
        let spiral = read("family(n*exp(i*n)/isprime(n), n, 1, 1000)");
        assert_eq!(spiral.drawing(), Some(Drawing::Cloud));
        let points = spiral.points();
        assert_eq!(
            points.len(),
            168,
            "the primes below a thousand, and nothing else"
        );
        let seven = points[3];
        assert!(
            (seven.norm() - 7.0).abs() < 1e-12
                && (seven.arg() - (7.0 - 2.0 * std::f64::consts::PI)).abs() < 1e-12,
            "{seven:?}"
        );
        assert!(matches!(
            read("family(n*i, n, 1, 3000000)").outcome,
            Outcome::Trouble { .. }
        ));
        assert!(
            matches!(read("family(n, n, 1, 30)").outcome, Outcome::List(_)),
            "real values are still listed"
        );
    }

    #[test]
    fn an_orbit_is_where_an_iteration_settles() {
        let cycle = |input: &str| {
            let Outcome::List(values) = read(input).outcome else {
                panic!("{input} lists its cycle");
            };
            values.iter().map(|value| value.re).collect::<Vec<f64>>()
        };
        let close = |found: &[f64], known: &[f64]| {
            found.len() == known.len() && found.iter().zip(known).all(|(a, b)| (a - b).abs() < 1e-9)
        };
        let two = cycle("orbit(3.2 w (1 - w), w, 0.5, 1000)");
        assert!(
            close(&two, &[0.513_044_509_532_63, 0.799_455_490_467_37]),
            "{two:?}"
        );
        let four = cycle("orbit(3.5 w (1 - w), w, 0.5, 1000)");
        assert!(
            close(
                &four,
                &[
                    0.382_819_683_017_324,
                    0.500_884_210_307_218,
                    0.826_940_706_591_439,
                    0.874_997_263_602_464
                ]
            ),
            "{four:?}"
        );
        let drawn = read("orbit(x w (1 - w), w, 0.5, 1000)");
        assert_eq!(drawn.drawing(), Some(Drawing::Orbit(Var::X)));
        assert_eq!(drawn.orbit(3.2).len(), 500, "the second half of the steps");
        assert!(drawn.orbit(4.5).is_empty(), "it runs away past four");
        assert!(matches!(
            read("1 + orbit(x w (1 - w), w, 0.5, 1000)").outcome,
            Outcome::Trouble { .. }
        ));
        assert!(trouble("orbit(x w (1 - w), w, 0.5, 5000)").starts_with("orbit counts at most"));
    }

    #[test]
    fn cycle_grouping_preserves_distinct_states_at_every_scale() {
        for scale in [
            f64::from_bits(1),
            f64::MIN_POSITIVE,
            2.0_f64.powi(-34),
            1.0,
            2.0_f64.powi(900),
        ] {
            let expected = vec![-scale, scale];
            assert_eq!(super::cycle(vec![scale, -scale, scale, -scale]), expected);
            assert_eq!(super::cycle(vec![-scale, scale, -scale, scale]), expected);
            let input = format!("orbit(-w, w, {scale:e}, 100)");
            let analysis = read(&input);
            assert_eq!(
                analysis.history_value(),
                Some(HistoryValue::List(
                    vec![Complex::real(-scale), Complex::real(scale)].into()
                )),
                "{input}"
            );
        }
        assert_eq!(
            super::cycle(vec![0.0, -0.0, f64::NAN, f64::INFINITY]),
            vec![-0.0]
        );
        assert!(super::same_cycle_value(1.0, 1.0 + 5e-10));
        assert!(!super::same_cycle_value(1.0, 1.0 + 2e-9));
        assert!(!super::same_cycle_value(0.0, f64::from_bits(1)));
    }

    #[test]
    fn small_complex_coordinates_survive_analysis_and_numeric_history() {
        for (input, re, im) in [
            ("1 + 1e-15i", 1.0_f64, 1e-15_f64),
            ("1e-15 + i", 1e-15, 1.0),
            ("1e20 + i", 1e20, 1.0),
            ("-1 - 1e-15i", -1.0, -1e-15),
        ] {
            let analysis = read(input);
            assert_eq!(analysis.outcome, Outcome::Complex { re, im }, "{input}");
            assert_eq!(
                analysis.history_value(),
                Some(HistoryValue::Complex {
                    re: re.to_bits(),
                    im: im.to_bits(),
                    signature: None,
                }),
                "{input}"
            );
        }
        let family = read("family(1 + 1e-15i, n, 1, 3)");
        assert_eq!(
            family.history_value(),
            Some(HistoryValue::List(vec![c(1.0, 1e-15); 3].into()))
        );
    }

    #[test]
    fn the_parts_of_a_complex_number_are_taken_apart() {
        assert_values(&[
            ("re(2 + 3i)", 2.0),
            ("im(2 + 3i)", 3.0),
            ("arg(i)", std::f64::consts::FRAC_PI_2),
            ("re(3)", 3.0),
            ("im(3)", 0.0),
        ]);
        assert_eq!(
            read("conj(2 + 3i)").outcome,
            Outcome::Complex { re: 2.0, im: -3.0 }
        );
        assert_eq!(value_in("arg(-1)", Angle::Degrees), 180.0);
        assert!(value_of("arg(0)").is_nan());
        assert_value_near("diff(re(exp(i u)), u, pi/2)", -1.0, 1e-12);
        assert_value_near("diff(arg(u + i), u, 0)", -1.0, 1e-12);
    }

    #[test]
    fn hardys_function_is_real_along_the_critical_line() {
        let hardy = read("re(exp(i*(x/2*ln(x/(2pi)) - x/2 - pi/8 + 1/(48x)))*zeta(1/2 + i*x))");
        assert_eq!(hardy.drawing(), Some(Drawing::Curve(Var::X)));
        // This approximation oscillates infinitely often near zero. The
        // global answer now keeps those nearby roots; search the interval
        // containing the critical-line zero this test checks.
        let values = crate::solve::between(|x| hardy.sample(Point::at(x, 0.0)), 10.0, 20.0, 1_000);
        assert!(
            values
                .iter()
                .any(|zero| (zero - 14.134_725_141_734_694).abs() < 1e-9),
            "{values:?}"
        );
        assert_near(
            hardy.sample(Point::at(14.134_725_141_734_694, 0.0)),
            0.0,
            1e-12,
        );
        let size = read("abs(zeta(1/2 + i*x))").sample(Point::at(20.0, 0.0));
        let value = hardy.sample(Point::at(20.0, 0.0));
        assert_near(value.abs(), size, 1e-6);
    }

    #[test]
    fn bessel_functions_are_answered_and_have_slopes() {
        assert_value_near("besselj(0, 1)", 0.765_197_686_557_966_6, 1e-15);
        assert_value_near(
            "diff(besselj(0, u), u, 1)",
            -0.440_050_585_744_933_55,
            1e-15,
        );
        assert_eq!(
            read("besselj(2, x)").drawing(),
            Some(Drawing::Curve(Var::X))
        );
    }

    #[test]
    fn the_zeta_function_is_answered_and_drawn_over_the_plane() {
        assert_value_near("zeta(2)", std::f64::consts::PI.powi(2) / 6.0, 1e-15);
        assert_eq!(read("zeta(-2)").outcome, Outcome::Value(0.0));
        let plane = read("zeta(z)");
        assert_eq!(plane.drawing(), Some(Drawing::Domain));
        let first_zero = plane.sample_complex(Point::at(0.5, 14.134_725_141_734_694));
        assert!(first_zero.norm() < 1e-12, "{first_zero:?}");
    }

    #[test]
    fn the_mobius_function_sums_to_mertens_function() {
        assert_values(&[
            ("mu(30)", -1.0),
            ("sum(mu(n), n, 1, 1000)", 2.0),
            ("moebius(12)", 0.0),
        ]);
    }

    #[test]
    fn a_running_sum_is_drawn_as_far_as_a_million_terms() {
        let mertens = read("sum(mu(n), n, 1, x)");
        let at = |x: f64| mertens.sample(Point::at(x, 0.0));
        assert_eq!(at(100_000.5), -48.0, "far past what one point may count");
        assert_eq!(at(10_000.0), -23.0, "and back, from what was counted");
        assert_eq!(at(1000.0), 2.0);
        assert!(at(2_000_000.0).is_nan(), "past a million it is counted out");
        let harmonic = read("sum(1/n, n, 1, x) - ln(x)");
        assert_near(
            harmonic.sample(Point::at(1_000_000.0, 0.0)),
            0.577_216_164_901_323,
            1e-12,
        );
    }

    #[test]
    fn primes_are_counted_far_past_where_a_sum_could_count_them() {
        assert_values(&[("primepi(100)", 25.0), ("primepi(10^10)", 455_052_511.0)]);
        assert!(trouble("primepi(10^15)").starts_with("primepi counts the primes up to"));
        assert_eq!(
            read("x + primepi(10^9)").sample(Point::ORIGIN),
            50_847_534.0,
            "counted once for the whole drawing, as an answer is"
        );
        let theorem = read("primepi(x) = x/ln(x)");
        assert_eq!(
            theorem.side(EquationSide::Left, Point::at(1e6 + 0.5, 0.0)),
            78_498.0
        );
    }

    #[test]
    fn a_certified_answer_counts_every_solution_and_marks_only_real_ones() {
        // Strictly positive everywhere, though nearly nought at ±1: no root.
        let positive = read("(x^2-1)^2 + 1e-15 = 0");
        assert_eq!(positive.answer(), "no x makes this true");
        assert!(positive.marked().is_empty());
        assert_eq!(positive.single_solution(), None);

        // The pole two steps of the last digit above one is a separate place.
        let near_pole = read("(x-1)/(x-(1+2^-51)) = 0");
        assert_eq!(near_pole.answer(), "x = 1");
        assert_eq!(near_pole.marked(), &[1.0]);
        assert_eq!(near_pole.single_solution(), Some(1.0));
        assert_eq!(near_pole.note(), None);

        // Nine solutions: the eight nearest nought are shown, and the note
        // says there are nine, for the equation and for the curve alike.
        let nine = "(x-1)*(x-2)*(x-3)*(x-4)*(x-5)*(x-6)*(x-7)*(x-8)*(x-9)";
        for analysis in [read(&format!("{nine} = 0")), read(nine)] {
            assert!(
                analysis.answer().ends_with(", \u{2026}"),
                "{}",
                analysis.answer()
            );
            assert_eq!(analysis.marked().len(), 8);
            assert_eq!(analysis.single_solution(), None);
            assert_eq!(
                analysis.note().as_deref(),
                Some("the 8 nearest zero, of 9 in all")
            );
        }
    }

    #[test]
    fn an_unresolved_answer_says_why_and_offers_no_number() {
        // Two distinct solutions, one plus and one minus 2⁻¹⁰⁰, are both
        // nearest to one: they cannot be written as two numbers.
        let close = read("(x-1)^2 = 2^-200");
        assert_eq!(
            close.answer(),
            "solutions for x lie too close together to write apart"
        );
        assert_eq!(
            close.note().as_deref(),
            Some("exactly 2 distinct solutions")
        );
        assert!(close.marked().is_empty());
        assert_eq!(close.single_solution(), None);

        // √2 itself is a solution, but the nearest number to it is where
        // the left side has no value.
        let on_pole = read("(x^2-2)/(x-sqrt(2)) = 0");
        assert_eq!(
            on_pole.answer(),
            "a solution for x is too close to where a side has no value to write as a number"
        );
        assert!(on_pole.marked().is_empty());

        assert_eq!(
            read("x*2^1000 = 2^-100").answer(),
            "a solution for x is too close to 0 to write as a number"
        );
        assert_eq!(
            read("x/2^1000 = 2^1000").answer(),
            "a solution for x is too large to write as a number"
        );

        use crate::solve::{Limitation, Solution};
        for reason in [
            Limitation::Resource,
            Limitation::Arithmetic,
            Limitation::OutsideFiniteRange,
            Limitation::Collision,
            Limitation::RoundedToZero,
            Limitation::RoundedOnGuard,
        ] {
            for distinct_count in [None, Some(1), Some(3)] {
                let unresolved = Solution::Unresolved {
                    reason,
                    distinct_count,
                    represented_count: 0,
                };
                let mut equation = read("x^2 = 2");
                equation.outcome = Outcome::Solved {
                    var: Var::X,
                    solution: unresolved.clone(),
                };
                let mut curve = read("y^2 - 2");
                curve.outcome = Outcome::Curve {
                    var: Var::Y,
                    zeros: unresolved,
                };
                assert!(equation.answer().contains('x'), "{}", equation.answer());
                assert!(
                    curve.answer().starts_with("drawn as x against y — "),
                    "{}",
                    curve.answer()
                );
                for analysis in [&equation, &curve] {
                    assert!(analysis.marked().is_empty());
                    assert_eq!(analysis.single_solution(), None);
                    assert!(analysis.recordable().is_some());
                }
                let expected = match distinct_count {
                    None => (None, None),
                    Some(1) => (Some("exactly 1 solution"), Some("exactly 1 zero")),
                    Some(_) => (
                        Some("exactly 3 distinct solutions"),
                        Some("exactly 3 distinct zeros"),
                    ),
                };
                assert_eq!(
                    (equation.note().as_deref(), curve.note().as_deref()),
                    expected
                );
            }
        }
    }

    #[test]
    fn only_a_certified_count_of_one_is_the_answer_to_carry_on_with() {
        use crate::solve::Solution;
        let mut analysis = read("x = 3");
        assert_eq!(analysis.single_solution(), Some(3.0));
        // One representative shown is not one solution: the count decides.
        analysis.outcome = Outcome::Solved {
            var: Var::X,
            solution: Solution::Certified {
                values: vec![3.0],
                multiplicities: vec![1],
                total: 2,
            },
        };
        assert_eq!(analysis.single_solution(), None);
        analysis.outcome = Outcome::Solved {
            var: Var::X,
            solution: Solution::Certified {
                values: vec![3.0],
                multiplicities: vec![2],
                total: 1,
            },
        };
        assert_eq!(analysis.single_solution(), Some(3.0));
        assert_eq!(analysis.answer(), "x = 3");
        assert_eq!(read("exp(x) = 2").single_solution(), None);
        // A curve's zero is never an equation's answer.
        assert_eq!(read("x - 3").single_solution(), None);
    }

    #[test]
    fn a_flow_ends_where_its_rate_takes_it() {
        assert_value_near("flow(-p, p, 1, 1)", (-1.0_f64).exp(), 1e-12);
        assert_value_near("flow((q, -p), (p, q), (1, 0), pi)", -1.0, 1e-10);
        // What it answers is read where it ends: a spring keeps its energy.
        assert_value_near("flow((q, -p), (p, q), (3, 4), 7, p^2 + q^2)", 25.0, 1e-8);
        // `t` inside the rate is the time so far: p' = t gives t²/2.
        assert_value_near("flow(t, p, 0, 3)", 4.5, 1e-10);
    }

    #[test]
    fn a_flow_counts_inside_a_series_and_a_definition() {
        assert_value_near(
            "sum(flow(-p, p, n, 1), n, 1, 3)",
            6.0 / std::f64::consts::E,
            1e-10,
        );
        let definitions = define_all(&["f(s) = flow(-p, p, s, 1)"]);
        let Outcome::Value(defined) = after(&definitions, "f(2) + sum(f(k), k, 1, 2)").outcome
        else {
            panic!("an answer");
        };
        assert_near(defined, 5.0 / std::f64::consts::E, 1e-10);
    }

    #[test]
    fn a_flow_from_every_point_is_coloured_by_where_its_two_names_end() {
        let pendulum = read("flow((u, -sin p), (p, u), (x, y), 2)");
        assert_eq!(pendulum.drawing(), Some(Drawing::Phase));
        assert_eq!(
            pendulum.answer(),
            "a flow from every point, coloured by the two values it ends at"
        );
        assert_eq!(pendulum.time_span(), Some((0.0, 2.0)));
        assert_eq!(pendulum.phase(Point::at(0.0, 0.0)), Some((0.0, 0.0)));
        let (angle, speed) = pendulum.phase(Point::at(0.5, 0.0)).unwrap();
        assert!(angle.abs() < 0.5 && speed.abs() < 0.5, "{angle} {speed}");
        // Drawn back to its start by the slider, it is where it was let go.
        let (angle, speed) = pendulum.phase(Point::at(0.5, 0.0).running(0.0)).unwrap();
        assert_near(angle, 0.5, 1e-12);
        assert_near(speed, 0.0, 1e-12);
        // One value of a flow over the plane is an ordinary field.
        let energy = read("flow((q, -p), (p, q), (x, y), 1, p^2 + q^2)");
        assert_eq!(energy.drawing(), Some(Drawing::Field));
        assert_eq!(energy.time_span(), Some((0.0, 1.0)));
        assert_near(energy.sample(Point::at(1.0, 2.0)), 5.0, 1e-6);
    }

    #[test]
    fn a_flow_written_wrongly_says_how_to_write_it() {
        for (input, expected) in [
            (
                "flow(q, (p, p), (1, 1), 1)",
                "p is named twice in the same flow",
            ),
            (
                "flow(-x, x, 1, 1)",
                "x is drawn along an axis, so name what flows something such as p",
            ),
            (
                "flow((q, -p), (p, q), 1, 1)",
                "Where a flow starts has a part for each of its names, written as a point: (1, 0)",
            ),
            (
                "flow(-p, (p, q), (1, 0), 1)",
                "The rate of a flow has a part for each of its names, written as a point: (q, -p)",
            ),
            (
                "diff(flow(-p, p, x, 1), x)",
                "The derivative of a flow is not one this calculator works out",
            ),
        ] {
            assert_eq!(trouble(input), expected, "{input}");
        }
        assert!(trouble("flow(-p)").starts_with("flow is written flow(rate, (p, q), start, time)"));
    }

    #[test]
    fn a_point_in_space_that_flows_is_traced_from_where_it_starts() {
        let lorenz = read("(10(y - x), x(28 - z) - y, xy - 8z/3), (1, 1, 1), 0 <= t <= 20");
        assert_eq!(lorenz.drawing(), Some(Drawing::Space));
        assert_eq!(
            lorenz.answer(),
            "the path a flow takes through space as t runs from 0 to 20"
        );
        assert_eq!(lorenz.time_span(), Some((0.0, 20.0)));
        let spatial = lorenz.space.as_ref().unwrap();
        assert_eq!(spatial.curves.len(), 1);
        let curve = &spatial.curves[0];
        assert_eq!(curve.points[0], [1.0, 1.0, 1.0]);
        assert_eq!(*curve.times.last().unwrap(), 20.0);
        assert!(curve.points.len() > 1_000, "{}", curve.points.len());
        assert!(
            spatial.low[0] < -10.0 && spatial.high[0] > 10.0,
            "{spatial:?}"
        );
        assert!(
            spatial.low[2] >= 0.0 && spatial.high[2] < 55.0,
            "{spatial:?}"
        );
        let two = read("(y, -x, 0), (1, 0, 0), (2, 0, 1)");
        assert_eq!(two.space.as_ref().unwrap().curves.len(), 2);
        assert_eq!(two.time_span(), Some((0.0, 50.0)));
        assert!(two.answer().contains("from 2 starts"), "{}", two.answer());
    }

    #[test]
    fn a_point_in_space_that_moves_with_t_is_a_path_through_space() {
        let helix = read("(cos t, sin t, t/5)");
        assert_eq!(helix.drawing(), Some(Drawing::Space));
        assert_eq!(
            helix.answer(),
            format!(
                "a path through space, traced as t runs from 0 to {}",
                format::number(std::f64::consts::TAU)
            )
        );
        let curve = &helix.space.as_ref().unwrap().curves[0];
        let end = curve.points.last().unwrap();
        assert_near(end[0], 1.0, 1e-9);
        assert_near(end[1], 0.0, 1e-9);
        assert_near(end[2], std::f64::consts::TAU / 5.0, 1e-9);
        assert!(trouble("(1, 2, 3)").starts_with("A curve through space moves with t"));
        assert!(trouble("(1, 2, 3, 4)").starts_with("A point has two parts, or three"));
        assert!(trouble("(i t, t, t)").contains("real numbers"));
    }

    #[test]
    fn a_flow_through_space_that_runs_away_says_where_it_stopped() {
        let away = read("(x^2, 0, 0), (1, 0, 0), 0 <= t <= 2");
        assert_eq!(away.drawing(), Some(Drawing::Space));
        let note = away.note().expect("a note");
        assert!(
            note.starts_with("the flow could not go on past t = "),
            "{note}"
        );
    }

    /// The lines the demonstration of flows is written with read as what
    /// they are said to draw.
    #[test]
    fn the_demonstration_lines_draw_what_they_say() {
        assert_value_near("flow(-p, p, 1, 1)", 0.367_879_441_171, 1e-12);
        assert_value_near("flow((q, -p), (p, q), (3, 4), 7, p^2 + q^2)", 25.0, 1e-8);
        for (line, curves) in [
            (
                "(10(y - x), x(28 - z) - y, xy - 8z/3), (1, 1, 1), 0 <= t <= 50",
                1,
            ),
            (
                "(10(y - x), x(28 - z) - y, xy - 8z/3), (1, 1, 1), (1.001, 1, 1), 0 <= t <= 40",
                2,
            ),
            (
                "(-y - z, x + 0.2y, 0.2 + z(x - 5.7)), (1, 1, 0), 0 <= t <= 200",
                1,
            ),
            (
                "(sin(y) - 0.208x, sin(z) - 0.208y, sin(x) - 0.208z), (0.1, 0, 0), 0 <= t <= 400",
                1,
            ),
            ("((2 + cos(3t)) cos(2t), (2 + cos(3t)) sin(2t), sin(3t))", 1),
            ("(cos t, sin t, t/5), 0 <= t <= 8pi", 1),
        ] {
            let analysis = read(line);
            assert_eq!(analysis.drawing(), Some(Drawing::Space), "{line}");
            assert_eq!(analysis.note(), None, "{line} runs to its end");
            let spatial = analysis.space.as_ref().unwrap();
            assert_eq!(spatial.curves.len(), curves, "{line}");
            assert!(
                spatial.curves.iter().all(|curve| curve.points.len() > 500),
                "{line}"
            );
        }
        let definitions = define_all(&[
            "a(p, q, u, v) = (-29.43 sin(p) - 9.81 sin(p - 2q) - 2 sin(p - q) (v^2 + u^2 cos(p - q))) / (3 - cos(2p - 2q))",
            "b(p, q, u, v) = 2 sin(p - q) (2u^2 + 19.62 cos(p) + v^2 cos(p - q)) / (3 - cos(2p - 2q))",
        ]);
        let after = |line: &str| after(&definitions, line);
        let pendulums =
            after("flow((u, v, a(p, q, u, v), b(p, q, u, v)), (p, q, u, v), (x, y, 0, 0), 10)");
        assert_eq!(pendulums.drawing(), Some(Drawing::Phase));
        assert_eq!(pendulums.time_span(), Some((0.0, 10.0)));
        assert_eq!(pendulums.phase(Point::at(0.0, 0.0)), Some((0.0, 0.0)));
        let energy = "flow((u, v, a(p, q, u, v), b(p, q, u, v)), (p, q, u, v), (x, y, 0, 0), 10, u^2 + v^2/2 + u v cos(p - q) - 19.62 cos(p) - 9.81 cos(q))";
        let swinging = after(energy);
        assert_eq!(swinging.drawing(), Some(Drawing::Field));
        let start = -19.62 * 0.3_f64.cos() - 9.81 * 0.2_f64.cos();
        assert_near(swinging.sample(Point::at(0.3, -0.2)), start, 1e-4);
        for line in [
            "flow((u, -sin(p)), (p, u), (x, y), 10)",
            "flow((u, -sin(p)), (p, u), (x, y), 10, cos(p))",
        ] {
            assert!(after(line).time_span().is_some(), "{line} has a slider");
        }
    }

    pub(crate) const MANDELBULB_DEFINITIONS: [&str; 3] = [
        "r(a, b, c) = sqrt(a^2 + b^2 + c^2)",
        "th(a, b, c) = 8 acos(c / r(a, b, c))",
        "ph(a, b, c) = 8 atan2(b, a)",
    ];
    pub(crate) const MANDELBULB: &str = "3d: escape((r(a, b, c)^8 sin(th(a, b, c)) cos(ph(a, b, c)) + x, r(a, b, c)^8 sin(th(a, b, c)) sin(ph(a, b, c)) + y, r(a, b, c)^8 cos(th(a, b, c)) + z), (a, b, c), (x, y, z), 10)";

    pub(crate) fn mandelbulb() -> Analysis {
        after(&define_all(&MANDELBULB_DEFINITIONS), MANDELBULB)
    }

    #[test]
    fn a_line_after_3d_is_a_shape_in_space() {
        let ball = read("3d: x^2 + y^2 + z^2 = 1");
        assert_eq!(ball.drawing(), Some(Drawing::Solid));
        assert_eq!(ball.answer(), "a shape in space \u{2014} drag to turn it");
        assert!(ball.shape_at([0.0, 0.0, 0.0]) < 0.0, "inside");
        assert!(ball.shape_at([0.0, 0.0, 1.5]) > 0.0, "outside");
        assert_eq!(ball.space_box(), Some(([-2.0; 3], [2.0; 3])));
        let wide = read("3d(2pi): sin(x) cos(y) + sin(y) cos(z) + sin(z) cos(x)");
        assert_eq!(wide.drawing(), Some(Drawing::Solid));
        let reach = std::f64::consts::TAU;
        assert_eq!(wide.space_box(), Some(([-reach; 3], [reach; 3])));
        let bulb = mandelbulb();
        assert_eq!(bulb.drawing(), Some(Drawing::Solid));
        assert_eq!(
            bulb.answer(),
            "the points of space that never run away \u{2014} drag to turn them"
        );
        assert!(
            bulb.shape_at([0.1, 0.1, 0.1]) < 0.0,
            "the middle never runs away"
        );
        assert!(
            bulb.shape_at([1.9, 1.9, 1.9]) > 0.0,
            "a far corner runs away at once"
        );
        assert_eq!(
            trouble("3d: x + t = 1"),
            "A shape in space is drawn over x, y and z, and has no t"
        );
        assert!(trouble("3d:").starts_with("A shape in space is written after 3d:"));
        assert!(trouble("3d(0): x = 1").starts_with("How far a shape in space reaches"));
    }

    #[test]
    fn an_escape_of_two_names_is_the_escape_of_one_complex_number() {
        let pairs = read("escape((a^2 - b^2 + x, 2a b + y), (a, b), (0, 0), 60)");
        let complex = read("escape(w^2 + z, w, 0, 60)");
        assert_eq!(pairs.drawing(), Some(Drawing::Escape));
        for (x, y) in [
            (-0.75, 0.1),
            (0.3, 0.5),
            (-1.3, 0.05),
            (0.0, 0.0),
            (0.26, 0.0),
        ] {
            let at = Point::at(x, y);
            let (two, one) = (pairs.sample(at), complex.sample(at));
            assert!(
                (two.is_nan() && one.is_nan()) || (two - one).abs() < 1e-9,
                "({x}, {y}): {two} against {one}"
            );
        }
        let iterated = value_of("iterate((a + b, a), (a, b), (1, 0), 10)");
        assert_eq!(iterated, 89.0, "the Fibonacci numbers");
    }

    #[test]
    fn constant_symbolic_and_near_identity_truths() {
        assert_truths(
            &[
                "sqrt(3 + 2*sqrt(2)) = 1 + sqrt(2)",
                "1 / (sqrt(2) - 1) = sqrt(2) + 1",
                "sin(pi/6) = 1/2",
                "cos(pi/4) = sqrt(2)/2",
                "sin(pi/3) = sqrt(3)/2",
                "phi^2 = phi + 1",
                "cos(1) = sin(1 + pi/2)",
                "e^(i*pi) + 1 = 0",
            ],
            Truth::True,
        );
        assert_truths(
            &[
                "1 = 1 + 1e-13",
                "1 = 1 + 1e-17",
                "cos(1) = sin(1 + 1.5707963267948966)",
                "sqrt(2) = 1.4142135623730951",
                "1 + i = 1 + 1e-13 + i",
            ],
            Truth::False,
        );
    }

    #[test]
    fn two_variable_and_complex_identities_are_detected_soundly() {
        for input in [
            "sin(x + y) = sin(x) cos(y) + cos(x) sin(y)",
            "(x + y)^2 = x^2 + 2 x y + y^2",
            "hypot(x, y)^2 = x^2 + y^2",
            "e^(x + y) = e^x * e^y",
            "e^(i*(x + y)) = e^(i*x) * e^(i*y)",
        ] {
            let analysed = read(input);
            assert_eq!(
                analysed.outcome,
                Outcome::Identity { proven: true },
                "{input}"
            );
            assert_eq!(analysed.drawing(), None, "{input}");
            assert_eq!(
                analysed.answer(),
                "true wherever both original sides are defined",
                "{input}"
            );
        }
        assert_eq!(read("x^2 + y^2 = 1").outcome, Outcome::Implicit);

        for input in ["e^(i*x) = cos(x) + i*sin(x)", "cos(i*x) = cosh(x)"] {
            assert_eq!(
                read(input).outcome,
                Outcome::Solved {
                    var: Var::X,
                    solution: crate::solve::Solution::EveryDefinedValue,
                },
                "{input}"
            );
        }

        // Branch-cut failure in complex mode: ln(x*y) != ln(x) + ln(y) for negative reals.
        let complex_log = read("ln(x*y) + 0*i = ln(x) + ln(y)");
        assert!(
            !matches!(complex_log.outcome, Outcome::Identity { .. }),
            "complex ln(x*y) = ln(x) + ln(y) must not be claimed as an identity, got {:?}",
            complex_log.outcome
        );
    }

    #[test]
    fn piecewise_region_readouts_format_in_english_and_german() {
        let abs_eq = read("abs(x) = x");
        assert_eq!(abs_eq.answer(), "true for x \u{2265} 0, false otherwise");
        assert_eq!(
            read("abs(x - 1) + abs(x + 1) = 2").answer(),
            "true for \u{2212}1 \u{2264} x \u{2264} 1, false otherwise"
        );
        assert_eq!(
            read("(x - 2) * (abs(x) + x) = 0").answer(),
            "true for x \u{2264} 0 or x = 2, false otherwise"
        );
        let german = seeddesk_app_services::regional::Preferences {
            language: seeddesk_app_services::regional::Language::German,
            language_selected: true,
            region: Some(Region::Germany),
            ..seeddesk_app_services::regional::Preferences::default()
        };
        seeddesk_app_services::regional::with_preferences(&german, || {
            assert_eq!(
                read("abs(x) = x").answer(),
                "Wahr f\u{fc}r x \u{2265} 0, sonst falsch"
            );
            assert_eq!(
                read("(x - 2) * (abs(x) + x) = 0").answer(),
                "Wahr f\u{fc}r x \u{2264} 0 oder x = 2, sonst falsch"
            );
        });
    }

    #[test]
    fn constant_precision_large_decimals_non_strict_powers_and_unproven_readout() {
        // S11: IEEE non-strict 1^NaN = 1 and 0^0 = 1.
        assert_truths(&["1^ln(-1) = 1", "0^0 = 1"], Truth::True);

        // S17: Ball::add must not collapse precision on short midpoints like 1 + 1e-20.
        assert_truths(
            &["cos(1e-10) = 1", "exp(1e-20) = 1", "sin(pi + 1e-30) = 0"],
            Truth::False,
        );

        // S18 + Iter-2 S2: exact decimal literals beyond binary64 precision and i128 range.
        assert_truths(
            &[
                "1e39 = 10^39",
                "1 / 10^39 = 1e-39",
                "2^64 = 18446744073709551616",
                "9007199254740993 = 2^53 + 1",
                "1e-400 = 10^-400",
                "1 + 1e-17 = 1.00000000000000001",
            ],
            Truth::True,
        );
        assert_truths(
            &[
                "1.00000000000000001 = 1",
                "9007199254740993 = 2^53",
                "1e-400 = 0",
            ],
            Truth::False,
        );
        // Iter-2 Nit 6: non-strict min(1, 0^(-1)) = 1 must not falsely report Undefined.
        assert_ne!(
            read("min(1, 0^(-1)) = 1").outcome,
            Outcome::Truth(Truth::Undefined)
        );

        // S19: tanh(100) = 1 is strictly unequal (difference ~2.8e-87), never True.
        assert_eq!(read("tanh(100) = 1").outcome, Outcome::Truth(Truth::False));
        // Unproven tight numerical agreement must be labelled Truth::Checked, never plain Truth::True.
        let tight = read("atan(sinh(1000)) = pi / 2");
        assert!(
            matches!(tight.outcome, Outcome::Truth(Truth::Checked | Truth::False)),
            "atan(sinh(1000)) = pi/2 must never claim proven Truth::True, got {:?}",
            tight.outcome
        );
        if tight.outcome == Outcome::Truth(Truth::Checked) {
            assert_eq!(tight.answer(), "true to every digit checked; not proven");
            assert!(!tight.is_plain_answer());
        }

        // S16: Constant in realness preserves real field drawing for pi*(x+i*y)*(x-i*y).
        assert_eq!(read("pi * (x + i*y) * (x - i*y)").outcome, Outcome::Field);

        // Iter-3 S1 & Iter-5 S1: over-precise tiny literals near DBL_MIN must never collapse
        // to 0 in f64 or falsely certify NoValue/x=0 via f64 freezing.
        assert_eq!(
            read("2.2250738585072013830902327173324e-308").outcome,
            Outcome::Value(f64::MIN_POSITIVE)
        );
        assert_eq!(
            read("2.2250738585072013830902327173324e-308 = 2.2250738585072014e-308").outcome,
            Outcome::Truth(Truth::False)
        );
        assert!(
            !matches!(
                read("x * 2.2250738585072013830902327173324e-308 = 1").outcome,
                Outcome::Solved {
                    solution: crate::solve::Solution::NoValue,
                    ..
                }
            ),
            "Iter-3 S1 must not claim NoValue"
        );
        assert!(
            !matches!(
                read("x = 1.0000000000000000001e-300").outcome,
                Outcome::Solved {
                    solution: crate::solve::Solution::Certified { .. }
                        | crate::solve::Solution::NoValue,
                    ..
                }
            ),
            "Iter-3/5 S1 must not certify a rounded f64 root or NoValue"
        );
        // Iter-3 N3: >200-digit lossy literals must not claim EveryDefinedValue in solve().
        let huge_a = format!("1.{}1", "0".repeat(240));
        let huge_b = format!("1.{}2", "0".repeat(240));
        let lossy_eq = format!("x * {huge_a} = x * {huge_b}");
        assert!(
            !matches!(
                read(&lossy_eq).outcome,
                Outcome::Solved {
                    solution: crate::solve::Solution::EveryDefinedValue,
                    ..
                }
            ),
            "Iter-3 N3 lossy >200-digit literal equation must not claim EveryDefinedValue"
        );
        // Iter-4 N2: lossy curve zeros must also not claim EveryDefinedValue.
        let lossy_curve = format!("x * {huge_a} - x * {huge_b}");
        assert!(
            !matches!(
                read(&lossy_curve).outcome,
                Outcome::Curve {
                    zeros: crate::solve::Solution::EveryDefinedValue,
                    ..
                }
            ),
            "Iter-4 N2 lossy curve must not claim EveryDefinedValue zeros"
        );
        assert!(
            !matches!(
                read("1.00000000000000001 * x - x").outcome,
                Outcome::Curve {
                    zeros: crate::solve::Solution::EveryDefinedValue,
                    ..
                }
            ),
            "non-zero decimal curve must not claim EveryDefinedValue zeros"
        );

        // Iter-4 S1 & N1: exact decimal AST nodes preserve bit-exact f64 rounding at
        // power-of-two binade boundaries and rounding ties, while staying exact symbolically.
        assert_eq!(
            read("6.52530446799852420795039053456e-55").outcome,
            Outcome::Value(2_f64.powi(-180))
        );
        assert_eq!(
            read("2.842170943040400604644978e-14").outcome,
            Outcome::Value(2_f64.powi(-45))
        );
        assert_eq!(
            read("4.656612873077392350650332e-10").outcome,
            Outcome::Value(2_f64.powi(-31))
        );
        assert_eq!(
            read("5.684341886080801209289956e-14").outcome,
            Outcome::Value(2_f64.powi(-44))
        );
        assert_eq!(
            read("9007199254740992.999999999999999999999999").outcome,
            Outcome::Value(9_007_199_254_740_992.0)
        );
        assert_eq!(
            read("6.52530446799852420795039053456e-55 = 2^-180").outcome,
            Outcome::Truth(Truth::False)
        );
        assert_eq!(
            read("6.52530446799852420795039053456e-55 = 652530446799852420795039053456 / 10^84")
                .outcome,
            Outcome::Truth(Truth::True)
        );
        // Underflowed exact decimals must never falsely certify NoValue or x=0 via f64 freezing.
        assert!(
            !matches!(
                read("x * 1e-400 = 1").outcome,
                Outcome::Solved {
                    solution: crate::solve::Solution::NoValue,
                    ..
                }
            ),
            "x * 1e-400 = 1 has real root 10^400 and must not claim NoValue"
        );
        assert_eq!(
            read("1e-400 * x = 10^-400 * x").outcome,
            Outcome::Solved {
                var: Var::X,
                solution: crate::solve::Solution::EveryDefinedValue,
            }
        );

        // Iter-5 S2: simplify re-emitting terminating rationals must preserve bit-exact f64.
        let (Outcome::Value(tan_direct), Outcome::Value(tan_plus_zero)) = (
            read("tan(1.57079632679489661923)").outcome,
            read("tan(1.57079632679489661923 + 0)").outcome,
        ) else {
            panic!("expected numeric Value for tan(L) and tan(L + 0)");
        };
        assert_eq!(
            tan_plus_zero.to_bits(),
            tan_direct.to_bits(),
            "Iter-5 S2 tan(L + 0) must match tan(L) bit-for-bit"
        );
        let (Outcome::Value(prod_direct), Outcome::Value(prod_plus_zero)) = (
            read("1.57079632679489661923 * sin(1)").outcome,
            read("1.57079632679489661923 * sin(1) + 0").outcome,
        ) else {
            panic!("expected numeric Value for L*sin(1) and L*sin(1)+0");
        };
        assert_eq!(
            prod_plus_zero.to_bits(),
            prod_direct.to_bits(),
            "Iter-5 S2 L*sin(1)+0 must match L*sin(1) bit-for-bit"
        );

        // Iter-6 S-A: exact dyadic symbolic ANS (1/2^60) must remain certifiable in `ANS * x = 1`.
        let prev = read("1 / 2^60");
        let Outcome::Value(prev_val) = prev.outcome else {
            panic!("expected scalar Value for 1 / 2^60, got {:?}", prev.outcome);
        };
        let ans = crate::expr::Answer {
            value: prev_val,
            expr: prev.symbolic_answer.clone(),
            exact: prev.answer_is_exact,
        };
        let next = Analysis::after_answer(Some(&ans), "ANS * x = 1", Angle::Radians, &[]);
        match next.outcome {
            Outcome::Solved {
                solution: crate::solve::Solution::Certified { values, .. },
                ..
            } => {
                assert_eq!(values, vec![2_f64.powi(60)]);
            }
            other => panic!(
                "Iter-6 S-A expected Certified 2^60 for `1/2^60` then `ANS*x=1`, got {other:?}"
            ),
        }
    }
}
