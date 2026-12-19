//! Translates analysis expressions to WGSL before plane.wgsl, matching eval/complex order;
//! integrals, families, orbits, prime/divisor/zeta/Bessel, and standalone series stay on CPU.
//! GPU f64 lacks sin/exp/log, so such lines use f32 (Program::approximate) and only draw on GPU
//! while the view is wide enough for f32 pixel placement.

use std::collections::HashSet;
use std::fmt::Write as _;

use crate::analysis::{Analysis, Drawing};
use crate::eval::{Angle, SAMPLE_TERMS};
use crate::expr::{BinaryOp, Expr, Flow, Function, Motion, Series, Statement, Var};
use crate::plot::{ESCAPE_PALETTE, ESCAPE_PERIOD};
use crate::theme;

const PLANE: &str = include_str!("plane.wgsl");

/// How a picture of the plane colours one pixel: as the point of the plane
/// in its middle is coloured. A shape in space writes its own, which casts
/// the pixel's ray instead.
pub(crate) const PLANAR_PIXEL: &str = "\nfn colour_pixel(across: R, down: R) -> vec4<f32> {\n    let at = world(across, down);\n    return colour_at(at.x, at.y);\n}\n";

/// The most parts a line may have and still be written out: far beyond what
/// a person types, and short of a shader that takes the card seconds to
/// build.
const MOST_NODES: usize = 4_000;

/// The largest whole power a line's own number is multiplied out to, as
/// `Complex::power` multiplies it out.
const MULTIPLIED_OUT: f64 = 1024.0;

/// Weighted arithmetic operations counted as one step of work (16), so long expressions share frame
/// budgets proportionally across bands.
const PARTS_PER_STEP: u64 = 16;

/// 1 + 10 scalar correction ops per complex Neumaier step (heuristic, not a timing model).
const COMPLEX_SUM_WORK: u64 = 11;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Precision {
    Single,
    Double,
}

#[derive(Clone, Debug)]
pub struct Program {
    pub source: String,
    /// Whether some part of the line is worked out in single precision even
    /// in a double-precision shader: a sine, an exponential, a logarithm, or
    /// a power that is not a whole number written in the line.
    pub approximate: bool,
    /// About how many steps one point of the picture may take, which is what
    /// a picture is cut into bands by so no pass holds the card for long.
    pub cost: u64,
    /// For a curve through space, its stretches as the card keeps them;
    /// the source then draws them rather than the plane.
    pub curves: Option<std::sync::Arc<crate::space::Curves>>,
    /// Flows always run in single precision even on f64 GPUs: thousands of steps per pixel diverge
    /// chaotically from CPU digits anyway, and f64 is much slower on most cards.
    pub single: bool,
    /// Whether a shape in space is drawn a second time, from four points
    /// inside every pixel, once it is drawn from one: an escape, whose
    /// surface is finer than a pixel wherever it is looked at.
    pub smoothed: bool,
}

pub fn program(analysis: &Analysis, precision: Precision) -> Option<Program> {
    let drawing = analysis.drawing()?;
    if drawing == Drawing::Space {
        return analysis.space.as_deref().map(crate::space::program);
    }
    if drawing == Drawing::Solid {
        return solid_program(analysis, precision);
    }
    let statement = analysis.statement.as_ref()?;
    let complex = analysis.complex;
    if drawing == Drawing::Phase {
        return phase_program(analysis, statement, precision);
    }
    let colouring = match (drawing, complex) {
        (Drawing::Field, false) => "field_colour(sample(x, y))",
        (Drawing::Field, true) => "field_colour(real_part(sample(x, y)))",
        (Drawing::Escape, false) => "escape_colour(sample(x, y))",
        (Drawing::Escape, true) => "escape_colour(real_part(sample(x, y)))",
        (Drawing::Domain, true) => "domain_colour(sample(x, y))",
        _ => return None,
    };
    let sides: Vec<&Expr> = std::iter::once(&statement.left)
        .chain(statement.right.as_ref())
        .collect();
    if sides.iter().map(|side| nodes(side)).sum::<usize>() > MOST_NODES {
        return None;
    }
    let mut writer = Writer::new(complex, precision);
    writer.angle = analysis.angle;
    let mut functions = String::new();
    let mut cost = 1_u64;
    for (index, side) in sides.iter().enumerate() {
        crate::work::checkpoint();
        functions.push_str(&writer.side(index, side)?);
        let per_term = if complex { COMPLEX_SUM_WORK } else { 1 };
        // Flows take as many steps as their time requires (u64::MAX), whereas non-flow expressions
        // cap total series terms across all samples.
        let most = if side.has_flow() {
            u64::MAX
        } else {
            let step = (parts(side, complex, true) / PARTS_PER_STEP).max(1);
            SAMPLE_TERMS.saturating_mul(per_term).saturating_mul(step)
        };
        cost = cost
            .saturating_add(series_cost(side, complex).min(most))
            .saturating_add(parts(side, complex, false) / PARTS_PER_STEP);
    }
    let kind = if complex { "C" } else { "R" };
    let sample = match (sides.len(), complex) {
        (1, _) => "side_0(x, y)",
        (_, true) => "c_sub(side_0(x, y), side_1(x, y))",
        (_, false) => "side_0(x, y) - side_1(x, y)",
    };
    let mut source = header(precision, analysis.angle);
    source.push_str(&plane_source(precision, writer.hypot, writer.hypot_slope));
    source.push_str(&functions);
    let _ = write!(
        source,
        "\nfn sample(x: R, y: R) -> {kind} {{\n    return {sample};\n}}\n\
         \nfn colour_at(x: R, y: R) -> vec4<f32> {{\n    return {colouring};\n}}\n"
    );
    source.push_str(PLANAR_PIXEL);
    Some(Program {
        source,
        approximate: writer.approximate,
        cost,
        curves: None,
        single: sides.iter().any(|side| side.has_flow()),
        smoothed: false,
    })
}

const SOLID: &str = include_str!("solid.wgsl");

/// How many equal steps a ray takes through the box where its shape says
/// nothing of how far away it is.
const SOLID_STEPS: u64 = 192;

/// How many times a ray works its shape out while it looks for it, at most:
/// the equal steps, or the shorter and longer ones an escape's estimate of
/// its distance takes.
const SOLID_SAMPLES: u64 = 256;

/// How many halvings find where a ray goes inside, how many points about
/// the surface say which way it faces, and how many further out along that
/// say how open it stands to the light, as `solid.wgsl` takes them.
const SOLID_HALVINGS: u64 = 10;
const SOLID_FACINGS: u64 = 4;
const SOLID_SHADINGS: u64 = 3;

/// What working out an escape with the slopes of its names costs against
/// working it out alone: every part that moves with the point works out its
/// value and the three parts of its slope.
const SLOPE_WORK: u64 = 4;

/// Emits fn probe(x, y, z) before SOLID (negative inside the shape), plus surface distance and
/// colour for escapes.
fn solid_program(analysis: &Analysis, precision: Precision) -> Option<Program> {
    let statement = analysis.statement.as_ref()?;
    let crate::analysis::Outcome::Solid { escape, .. } = analysis.outcome else {
        return None;
    };
    if analysis.complex {
        return None;
    }
    let sides: Vec<&Expr> = std::iter::once(&statement.left)
        .chain(statement.right.as_ref())
        .collect();
    if sides.iter().map(|side| nodes(side)).sum::<usize>() > MOST_NODES {
        return None;
    }
    let mut writer = Writer::new(false, precision);
    writer.angle = analysis.angle;
    let escaping = match (&statement.left, &statement.right, escape) {
        (Expr::Flow(flow), None, Some(_)) if flow.motion == Motion::Escape => Some(flow),
        _ => None,
    };
    let (functions, samples, work) = if let Some(flow) = escaping {
        let work = steps(&statement.left, false);
        // The escape with the slopes of its names where every rate has
        // one, which lets a ray leap towards it; without them where one
        // does not, which leaves it the equal steps.
        if let Some(probe) = writer.space_escape(&statement.left, flow, true) {
            (probe, SOLID_SAMPLES, work.saturating_mul(SLOPE_WORK))
        } else {
            let probe = writer.space_escape(&statement.left, flow, false)?;
            (probe, SOLID_STEPS + 1, work)
        }
    } else {
        let mut functions = String::new();
        let mut work = 0_u64;
        for (index, side) in sides.iter().enumerate() {
            crate::work::checkpoint();
            functions.push_str(&writer.space_side(index, side)?);
            work = work.saturating_add(steps(side, false));
        }
        let shape = if sides.len() == 2 {
            "side_0(px, py, pz) - side_1(px, py, pz)"
        } else {
            "side_0(px, py, pz)"
        };
        let _ = write!(
            functions,
            "\nfn probe(px: R, py: R, pz: R) -> Probe {{\n    return Probe({shape}, R(-1.0), R(-1.0), vec3<R>(R(0.0)));\n}}\n"
        );
        (functions, SOLID_STEPS + 1, work)
    };
    let mut source = header(precision, analysis.angle);
    source.push_str(&plane_source(precision, writer.hypot, writer.hypot_slope));
    for (name, value) in [
        ("SOLID_STEPS", SOLID_STEPS),
        ("SOLID_SAMPLES", SOLID_SAMPLES),
        ("SOLID_HALVINGS", SOLID_HALVINGS),
        ("SOLID_FACINGS", SOLID_FACINGS),
        ("SOLID_SHADINGS", SOLID_SHADINGS),
    ] {
        let _ = writeln!(source, "const {name}: u32 = {value}u;");
    }
    source.push_str(&functions);
    source.push_str(SOLID);
    let per_ray = samples + SOLID_HALVINGS + SOLID_FACINGS + SOLID_SHADINGS;
    Some(Program {
        source,
        approximate: writer.approximate,
        cost: per_ray.saturating_mul(work.saturating_add(1)),
        curves: None,
        single: true,
        smoothed: escaping.is_some(),
    })
}

fn phase_program(
    analysis: &Analysis,
    statement: &Statement,
    precision: Precision,
) -> Option<Program> {
    let Expr::Flow(flow) = &statement.left else {
        return None;
    };
    if analysis.complex || flow.of.len() != 2 || nodes(&statement.left) > MOST_NODES {
        return None;
    }
    let mut writer = Writer::new(false, precision);
    writer.angle = analysis.angle;
    writer.closed.clear();
    writer.prepare(&statement.left)?;
    writer.body.clear();
    writer.indent = 1;
    writer.line("terms = BUDGET;");
    let ends = writer.flow_ends(flow)?;
    writer.line(&format!("return vec2<R>({}, {});", ends[0], ends[1]));
    let mut source = header(precision, analysis.angle);
    source.push_str(&plane_source(precision, writer.hypot, writer.hypot_slope));
    let _ = write!(
        source,
        "\nfn phase_0(x: R, y: R) -> vec2<R> {{\n{}}}\n\
         \nfn sample(x: R, y: R) -> R {{\n    return phase_0(x, y).x;\n}}\n\
         \nfn colour_at(x: R, y: R) -> vec4<f32> {{\n    return phase_colour(phase_0(x, y));\n}}\n",
        writer.body
    );
    source.push_str(PLANAR_PIXEL);
    Some(Program {
        source,
        approximate: writer.approximate,
        cost: 1 + steps(&statement.left, false),
        curves: None,
        single: true,
        smoothed: false,
    })
}

/// Select the one precision's bit decoder, and include the sparse product
/// machinery only when a complex norm or its generated slope uses it.
fn plane_source(precision: Precision, hypot: bool, slope: bool) -> String {
    let mut source = String::new();
    let mut enabled = true;
    for line in PLANE.lines() {
        match line {
            "// COMPLEX_HYPOT_BEGIN" => enabled = hypot || slope,
            "// COMPLEX_HYPOT_END" | "// DERIVATIVE_RANGE_END" => enabled = true,
            "// DERIVATIVE_RANGE_BEGIN" => enabled = slope,
            "// HYPOT_SINGLE_BEGIN" => enabled = (hypot || slope) && precision == Precision::Single,
            "// HYPOT_DOUBLE_BEGIN" => enabled = (hypot || slope) && precision == Precision::Double,
            "// HYPOT_SINGLE_END" | "// HYPOT_DOUBLE_END" => enabled = hypot || slope,
            _ if enabled => {
                source.push_str(line);
                source.push('\n');
            }
            _ => {}
        }
    }
    source
}

fn nodes(expr: &Expr) -> usize {
    crate::work::grow(|| {
        1 + match expr {
            Expr::Number(_)
            | Expr::Decimal { .. }
            | Expr::Constant(_)
            | Expr::Variable(_)
            | Expr::Index(_)
            | Expr::AngleUnit
            | Expr::Imaginary => 0,
            Expr::Series { term, from, to, .. } => nodes(term) + nodes(from) + nodes(to),
            Expr::Flow(flow) => flow.parts().map(nodes).sum(),
            Expr::Negate(inner) | Expr::Factorial(inner) => nodes(inner),
            Expr::Binary { left, right, .. } => nodes(left) + nodes(right),
            Expr::Call { arguments, .. } => arguments.iter().map(nodes).sum(),
        }
    })
}

/// About how many terms the series in a line may count, at most: a series
/// counting between two numbers its own count of its term, and one whose
/// count moves as many as a point may count.
fn series_cost(expr: &Expr, complex: bool) -> u64 {
    crate::work::grow(|| match expr {
        Expr::Number(_)
        | Expr::Decimal { .. }
        | Expr::Constant(_)
        | Expr::Variable(_)
        | Expr::Index(_)
        | Expr::AngleUnit
        | Expr::Imaginary => 0,
        Expr::Series {
            kind,
            term,
            from,
            to,
            ..
        } => {
            let count = match (constant(from), constant(to), kind) {
                (_, Some(times), Series::Iterate | Series::Escape) => times.max(0.0),
                (Some(first), Some(last), _) => (last - first).floor() + 1.0,
                _ => SAMPLE_TERMS as f64,
            };
            let count = count.clamp(0.0, SAMPLE_TERMS as f64) as u64;
            let loop_work = if complex && *kind == Series::Sum {
                COMPLEX_SUM_WORK
            } else {
                1
            };
            let inner = loop_work.saturating_add(steps(term, complex));
            count
                .saturating_mul(inner)
                .saturating_add(series_cost(from, complex))
                .saturating_add(series_cost(to, complex))
        }
        Expr::Flow(flow) => {
            // Every step works its rate out four times, and is charged as many
            // terms as an eighth of the parts that takes, which is about what
            // one step of an escape costs against one of these.
            let steps = match (flow.motion, constant(&flow.from), constant(&flow.to)) {
                (Motion::Flow, Some(from), Some(to)) => crate::flow::card_steps(to - from),
                (Motion::Flow, _, _) => {
                    crate::flow::card_steps(SAMPLE_TERMS as f64 * crate::flow::CARD_STEP)
                }
                (_, _, Some(times)) => times.clamp(0.0, SAMPLE_TERMS as f64) as u64,
                (_, _, None) => SAMPLE_TERMS,
            };
            let rates: usize = flow.rates.iter().map(nodes).sum();
            let inner = flow
                .rates
                .iter()
                .map(|rate| series_cost(rate, complex))
                .fold(0, u64::saturating_add);
            let step = ((4 * rates / 8) as u64)
                .max(1)
                .saturating_add(inner.saturating_mul(4));
            flow.outer_parts()
                .chain(&flow.of)
                .map(|part| series_cost(part, complex))
                .fold(steps.saturating_mul(step), u64::saturating_add)
        }
        Expr::Negate(inner) | Expr::Factorial(inner) => series_cost(inner, complex),
        Expr::Binary { left, right, .. } => {
            series_cost(left, complex).saturating_add(series_cost(right, complex))
        }
        Expr::Call { arguments, .. } => arguments
            .iter()
            .map(|argument| series_cost(argument, complex))
            .fold(0, u64::saturating_add),
    })
}

fn steps(expr: &Expr, complex: bool) -> u64 {
    series_cost(expr, complex).saturating_add(parts(expr, complex, false) / PARTS_PER_STEP)
}

/// Weighted shader work units for expr (frame-work share, not hardware timing); series terms and
/// flows are counted per-step in series_cost unless into_series includes them once here.
fn parts(expr: &Expr, complex: bool, into_series: bool) -> u64 {
    crate::work::grow(|| {
        crate::work::checkpoint();
        let own: u64 = match expr {
            // At most 170 products, or the gamma function.
            Expr::Factorial(_) => 64,
            Expr::Call { function, .. } => match function {
                Function::Gamma => 32,
                // Exact over the complex numbers, in several limbs of digits.
                Function::Hypot
                | Function::HypotSlope
                | Function::QuotientReal
                | Function::QuotientImag
                    if complex =>
                {
                    64
                }
                Function::Hypot
                | Function::HypotSlope
                | Function::QuotientReal
                | Function::QuotientImag
                | Function::Midpoint => 8,
                _ if complex => 4,
                _ => 2,
            },
            Expr::Binary { op, right, .. } => match op {
                BinaryOp::Power => match whole_power(right) {
                    Some(power) => 2 + u64::from(32 - power.unsigned_abs().leading_zeros()),
                    None if complex => 16,
                    None => 4,
                },
                BinaryOp::Divide if complex => 8,
                BinaryOp::Multiply if complex => 2,
                _ => 1,
            },
            _ => 1,
        };
        let inner = |part: &Expr| parts(part, complex, into_series);
        let below = match expr {
            Expr::Number(_)
            | Expr::Decimal { .. }
            | Expr::Constant(_)
            | Expr::Variable(_)
            | Expr::Index(_)
            | Expr::AngleUnit
            | Expr::Imaginary => 0,
            Expr::Series { term, from, to, .. } => {
                let term = if into_series { inner(term) } else { 0 };
                term.saturating_add(inner(from)).saturating_add(inner(to))
            }
            Expr::Flow(flow) if into_series => flow.parts().map(inner).fold(0, u64::saturating_add),
            Expr::Flow(flow) => flow
                .outer_parts()
                .chain(&flow.of)
                .map(inner)
                .fold(0, u64::saturating_add),
            Expr::Negate(part) | Expr::Factorial(part) => inner(part),
            Expr::Binary { left, right, .. } => inner(left).saturating_add(inner(right)),
            Expr::Call { arguments, .. } => {
                arguments.iter().map(inner).fold(0, u64::saturating_add)
            }
        };
        own.saturating_add(below)
    })
}

const NO_SLOPE: &str = "vec3<R>(R(0.0))";

fn reads_any(expr: &Expr, moving: &[(usize, String)]) -> bool {
    crate::work::grow(|| match expr {
        Expr::Index(slot) => moving.iter().any(|(held, _)| held == slot),
        Expr::Number(_)
        | Expr::Decimal { .. }
        | Expr::Constant(_)
        | Expr::Variable(_)
        | Expr::AngleUnit
        | Expr::Imaginary => false,
        Expr::Series { term, from, to, .. } => [term, from, to]
            .into_iter()
            .any(|part| reads_any(part, moving)),
        Expr::Flow(flow) => flow.parts().any(|part| reads_any(part, moving)),
        Expr::Negate(inner) | Expr::Factorial(inner) => reads_any(inner, moving),
        Expr::Binary { left, right, .. } => reads_any(left, moving) || reads_any(right, moving),
        Expr::Call { arguments, .. } => arguments.iter().any(|part| reads_any(part, moving)),
    })
}

fn constant(expr: &Expr) -> Option<f64> {
    crate::work::grow(|| match expr {
        Expr::Number(value) | Expr::Decimal { value, .. } => Some(*value),
        Expr::Constant(constant) => Some(constant.value()),
        Expr::Negate(inner) => constant(inner).map(|value| -value),
        _ => None,
    })
}

fn whole_power(expr: &Expr) -> Option<i32> {
    let value = constant(expr)?;
    (value.fract() == 0.0 && value.abs() <= MULTIPLIED_OUT).then_some(value as i32)
}

/// Whether a series' term needs nothing from the plane or from any series
/// around it, which the processor counts once into a table rather than at
/// every point.
fn on_its_own(term: &Expr, slot: usize) -> bool {
    term.variables().is_empty()
        && term
            .outermost_index()
            .is_none_or(|outermost| outermost >= slot)
}

fn header(precision: Precision, angle: Angle) -> String {
    use std::f64::consts;
    let (kind, largest, smallest, gamma_overflow) = match precision {
        Precision::Single => (
            "f32",
            f64::from(f32::MAX),
            f64::from(f32::MIN_POSITIVE),
            36.0,
        ),
        Precision::Double => ("f64", f64::MAX, f64::MIN_POSITIVE, 172.0),
    };
    let (into, out_of) = match angle {
        Angle::Radians => (1.0, 1.0),
        Angle::Degrees => (1.0_f64.to_radians(), 1.0_f64.to_degrees()),
    };
    let mut header = format!(
        "// One typed line's picture, written out by the calculator.\n\
         alias R = {kind};\n"
    );
    for (name, value) in [
        ("LARGEST", largest),
        ("SMALLEST_NORMAL", smallest),
        ("REAL_GAMMA_OVERFLOW_START", gamma_overflow),
        ("PI_R", consts::PI),
        ("TAU_R", consts::TAU),
        ("SQRT_TAU", consts::TAU.sqrt()),
        ("LN_2", consts::LN_2),
        ("LOG2_E", consts::LOG2_E),
        ("LOG10_E", consts::LOG10_E),
        ("LOG10_2", consts::LOG10_2),
        ("COUNTABLE", 9_007_199_254_740_992.0),
        (
            "ROUNDING_IN_THE_PLANE",
            crate::analysis::ROUNDING_IN_THE_PLANE,
        ),
        ("ESCAPED", crate::eval::ESCAPED),
        ("ESCAPE_PERIOD", ESCAPE_PERIOD),
        ("BUDGET", SAMPLE_TERMS as f64),
        ("CARD_STEP", crate::flow::CARD_STEP),
        ("MOST_FLOW_STEPS", crate::flow::MOST_STEPS as f64),
        ("ANGLE_IN", into),
        ("ANGLE_OUT", out_of),
    ] {
        let _ = writeln!(header, "const {name}: R = {};", literal(value));
    }
    for (name, colour) in [
        ("PLOT_BACKGROUND", theme::role_plot_background()),
        ("FIELD_COLD", theme::FIELD_COLD),
        ("CURVE_COLOUR", theme::CURVE),
        ("FIELD_WARM", theme::FIELD_WARM),
    ] {
        let _ = writeln!(header, "const {name}: vec3<f32> = {};", channels(colour));
    }
    header.push_str("\n// `plot::ESCAPE_PALETTE`, one stretch after another.\n");
    header.push_str("fn escape_palette(turn: f32) -> vec4<f32> {\n");
    let stretches = ESCAPE_PALETTE.windows(2).enumerate();
    let last = ESCAPE_PALETTE.len() - 2;
    for (index, pair) in stretches {
        crate::work::checkpoint();
        let [(low_at, low), (high_at, high)] = [pair[0], pair[1]];
        let band = format!(
            "escape_band(turn, {}, {}, {}, {})",
            literal(low_at),
            literal(high_at),
            vector(low),
            vector(high)
        );
        if index == last {
            let _ = writeln!(header, "    return {band};");
        } else {
            let _ = writeln!(
                header,
                "    if (turn <= {}) {{\n        return {band};\n    }}",
                literal(high_at)
            );
        }
    }
    header.push_str("}\n\n");
    header
}

/// Debug always emits a decimal point or exponent, which WGSL float literals require.
fn literal(value: f64) -> String {
    format!("{value:?}")
}

fn channels(colour: u32) -> String {
    let [blue, green, red, _] = colour.to_le_bytes();
    format!("vec3<f32>({red}.0, {green}.0, {blue}.0)")
}

fn vector([red, green, blue]: [f64; 3]) -> String {
    format!(
        "vec3<f32>({}, {}, {})",
        literal(red),
        literal(green),
        literal(blue)
    )
}

struct Writer {
    complex: bool,
    precision: Precision,
    approximate: bool,
    hypot: bool,
    hypot_slope: bool,
    angle: Angle,
    /// Addresses identify borrowed Expr nodes; valid only while this side's tree is alive.
    closed: HashSet<usize>,
    folding: bool,
    body: String,
    indent: usize,
    next: usize,
    /// The counting name of every series around the part being written, by
    /// its slot.
    slots: Vec<(usize, String)>,
}

impl Writer {
    fn new(complex: bool, precision: Precision) -> Self {
        Self {
            complex,
            precision,
            approximate: false,
            hypot: false,
            hypot_slope: false,
            angle: Angle::Radians,
            closed: HashSet::new(),
            folding: true,
            body: String::new(),
            indent: 1,
            next: 0,
            slots: Vec::new(),
        }
    }

    fn side(&mut self, index: usize, expr: &Expr) -> Option<String> {
        self.closed.clear();
        self.prepare(expr)?;
        self.body.clear();
        self.indent = 1;
        self.line("terms = BUDGET;");
        let value = self.value(expr)?;
        self.line(&format!("return {value};"));
        let kind = self.kind();
        Some(format!(
            "\nfn side_{index}(x: R, y: R) -> {kind} {{\n{}}}\n",
            self.body
        ))
    }

    /// One side of a shape in space as `fn side_<index>(px, py, pz)`: the
    /// line reads `x`, `y` and `z` as the counting slots one to three.
    fn space_side(&mut self, index: usize, expr: &Expr) -> Option<String> {
        self.closed.clear();
        self.prepare(expr)?;
        self.body.clear();
        self.indent = 1;
        self.line("terms = BUDGET;");
        let around = self.slots.len();
        for (slot, name) in [(1, "px"), (2, "py"), (3, "pz")] {
            self.slots.push((slot, name.to_owned()));
        }
        let value = self.value(expr);
        self.slots.truncate(around);
        let value = value?;
        self.line(&format!("return {value};"));
        Some(format!(
            "\nfn side_{index}(px: R, py: R, pz: R) -> R {{\n{}}}\n",
            self.body
        ))
    }

    const fn kind(&self) -> &'static str {
        if self.complex {
            "C"
        } else {
            "R"
        }
    }

    fn line(&mut self, text: &str) {
        for _ in 0..self.indent {
            crate::work::checkpoint();
            self.body.push_str("    ");
        }
        self.body.push_str(text);
        self.body.push('\n');
    }

    fn fresh(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}{}", self.next)
    }

    fn bind(&mut self, value: String) -> String {
        let name = self.fresh("t");
        self.line(&format!("let {name} = {value};"));
        name
    }

    /// In Single precision, reject finite nonzero literals outside f32's normal range so CPU keeps
    /// them.
    fn number(&self, value: f64) -> Option<String> {
        if self.single()
            && value.is_finite()
            && value != 0.0
            && !(f64::from(f32::MIN_POSITIVE)..=f64::from(f32::MAX)).contains(&value.abs())
        {
            return None;
        }
        let real = if value.is_nan() {
            "nan_r()".to_owned()
        } else if value.is_infinite() {
            if value > 0.0 {
                "infinity()".to_owned()
            } else {
                "(-infinity())".to_owned()
            }
        } else {
            format!("R({})", literal(value))
        };
        Some(if self.complex {
            format!("c_real({real})")
        } else {
            real
        })
    }

    const fn single(&self) -> bool {
        matches!(self.precision, Precision::Single)
    }

    fn nan(&self) -> &'static str {
        if self.complex {
            "c_nan()"
        } else {
            "nan_r()"
        }
    }

    /// Check original literals before folding and mark closed arithmetic in
    /// one bottom-up traversal. Calls outside this whitelist retain their
    /// ordinary emission, including all series charges and precision flags.
    fn prepare(&mut self, expr: &Expr) -> Option<bool> {
        crate::work::grow(|| {
            let closed = match expr {
                Expr::Number(value) | Expr::Decimal { value, .. } => {
                    self.number(*value)?;
                    true
                }
                Expr::Constant(constant) => {
                    self.number(constant.value())?;
                    true
                }
                Expr::Imaginary | Expr::AngleUnit => true,
                Expr::Variable(_) | Expr::Index(_) => false,
                Expr::Flow(flow) => {
                    for part in flow.parts() {
                        self.prepare(part)?;
                    }
                    false
                }
                Expr::Negate(inner) => self.prepare(inner)?,
                Expr::Factorial(inner) => {
                    self.prepare(inner)?;
                    false
                }
                Expr::Binary { op, left, right } => {
                    let left_closed = self.prepare(left)?;
                    let right_closed = self.prepare(right)?;
                    let pure = matches!(
                        op,
                        BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply | BinaryOp::Divide
                    ) || (*op == BinaryOp::Power && whole_power(right).is_some());
                    pure && left_closed && right_closed
                }
                Expr::Call {
                    function,
                    arguments,
                } => {
                    let mut all_closed = true;
                    for argument in arguments.iter().take(8) {
                        all_closed &= self.prepare(argument)?;
                    }
                    let pure = arguments.len() == 1
                        && matches!(
                            function,
                            Function::Sqrt
                                | Function::Atan
                                | Function::Re
                                | Function::Im
                                | Function::Conj
                        );
                    if pure && all_closed && *function == Function::Atan {
                        self.approximate = true;
                    }
                    pure && all_closed
                }
                Expr::Series { term, from, to, .. } => {
                    self.prepare(term)?;
                    self.prepare(from)?;
                    self.prepare(to)?;
                    false
                }
            };
            if closed {
                self.closed.insert(std::ptr::from_ref(expr).addr());
            }
            Some(closed)
        })
    }

    /// If an island evaluates subnormal/nonfinite, keep the whole original subtree rather than
    /// folding descendants.
    fn island(&self, expr: &Expr) -> Option<String> {
        let normal = |value: f64| {
            value == 0.0
                || match self.precision {
                    Precision::Single => {
                        value.is_finite()
                            && (f64::from(f32::MIN_POSITIVE)..=f64::from(f32::MAX))
                                .contains(&value.abs())
                    }
                    Precision::Double => value.is_normal(),
                }
        };
        if self.complex {
            let value = crate::complex::evaluate(
                expr,
                crate::eval::Point::ORIGIN,
                self.angle,
                SAMPLE_TERMS,
            );
            (normal(value.re) && normal(value.im))
                .then(|| format!("c_new(R({}), R({}))", literal(value.re), literal(value.im)))
        } else {
            let value = crate::eval::evaluate(expr, crate::eval::Point::ORIGIN, self.angle);
            normal(value).then(|| format!("R({})", literal(value)))
        }
    }

    fn value(&mut self, expr: &Expr) -> Option<String> {
        if self.folding
            && self.closed.contains(&std::ptr::from_ref(expr).addr())
            && !matches!(
                expr,
                Expr::Number(_)
                    | Expr::Decimal { .. }
                    | Expr::Constant(_)
                    | Expr::Imaginary
                    | Expr::AngleUnit
            )
        {
            if let Some(value) = self.island(expr) {
                return Some(value);
            }
            self.folding = false;
            let value = self.raw_value(expr);
            self.folding = true;
            return value;
        }
        self.raw_value(expr)
    }

    fn raw_value(&mut self, expr: &Expr) -> Option<String> {
        crate::work::grow(|| {
            let complex = self.complex;
            if complex {
                if let Some((re, im)) = crate::expr::exact_complex_identity(expr) {
                    // Keep conservative zoom admission even for exact_complex_identity.
                    self.approximate = true;
                    return Some(format!("C(R({}), R({}))", literal(re), literal(im)));
                }
            }
            Some(match expr {
                Expr::Number(value) | Expr::Decimal { value, .. } => self.number(*value)?,
                Expr::Constant(constant) => self.number(constant.value())?,
                Expr::Variable(var) => {
                    let name = match var {
                        Var::X => "x",
                        Var::Y => "y",
                    };
                    if complex {
                        format!("c_real({name})")
                    } else {
                        name.to_owned()
                    }
                }
                Expr::Index(slot) => self
                    .slots
                    .iter()
                    .rev()
                    .find(|(held, _)| held == slot)
                    .map_or_else(|| self.nan().to_owned(), |(_, name)| name.clone()),
                Expr::AngleUnit => {
                    if complex {
                        "c_real(ANGLE_IN)".to_owned()
                    } else {
                        "ANGLE_IN".to_owned()
                    }
                }
                Expr::Imaginary => {
                    if complex {
                        "C(R(0.0), R(1.0))".to_owned()
                    } else {
                        "nan_r()".to_owned()
                    }
                }
                Expr::Negate(inner) => {
                    let value = self.value(inner)?;
                    if complex {
                        self.bind(format!("c_neg({value})"))
                    } else {
                        self.bind(format!("-({value})"))
                    }
                }
                Expr::Factorial(inner) => {
                    let value = self.value(inner)?;
                    self.approximate = true;
                    if complex {
                        self.bind(format!("cf_factorial({value})"))
                    } else {
                        self.bind(format!("r_factorial({value})"))
                    }
                }
                Expr::Binary { op, left, right } => self.binary(*op, left, right)?,
                Expr::Flow(flow) => self.flow_ends(flow)?.swap_remove(0),
                Expr::Call {
                    function,
                    arguments,
                } => self.call(*function, arguments)?,
                Expr::Series {
                    kind,
                    slot,
                    term,
                    from,
                    to,
                } => self.series(*kind, *slot, term, from, to)?,
            })
        })
    }

    fn binary(&mut self, op: BinaryOp, left: &Expr, right: &Expr) -> Option<String> {
        crate::work::grow(|| {
            let a = self.value(left)?;
            let b = self.value(right)?;
            Some(self.binary_of(op, &a, &b, right))
        })
    }

    /// `op` of the values `a` and `b`, held in a name of its own; `right` is
    /// what `b` was written as, for a whole power multiplied out.
    fn binary_of(&mut self, op: BinaryOp, a: &str, b: &str, right: &Expr) -> String {
        let written = match (op, self.complex) {
            (BinaryOp::Add, false) => format!("{a} + {b}"),
            (BinaryOp::Subtract, false) => format!("{a} - {b}"),
            (BinaryOp::Multiply, false) => format!("{a} * {b}"),
            (BinaryOp::Divide, false) => format!("{a} / {b}"),
            (BinaryOp::Remainder, false) => format!("r_rem({a}, {b})"),
            (BinaryOp::Add, true) => format!("c_add({a}, {b})"),
            (BinaryOp::Subtract, true) => format!("c_sub({a}, {b})"),
            (BinaryOp::Multiply, true) => format!("c_mul({a}, {b})"),
            (BinaryOp::Divide, true) => format!("c_div({a}, {b})"),
            (BinaryOp::Remainder, true) => format!("cf_rem({a}, {b})"),
            (BinaryOp::OddRootPower { odd_numerator }, complex) => {
                self.approximate = true;
                let name = if complex {
                    "c_odd_root_power"
                } else {
                    "r_odd_root_power"
                };
                format!("{name}({a}, {b}, {odd_numerator})")
            }
            (BinaryOp::Power, complex) => match whole_power(right) {
                Some(power) if complex => format!("c_powi({a}, {power}i)"),
                Some(power) => format!("r_powi({a}, {power}i)"),
                None => {
                    self.approximate = true;
                    if complex {
                        format!("c_power({a}, {b})")
                    } else {
                        format!("r_power({a}, {b})")
                    }
                }
            },
        };
        self.bind(written)
    }

    fn call(&mut self, function: Function, arguments: &[Expr]) -> Option<String> {
        crate::work::grow(|| {
            // The processor works out at most eight of a call's values.
            let mut values = Vec::with_capacity(arguments.len().min(8));
            for argument in arguments.iter().take(8) {
                crate::work::checkpoint();
                values.push(self.value(argument)?);
            }
            self.call_of(function, &values)
        })
    }

    fn call_of(&mut self, function: Function, values: &[String]) -> Option<String> {
        let nan = self.nan().to_owned();
        let first = values.first().cloned().unwrap_or_else(|| nan.clone());
        let second = values.get(1).cloned().unwrap_or(nan);
        let complex = self.complex;
        let (name, approximate) = match function {
            Function::Sin => ("sin", true),
            Function::Cos => ("cos", true),
            Function::Tan => ("tan", true),
            Function::Asin => ("asin", true),
            Function::Acos => ("acos", true),
            Function::Atan => ("atan", true),
            Function::Sinh => ("sinh", true),
            Function::Cosh => ("cosh", true),
            Function::Tanh => ("tanh", true),
            Function::Exp => ("exp", true),
            Function::Ln => ("ln", true),
            Function::Log2 => ("log2", true),
            Function::Cbrt => ("cbrt", true),
            Function::Gamma => ("gamma", true),
            Function::Sqrt => ("sqrt", false),
            Function::Abs => ("abs", false),
            Function::Re => ("re", false),
            Function::Im => ("im", false),
            Function::Conj => ("conj", false),
            Function::Sign => ("sign", false),
            Function::Floor => ("floor", false),
            Function::Ceil => ("ceil", false),
            Function::Round => ("round", false),
            // The direction of a complex value is an arctangent; on the real
            // line it is nought or half a turn.
            Function::Arg => ("arg", complex),
            Function::Log if values.len() >= 2 => {
                self.approximate = true;
                let prefix = if complex { "cf" } else { "r" };
                return Some(self.bind(format!("{prefix}_log({first}, {second})")));
            }
            Function::Log => ("log10", true),
            Function::Atan2 => {
                self.approximate = true;
                let prefix = if complex { "cf" } else { "r" };
                return Some(self.bind(format!("{prefix}_atan2({first}, {second})")));
            }
            Function::Modulo => {
                let prefix = if complex { "cf" } else { "r" };
                return Some(self.bind(format!("{prefix}_modulo({first}, {second})")));
            }
            Function::Hypot => {
                self.hypot |= complex;
                let prefix = if complex { "cf" } else { "r" };
                return Some(self.bind(format!("{prefix}_hypot({first}, {second})")));
            }
            Function::Midpoint => {
                let prefix = if complex { "cf" } else { "r" };
                return Some(self.bind(format!("{prefix}_midpoint({first}, {second})")));
            }
            Function::HypotSlope | Function::QuotientReal | Function::QuotientImag => {
                let name = match function {
                    Function::HypotSlope => {
                        self.hypot_slope = true;
                        "hypot_slope"
                    }
                    Function::QuotientReal => "quotient_real",
                    Function::QuotientImag => "quotient_imag",
                    _ => unreachable!(),
                };
                let prefix = if complex { "cf" } else { "r" };
                let third = values.get(2)?;
                let fourth = values.get(3)?;
                return Some(self.bind(format!(
                    "{prefix}_{name}({first}, {second}, {third}, {fourth})"
                )));
            }
            Function::Min | Function::Max => {
                return Some(self.extreme(function == Function::Min, values));
            }
            Function::Zeta
            | Function::BesselJ
            | Function::IsPrime
            | Function::PrimePi
            | Function::Mobius
            | Function::Gcd
            | Function::Lcm => return None,
        };
        self.approximate |= approximate;
        let written = if complex {
            format!("cf_{name}({first})")
        } else {
            match function {
                Function::Re | Function::Conj => first,
                _ => format!("r_{name}({first})"),
            }
        };
        Some(self.bind(written))
    }

    /// `min` or `max` of the values: folded from an infinity, as the real
    /// line folds them, and no answer off it.
    fn extreme(&mut self, least: bool, values: &[String]) -> String {
        let (fold, start) = if least {
            ("r_min", "infinity()")
        } else {
            ("r_max", "(-infinity())")
        };
        if self.complex {
            let mut folded = start.to_owned();
            let mut real = Vec::new();
            for value in values {
                crate::work::checkpoint();
                folded = format!("{fold}({folded}, {value}.x)");
                real.push(format!("c_is_real({value})"));
            }
            let all_real = if real.is_empty() {
                "true".to_owned()
            } else {
                real.join(" && ")
            };
            self.bind(format!("select(c_nan(), c_real({folded}), {all_real})"))
        } else {
            let mut folded = start.to_owned();
            for value in values {
                crate::work::checkpoint();
                folded = format!("{fold}({folded}, {value})");
            }
            self.bind(folded)
        }
    }

    /// Emits fixed-step RK4 flow (CARD_STEP) with t and state slots across 4 stages; returns None
    /// if complex or given nothing to integrate.
    fn flow_ends(&mut self, flow: &Flow) -> Option<Vec<String>> {
        crate::work::grow(|| {
            if self.complex {
                return None;
            }
            if flow.motion != Motion::Flow {
                return self.stepped_ends(flow);
            }
            let from = self.value(&flow.from)?;
            let from = self.bind(from);
            let to = self.value(&flow.to)?;
            let to = self.bind(format!("{from} + ({to} - {from}) * along()"));
            let mut state = Vec::with_capacity(flow.start.len());
            for start in &flow.start {
                let start = self.value(start)?;
                let name = self.fresh("s");
                self.line(&format!("var {name}: R = {start};"));
                state.push(name);
            }
            let ends: Vec<String> = flow.of.iter().map(|_| self.fresh("e")).collect();
            for end in &ends {
                self.line(&format!("var {end}: R = nan_r();"));
            }
            let steps = self.fresh("steps");
            self.line(&format!("let {steps} = flow_steps({to} - {from});"));
            self.line(&format!("if (!is_nan({steps})) {{"));
            self.indent += 1;
            let length = self.fresh("h");
            self.line(&format!(
                "let {length} = select(R(0.0), ({to} - {from}) / {steps}, R(0.0) < {steps});"
            ));
            let time = self.fresh("time");
            self.line(&format!("var {time}: R = {from};"));
            let step = self.fresh("step");
            self.line(&format!(
                "for (var {step} = 0u; {step} < u32({steps}); {step} = {step} + 1u) {{"
            ));
            self.indent += 1;
            let around = self.slots.len();
            let mut stages: Vec<Vec<String>> = Vec::with_capacity(4);
            for (stage, share) in [(0, "0.0"), (1, "0.5"), (2, "0.5"), (3, "1.0")] {
                let (at, trial) = if stage == 0 {
                    (time.clone(), state.clone())
                } else {
                    let at = self.bind(format!("{time} + {length} * R({share})"));
                    let mut trial = Vec::with_capacity(state.len());
                    for (now, rate) in state.iter().zip(&stages[stage - 1]) {
                        trial.push(self.bind(format!("{now} + {length} * R({share}) * {rate}")));
                    }
                    (at, trial)
                };
                self.slots.push((flow.slot, at));
                for (index, name) in trial.into_iter().enumerate() {
                    self.slots.push((flow.slot + 1 + index, name));
                }
                let mut rates = Vec::with_capacity(flow.rates.len());
                for rate in &flow.rates {
                    let Some(value) = self.value(rate) else {
                        self.slots.truncate(around);
                        return None;
                    };
                    rates.push(self.bind(value));
                }
                self.slots.truncate(around);
                stages.push(rates);
            }
            for (index, now) in state.iter().enumerate() {
                let [k1, k2, k3, k4]: [&str; 4] =
                    std::array::from_fn(|stage| stages[stage][index].as_str());
                self.line(&format!(
                    "{now} = {now} + {length} / R(6.0) * ({k1} + R(2.0) * {k2} + R(2.0) * {k3} + {k4});"
                ));
            }
            self.line(&format!("{time} = {from} + {length} * R({step} + 1u);"));
            self.indent -= 1;
            self.line("}");
            self.slots.push((flow.slot, to));
            for (index, name) in state.iter().enumerate() {
                self.slots.push((flow.slot + 1 + index, name.clone()));
            }
            for (end, of) in ends.iter().zip(&flow.of) {
                let Some(value) = self.value(of) else {
                    self.slots.truncate(around);
                    return None;
                };
                self.line(&format!("{end} = {value};"));
            }
            self.slots.truncate(around);
            self.indent -= 1;
            self.line("}");
            Some(ends)
        })
    }

    /// Emits simultaneous-update iteration (matching eval), charging each step as a term and
    /// returning end values or smooth escape count.
    fn stepped_ends(&mut self, flow: &Flow) -> Option<Vec<String>> {
        crate::work::grow(|| {
            let escape = flow.motion == Motion::Escape;
            let times = self.value(&flow.to)?;
            let count = self.fresh("count");
            self.line(&format!("let {count} = times_iterated({times});"));
            let mut state = Vec::with_capacity(flow.start.len());
            for start in &flow.start {
                let start = self.value(start)?;
                let name = self.fresh("s");
                self.line(&format!("var {name}: R = {start};"));
                state.push(name);
            }
            let answers = if escape { 1 } else { flow.of.len() };
            let ends: Vec<String> = (0..answers).map(|_| self.fresh("e")).collect();
            for end in &ends {
                self.line(&format!("var {end}: R = nan_r();"));
            }
            self.line(&format!("if (!is_nan({count}) && charge({count})) {{"));
            self.indent += 1;
            let steps = self.fresh("steps");
            self.line(&format!("let {steps} = u32({count});"));
            let step = self.fresh("step");
            self.line(&format!(
                "for (var {step} = 0u; {step} <= {steps}; {step} = {step} + 1u) {{"
            ));
            self.indent += 1;
            if escape {
                let size = self.fresh("size");
                let squares: Vec<String> = state
                    .iter()
                    .map(|name| format!("{name} * {name}"))
                    .collect();
                self.line(&format!("let {size} = sqrt({});", squares.join(" + ")));
                let pad = "    ".repeat(self.indent);
                self.line(&format!(
                    "if (ESCAPED < {size}) {{\n{pad}    {} = smooth_escape({step}, {size});\n{pad}    break;\n{pad}}}",
                    ends[0]
                ));
                self.line(&format!("if (is_nan({size})) {{\n{pad}    break;\n{pad}}}"));
            }
            let pad = "    ".repeat(self.indent);
            self.line(&format!(
                "if ({step} == {steps}) {{\n{pad}    break;\n{pad}}}"
            ));
            let around = self.slots.len();
            let at = self.bind(format!("R({step})"));
            self.slots.push((flow.slot, at));
            for (index, name) in state.iter().enumerate() {
                self.slots.push((flow.slot + 1 + index, name.clone()));
            }
            let mut next = Vec::with_capacity(flow.rates.len());
            for rate in &flow.rates {
                let Some(value) = self.value(rate) else {
                    self.slots.truncate(around);
                    return None;
                };
                next.push(self.bind(value));
            }
            self.slots.truncate(around);
            for (name, value) in state.iter().zip(&next) {
                self.line(&format!("{name} = {value};"));
            }
            self.indent -= 1;
            self.line("}");
            if !escape {
                let at = self.bind(format!("R({steps})"));
                self.slots.push((flow.slot, at));
                for (index, name) in state.iter().enumerate() {
                    self.slots.push((flow.slot + 1 + index, name.clone()));
                }
                for (end, of) in ends.iter().zip(&flow.of) {
                    let Some(value) = self.value(of) else {
                        self.slots.truncate(around);
                        return None;
                    };
                    self.line(&format!("{end} = {value};"));
                }
                self.slots.truncate(around);
            }
            self.indent -= 1;
            self.line("}");
            Some(ends)
        })
    }

    /// Emits fn probe(px, py, pz) for space escapes with optional forward-mode slopes, delegating
    /// to solid.wgsl's escape_probe for surface distance and colour.
    fn space_escape(&mut self, whole: &Expr, flow: &Flow, slopes: bool) -> Option<String> {
        self.closed.clear();
        self.prepare(whole)?;
        self.body.clear();
        self.indent = 1;
        self.line("terms = BUDGET;");
        let around = self.slots.len();
        for (slot, name) in [(1, "px"), (2, "py"), (3, "pz")] {
            self.slots.push((slot, name.to_owned()));
        }
        let mut moving: Vec<(usize, String)> = Vec::new();
        if slopes {
            for (slot, unit) in [(1, "UNIT_X"), (2, "UNIT_Y"), (3, "UNIT_Z")] {
                moving.push((slot, unit.to_owned()));
            }
        }
        let written = self.escape_steps(flow, &mut moving, slopes);
        self.slots.truncate(around);
        let ends = written?;
        self.line(&format!("return {ends};"));
        Some(format!(
            "\nfn probe(px: R, py: R, pz: R) -> Probe {{\n{}}}\n",
            self.body
        ))
    }

    fn escape_steps(
        &mut self,
        flow: &Flow,
        moving: &mut Vec<(usize, String)>,
        slopes: bool,
    ) -> Option<String> {
        let times = self.value(&flow.to)?;
        let times = self.bind(times);
        let count = self.fresh("count");
        self.line(&format!("let {count} = times_iterated({times});"));
        let mut state = Vec::with_capacity(flow.start.len());
        let mut turns = Vec::with_capacity(flow.start.len());
        for start in &flow.start {
            let (value, slope) = self.dual(start, moving, slopes)?;
            let name = self.fresh("s");
            self.line(&format!("var {name}: R = {value};"));
            state.push(name);
            let turn = self.fresh("ds");
            let slope = slope.unwrap_or_else(|| NO_SLOPE.to_owned());
            self.line(&format!("var {turn}: vec3<R> = {slope};"));
            turns.push(turn);
        }
        let escaped = self.fresh("escaped");
        let taken = self.fresh("taken");
        let size_end = self.fresh("size");
        let size_before = self.fresh("before");
        let trap = self.fresh("trap");
        let shrunk = self.fresh("shrunk");
        self.line(&format!("var {escaped} = false;"));
        self.line(&format!("var {taken} = 0u;"));
        self.line(&format!("var {size_end}: R = R(0.0);"));
        self.line(&format!("var {size_before}: R = R(0.0);"));
        self.line(&format!("var {trap}: R = infinity();"));
        self.line(&format!("var {shrunk}: R = R(0.0);"));
        self.line(&format!("if (!is_nan({count}) && charge({count})) {{"));
        self.indent += 1;
        let steps = self.fresh("steps");
        self.line(&format!("let {steps} = u32({count});"));
        let step = self.fresh("step");
        self.line(&format!(
            "for (var {step} = 0u; {step} <= {steps}; {step} = {step} + 1u) {{"
        ));
        self.indent += 1;
        let size = self.fresh("size");
        let squares: Vec<String> = state
            .iter()
            .map(|name| format!("{name} * {name}"))
            .collect();
        self.line(&format!("let {size} = sqrt({});", squares.join(" + ")));
        let pad = "    ".repeat(self.indent);
        self.line(&format!(
            "if (ESCAPED < {size}) {{\n{pad}    {escaped} = true;\n{pad}    {taken} = {step};\n{pad}    {size_end} = {size};\n{pad}    break;\n{pad}}}"
        ));
        self.line(&format!("if (is_nan({size})) {{\n{pad}    break;\n{pad}}}"));
        self.line(&format!(
            "if ({step} == {steps}) {{\n{pad}    break;\n{pad}}}"
        ));
        self.line(&format!("{size_before} = {size};"));
        self.line(&format!("{trap} = min({trap}, {size});"));
        let around = self.slots.len();
        let moved = moving.len();
        let at = self.bind(format!("R({step})"));
        self.slots.push((flow.slot, at));
        for (index, (name, turn)) in state.iter().zip(&turns).enumerate() {
            self.slots.push((flow.slot + 1 + index, name.clone()));
            if slopes {
                moving.push((flow.slot + 1 + index, turn.clone()));
            }
        }
        let mut next = Vec::with_capacity(flow.rates.len());
        for rate in &flow.rates {
            let Some((value, slope)) = self.dual(rate, moving, slopes) else {
                self.slots.truncate(around);
                moving.truncate(moved);
                return None;
            };
            next.push((self.bind(value), slope));
        }
        self.slots.truncate(around);
        moving.truncate(moved);
        for ((name, turn), (value, slope)) in state.iter().zip(&turns).zip(&next) {
            self.line(&format!("{name} = {value};"));
            let slope = slope.clone().unwrap_or_else(|| NO_SLOPE.to_owned());
            self.line(&format!("{turn} = {slope};"));
        }
        if slopes && !turns.is_empty() {
            // Rescale slopes each step and track log-scale to prevent f32 overflow.
            let largest = turns
                .iter()
                .map(|turn| format!("largest_part({turn})"))
                .reduce(|folded, part| format!("max({folded}, {part})"))
                .unwrap_or_default();
            let mut shrink = format!("if (SLOPE_LIMIT < {largest}) {{\n");
            for turn in &turns {
                let _ = writeln!(shrink, "{pad}    {turn} = {turn} / SLOPE_LIMIT;");
            }
            let _ = write!(
                shrink,
                "{pad}    {shrunk} = {shrunk} + LN_SLOPE_LIMIT;\n{pad}}}"
            );
            self.line(&shrink);
        }
        self.indent -= 1;
        self.line("}");
        self.indent -= 1;
        self.line("}");
        let rise: Vec<String> = state
            .iter()
            .zip(&turns)
            .map(|(name, turn)| format!("{turn} * ({name} / {size_end})"))
            .collect();
        let rise = if rise.is_empty() {
            NO_SLOPE.to_owned()
        } else {
            rise.join(" + ")
        };
        Some(format!(
            "escape_probe({escaped}, {taken}, {size_end}, {size_before}, {rise}, {shrunk}, {trap}, {times}, {slopes})"
        ))
    }

    /// Computes expr's value and forward-mode 3D spatial gradient (matching crate::derive) via
    /// moving slot slopes; skips constant subtrees and returns None on series or nested flows.
    fn dual(
        &mut self,
        expr: &Expr,
        moving: &[(usize, String)],
        slopes: bool,
    ) -> Option<(String, Option<String>)> {
        crate::work::grow(|| {
            if !slopes || !reads_any(expr, moving) {
                return Some((self.value(expr)?, None));
            }
            match expr {
                Expr::Index(slot) => {
                    let value = self.value(expr)?;
                    let slope = moving
                        .iter()
                        .rev()
                        .find(|(held, _)| held == slot)
                        .map(|(_, name)| name.clone());
                    Some((value, slope))
                }
                Expr::Negate(inner) => {
                    let (value, slope) = self.dual(inner, moving, slopes)?;
                    let value = self.bind(format!("-({value})"));
                    let slope = slope.map(|slope| self.bind_slope(format!("-({slope})")));
                    Some((value, slope))
                }
                Expr::Binary { op, left, right } => {
                    let (a, da) = self.dual(left, moving, slopes)?;
                    let (b, db) = self.dual(right, moving, slopes)?;
                    let value = self.binary_of(*op, &a, &b, right);
                    let slope = match op {
                        BinaryOp::Add => self.slope_sum(da, db),
                        BinaryOp::Subtract => {
                            let db = self.scaled(db, "R(-1.0)");
                            self.slope_sum(da, db)
                        }
                        BinaryOp::Multiply => {
                            let da = self.scaled(da, &b);
                            let db = self.scaled(db, &a);
                            self.slope_sum(da, db)
                        }
                        BinaryOp::Divide => {
                            let db = self.scaled(db, &format!("-({value})"));
                            let rise = self.slope_sum(da, db);
                            self.scaled(rise, &format!("(R(1.0) / {b})"))
                        }
                        BinaryOp::Power => match whole_power(right) {
                            Some(0) => None,
                            Some(power) => self.scaled(
                                da,
                                &format!(
                                    "(R({}) * r_powi({a}, {}i))",
                                    literal(f64::from(power)),
                                    power - 1
                                ),
                            ),
                            None => {
                                let da = self.scaled(da, &format!("({b} * {value} / {a})"));
                                let db = self.scaled(db, &format!("({value} * ln_r({a}))"));
                                self.slope_sum(da, db)
                            }
                        },
                        BinaryOp::OddRootPower { .. } => {
                            if db.is_some() {
                                return None;
                            }
                            self.scaled(da, &format!("({b} * {value} / {a})"))
                        }
                        BinaryOp::Remainder => {
                            if db.is_some() {
                                return None;
                            }
                            da
                        }
                    };
                    Some((value, slope))
                }
                Expr::Call {
                    function,
                    arguments,
                } => self.dual_call(*function, arguments, moving, slopes),
                _ => None,
            }
        })
    }

    fn dual_call(
        &mut self,
        function: Function,
        arguments: &[Expr],
        moving: &[(usize, String)],
        slopes: bool,
    ) -> Option<(String, Option<String>)> {
        let mut values = Vec::with_capacity(arguments.len().min(8));
        let mut rises = Vec::with_capacity(arguments.len().min(8));
        for argument in arguments.iter().take(8) {
            crate::work::checkpoint();
            let (value, slope) = self.dual(argument, moving, slopes)?;
            values.push(value);
            rises.push(slope);
        }
        let value = self.call_of(function, &values)?;
        let a = values.first().cloned()?;
        let da = rises.first().cloned().flatten();
        let b = values.get(1).cloned();
        let db = rises.get(1).cloned().flatten();
        let v = &value;
        let slope = match function {
            Function::Sin => self.scaled(da, &format!("(r_cos({a}) * ANGLE_IN)")),
            Function::Cos => self.scaled(da, &format!("(-r_sin({a}) * ANGLE_IN)")),
            Function::Tan => self.scaled(da, &format!("((R(1.0) + {v} * {v}) * ANGLE_IN)")),
            Function::Asin => self.scaled(da, &format!("(ANGLE_OUT / sqrt(R(1.0) - {a} * {a}))")),
            Function::Acos => self.scaled(da, &format!("(-ANGLE_OUT / sqrt(R(1.0) - {a} * {a}))")),
            Function::Atan => self.scaled(da, &format!("(ANGLE_OUT / (R(1.0) + {a} * {a}))")),
            Function::Sinh => self.scaled(da, &format!("r_cosh({a})")),
            Function::Cosh => self.scaled(da, &format!("r_sinh({a})")),
            Function::Tanh => self.scaled(da, &format!("(R(1.0) - {v} * {v})")),
            Function::Exp => self.scaled(da, v),
            Function::Ln => self.scaled(da, &format!("(R(1.0) / {a})")),
            Function::Log2 => self.scaled(da, &format!("(LOG2_E / {a})")),
            Function::Log if values.len() >= 2 => {
                // `log(b, x)`: `ln x / ln b`.
                let b = b?;
                let db = self.scaled(db, &format!("(R(1.0) / ({b} * ln_r({a})))"));
                let da = self.scaled(da, &format!("(-{v} / ({a} * ln_r({a})))"));
                self.slope_sum(da, db)
            }
            Function::Log => self.scaled(da, &format!("(LOG10_E / {a})")),
            Function::Cbrt => self.scaled(da, &format!("({v} / (R(3.0) * {a}))")),
            Function::Sqrt => self.scaled(da, &format!("(R(0.5) / {v})")),
            Function::Abs => self.scaled(da, &format!("r_sign({a})")),
            Function::Re | Function::Conj => da,
            Function::Im
            | Function::Arg
            | Function::Sign
            | Function::Floor
            | Function::Ceil
            | Function::Round => None,
            Function::Atan2 => {
                // `atan2(y, x)`, the y first.
                let x = b?;
                let size = format!("({a} * {a} + {x} * {x})");
                let da = self.scaled(da, &format!("(ANGLE_OUT * {x} / {size})"));
                let db = self.scaled(db, &format!("(-ANGLE_OUT * {a} / {size})"));
                self.slope_sum(da, db)
            }
            Function::Modulo => {
                if db.is_some() {
                    return None;
                }
                da
            }
            Function::Hypot => {
                let b = b?;
                let da = self.scaled(da, &format!("({a} / {v})"));
                let db = self.scaled(db, &format!("({b} / {v})"));
                self.slope_sum(da, db)
            }
            Function::Midpoint => {
                let rise = self.slope_sum(da, db);
                self.scaled(rise, "R(0.5)")
            }
            Function::Min | Function::Max => {
                // The slope of the value it chose: the last one equal to it.
                if rises.iter().all(Option::is_none) {
                    None
                } else {
                    let mut chosen = NO_SLOPE.to_owned();
                    for (value, rise) in values.iter().zip(&rises) {
                        let rise = rise.as_deref().unwrap_or(NO_SLOPE);
                        chosen =
                            self.bind_slope(format!("select({chosen}, {rise}, {v} == {value})"));
                    }
                    Some(chosen)
                }
            }
            Function::Gamma
            | Function::HypotSlope
            | Function::QuotientReal
            | Function::QuotientImag
            | Function::Zeta
            | Function::BesselJ
            | Function::IsPrime
            | Function::PrimePi
            | Function::Mobius
            | Function::Gcd
            | Function::Lcm => return None,
        };
        Some((value, slope))
    }

    fn bind_slope(&mut self, slope: String) -> String {
        let name = self.fresh("d");
        self.line(&format!("let {name}: vec3<R> = {slope};"));
        name
    }

    fn scaled(&mut self, slope: Option<String>, by: &str) -> Option<String> {
        slope.map(|slope| self.bind_slope(format!("{slope} * {by}")))
    }

    fn slope_sum(&mut self, a: Option<String>, b: Option<String>) -> Option<String> {
        match (a, b) {
            (Some(a), Some(b)) => Some(self.bind_slope(format!("{a} + {b}"))),
            (a, b) => a.or(b),
        }
    }

    fn series(
        &mut self,
        kind: Series,
        slot: usize,
        term: &Expr,
        from: &Expr,
        to: &Expr,
    ) -> Option<String> {
        crate::work::grow(|| {
            if matches!(kind, Series::Integral | Series::Family | Series::Orbit) {
                return None;
            }
            if matches!(kind, Series::Sum | Series::Product) && on_its_own(term, slot) {
                return None;
            }
            let first = self.value(from)?;
            let last = self.value(to)?;
            let result = self.fresh("t");
            let counting = self.fresh("s");
            let complex = self.complex;
            let kind_name = self.kind();
            let nan = self.nan();
            self.line(&format!("var {result}: {kind_name} = {nan};"));
            self.line("{");
            self.indent += 1;
            let count = self.fresh("count");
            let steps = self.fresh("steps");
            let step = self.fresh("step");
            let (start, times, real_bounds) = if complex {
                (
                    first.clone(),
                    format!("{last}.x"),
                    format!("c_is_real({first}) && c_is_real({last})"),
                )
            } else {
                (first.clone(), last.clone(), "true".to_owned())
            };
            match kind {
                Series::Iterate | Series::Escape => {
                    // An iteration may start anywhere in the plane, but counts
                    // on the real line.
                    let counted = if complex {
                        format!("c_is_real({last})")
                    } else {
                        "true".to_owned()
                    };
                    self.line(&format!("let {count} = times_iterated({times});"));
                    self.line(&format!(
                        "if ({counted} && !is_nan({count}) && charge({count})) {{"
                    ));
                }
                _ => {
                    let low = if complex {
                        format!("{first}.x")
                    } else {
                        first.clone()
                    };
                    self.line(&format!("let {count} = term_count({low}, {times});"));
                    self.line(&format!(
                        "if ({real_bounds} && !is_nan({count}) && charge({count})) {{"
                    ));
                }
            }
            self.indent += 1;
            self.line(&format!("let {steps} = u32({count});"));
            self.line(&format!("var {step} = 0u;"));
            match kind {
                Series::Iterate | Series::Escape => {
                    self.line(&format!("var {counting}: {kind_name} = {start};"));
                    let value = self.fresh("value");
                    self.line(&format!("var {value}: {kind_name} = {start};"));
                    self.line("loop {");
                    self.indent += 1;
                    let is_nan = if complex { "c_is_nan" } else { "is_nan" };
                    if kind == Series::Escape {
                        let size = self.fresh("size");
                        let norm = if complex {
                            format!("c_norm({value})")
                        } else {
                            format!("abs({value})")
                        };
                        self.line(&format!("let {size} = {norm};"));
                        let answer = if complex {
                            format!("c_real(smooth_escape({step}, {size}))")
                        } else {
                            format!("smooth_escape({step}, {size})")
                        };
                        self.line(&format!(
                        "if (ESCAPED < {size}) {{\n{pad}    {result} = {answer};\n{pad}    break;\n{pad}}}",
                        pad = "    ".repeat(self.indent)
                    ));
                        self.line(&format!(
                        "if ({step} == {steps} || {is_nan}({value})) {{\n{pad}    break;\n{pad}}}",
                        pad = "    ".repeat(self.indent)
                    ));
                    } else {
                        self.line(&format!(
                            "if ({step} >= {steps}) {{\n{pad}    break;\n{pad}}}",
                            pad = "    ".repeat(self.indent)
                        ));
                    }
                    self.line(&format!("{counting} = {value};"));
                    self.slots.push((slot, counting.clone()));
                    let next = self.value(term);
                    self.slots.pop();
                    let next = next?;
                    self.line(&format!("{value} = {next};"));
                    self.line(&format!("{step} = {step} + 1u;"));
                    if kind == Series::Iterate {
                        self.line(&format!(
                            "if ({is_nan}({value})) {{\n{pad}    break;\n{pad}}}",
                            pad = "    ".repeat(self.indent)
                        ));
                    }
                    self.indent -= 1;
                    self.line("}");
                    if kind == Series::Iterate {
                        self.line(&format!("{result} = {value};"));
                    }
                }
                _ => {
                    let low = if complex {
                        format!("{first}.x")
                    } else {
                        first.clone()
                    };
                    let product = kind == Series::Product;
                    let total = self.fresh("total");
                    let compensation = self.fresh("compensation");
                    let empty = if product { "1.0" } else { "0.0" };
                    if complex {
                        self.line(&format!("var {total} = c_real(R({empty}));"));
                        if !product {
                            self.line(&format!("var {compensation} = c_real(R(0.0));"));
                        }
                        self.line(&format!("var {counting} = c_real({low});"));
                    } else {
                        self.line(&format!("var {total} = R({empty});"));
                        self.line(&format!("var {compensation} = R(0.0);"));
                        self.line(&format!("var {counting} = {low};"));
                    }
                    self.line("loop {");
                    self.indent += 1;
                    self.line(&format!(
                        "if ({step} >= {steps}) {{\n{pad}    break;\n{pad}}}",
                        pad = "    ".repeat(self.indent)
                    ));
                    self.slots.push((slot, counting.clone()));
                    let value = self.value(term);
                    self.slots.pop();
                    let value = value?;
                    if complex {
                        if product {
                            self.line(&format!("{total} = c_mul({total}, {value});"));
                        } else {
                            let sum = self.fresh("sum");
                            self.line(&format!("let {sum} = {total} + {value};"));
                            self.line(&format!(
                                "{compensation} = {compensation} + select(({value} - {sum}) + {total}, ({total} - {sum}) + {value}, abs({total}) >= abs({value}));"
                            ));
                            self.line(&format!("{total} = {sum};"));
                        }
                        self.line(&format!(
                            "if (c_is_nan({total})) {{\n{pad}    break;\n{pad}}}",
                            pad = "    ".repeat(self.indent)
                        ));
                        self.line(&format!("{counting} = c_real({counting}.x + R(1.0));"));
                    } else if product {
                        self.line(&format!("{total} = {total} * {value};"));
                        self.line(&format!(
                            "if (is_nan({total})) {{\n{pad}    break;\n{pad}}}",
                            pad = "    ".repeat(self.indent)
                        ));
                        self.line(&format!("{counting} = {counting} + R(1.0);"));
                    } else {
                        // Neumaier's compensated sum, as `eval::series` adds up.
                        let sum = self.fresh("sum");
                        self.line(&format!("let {sum} = {total} + {value};"));
                        self.line(&format!(
                        "{compensation} = {compensation} + select(({value} - {sum}) + {total}, ({total} - {sum}) + {value}, abs({total}) >= abs({value}));"
                    ));
                        self.line(&format!("{total} = {sum};"));
                        self.line(&format!(
                            "if (is_nan({total})) {{\n{pad}    break;\n{pad}}}",
                            pad = "    ".repeat(self.indent)
                        ));
                        self.line(&format!("{counting} = {counting} + R(1.0);"));
                    }
                    self.line(&format!("{step} = {step} + 1u;"));
                    self.indent -= 1;
                    self.line("}");
                    if product {
                        self.line(&format!("{result} = {total};"));
                    } else if complex {
                        self.line(&format!(
                            "{result} = c_new(select({total}.x, {total}.x + {compensation}.x, is_finite({compensation}.x)), select({total}.y, {total}.y + {compensation}.y, is_finite({compensation}.y)));"
                        ));
                    } else {
                        self.line(&format!(
                        "{result} = select({total}, {total} + {compensation}, is_finite({compensation}));"
                    ));
                    }
                }
            }
            self.indent -= 1;
            self.line("}");
            self.indent -= 1;
            self.line("}");
            Some(result)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{program, Precision, Program};
    use crate::analysis::Analysis;
    use crate::eval::Angle;
    use crate::test_support::ast::{call, num, var};
    use crate::test_support::{analyse, c, eval_in, parse_expr};

    fn written(line: &str, precision: Precision) -> Option<Program> {
        program(&analyse(line), precision)
    }

    #[track_caller]
    fn checked(line: &str, precision: Precision) -> Program {
        let program = written(line, precision).expect(line);
        check(&program.source, precision);
        program
    }

    fn side0(program: &Program) -> &str {
        program.source.split("fn side_0").nth(1).unwrap()
    }

    fn wrap_planar(precision: Precision, hypot: bool, hypot_slope: bool, sides: &str) -> String {
        let mut source = super::header(precision, Angle::Radians);
        source.push_str(&super::plane_source(precision, hypot, hypot_slope));
        source.push_str(sides);
        source.push_str("\nfn colour_at(x: R, y: R) -> vec4<f32> { return vec4<f32>(0.0); }\n");
        source.push_str(super::PLANAR_PIXEL);
        source
    }

    #[track_caller]
    fn check(source: &str, precision: Precision) {
        let module = naga::front::wgsl::parse_str(source).unwrap_or_else(|trouble| {
            panic!(
                "the shader does not parse: {}\n{source}",
                trouble.emit_to_string(source)
            )
        });
        let capabilities = match precision {
            Precision::Single => naga::valid::Capabilities::empty(),
            Precision::Double => naga::valid::Capabilities::FLOAT64,
        };
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), capabilities)
            .validate(&module)
            .unwrap_or_else(|trouble| {
                panic!(
                    "the shader does not check out: {}\n{source}",
                    trouble.emit_to_string(source)
                )
            });
    }

    pub(crate) const LINES: &[&str] = &[
        "escape(w^2 - 0.8 + 0.156i, w, z, 300)",
        "escape(w^2 + z, w, 0, 100)",
        "escape(w^2 + x, w, y, 50)",
        "escape(conj(w)^2 + z, w, 0, 80)",
        "escape((abs(re(w)) + abs(im(w))*i)^2 + z, w, 0, 40)",
        "x*y",
        "sin(x)*cos(y)",
        "x^(2/3)+y",
        "re(z)^(2/3)+im(z)",
        "x^2 + y^2",
        "sqrt(x^2 + y^2) - 3",
        "ln(abs(x)) + y!",
        "atan2(y, x)",
        "min(x, y, 1) - max(x, -y)",
        "x % 3 + mod(y, 2) + floor(y) + round(x/2)",
        "sum(x^n/n!, n, 0, 12) - exp(y)",
        "prod(1 + x/n, n, 1, 6) - y",
        "iterate(cos(w) + y, w, x, 20)",
        "z^3 - 1",
        "(z^2 - 1)/(z^2 + 1)",
        "sin(z) + exp(z) - ln(z)",
        "sqrt(z) + cbrt(z) + z^0.5",
        "gamma(z)",
        "tan(z) + atan(z) + asin(z) + acos(z)",
        "sinh(z)*cosh(z) - tanh(z)",
        "log(z) + log2(z) + log(2, z)",
        "abs(z) + arg(z)",
        "sqrt(9 - z*conj(z))",
        "sign(z) + floor(z) + ceil(z) + round(z)",
        "sum(z^n, n, 0, 10)",
        "iterate(w^2 + z, w, 0, 10)",
        "z^2 = 1",
        "flow((q, -p), (p, q), (x, y), 1, p^2 + q^2)",
        "flow((u, v, -sin p, -sin q), (p, q, u, v), (x, y, 0, 0), 2)",
        "flow(sum(1/n, n, 1, 3) - p*t, p, x, y)",
        "x^2 = y",
    ];

    #[test]
    fn an_oversized_deep_field_is_refused_without_overflowing_the_worker_stack() {
        let input = format!("x*y{}", "+1".repeat(100_000));
        assert!(written(&input, Precision::Single).is_none());
    }

    #[test]
    fn a_shape_in_space_is_a_shader_the_card_accepts() {
        for analysis in [
            analyse("3d: x^2 + y^2 + z^2 = 1"),
            analyse("3d(2pi): sin(x) cos(y) + sin(y) cos(z) + sin(z) cos(x)"),
            crate::analysis::tests::mandelbulb(),
            analyse("escape((a^2 - b^2 + x, 2a b + y), (a, b), (0, 0), 60)"),
        ] {
            for precision in [Precision::Single, Precision::Double] {
                let program = program(&analysis, precision)
                    .unwrap_or_else(|| panic!("{:?} is written out", analysis.drawing()));
                assert!(program.single, "drawn in single precision");
                check(&program.source, precision);
            }
        }
    }

    #[test]
    fn an_escape_in_space_carries_its_slopes_where_it_can() {
        let bulb = crate::analysis::tests::mandelbulb();
        let without = analyse(
            "3d: escape((a^2 - b^2 + x, 2 a b + y, c^2 + z + gamma(3 + a^2) / 100), (a, b, c), (x, y, z), 10)",
        );
        let gyroid = analyse("3d(2pi): sin(x) cos(y) + sin(y) cos(z) + sin(z) cos(x)");
        for precision in [Precision::Single, Precision::Double] {
            let leaping = program(&bulb, precision).expect("the Mandelbulb");
            check(&leaping.source, precision);
            assert!(leaping.source.contains("ds4 = d"), "its slopes move");
            assert!(leaping.source.contains(", true);\n}"), "with slopes");
            let stepping = program(&without, precision).expect("an escape with a gamma");
            check(&stepping.source, precision);
            assert!(stepping.source.contains(", false);\n}"), "without slopes");
            let smooth = program(&gyroid, precision).expect("the gyroid");
            check(&smooth.source, precision);
            assert!(!smooth.source.contains("return escape_probe("));
            assert!(
                leaping.smoothed && stepping.smoothed && !smooth.smoothed,
                "an escape, finer than a pixel, is drawn again from four points in each"
            );
            let rays = |samples: u64| {
                samples + super::SOLID_HALVINGS + super::SOLID_FACINGS + super::SOLID_SHADINGS
            };
            let escape = |analysis: &Analysis| {
                let statement = analysis.statement.as_ref().unwrap();
                super::steps(&statement.left, false)
            };
            assert_eq!(
                leaping.cost,
                rays(super::SOLID_SAMPLES) * (super::SLOPE_WORK * escape(&bulb) + 1)
            );
            assert_eq!(
                stepping.cost,
                rays(super::SOLID_STEPS + 1) * (escape(&without) + 1)
            );
            assert_eq!(
                smooth.cost,
                rays(super::SOLID_STEPS + 1) * (escape(&gyroid) + 1)
            );
        }
    }

    #[test]
    fn a_curve_through_space_is_a_shader_the_card_accepts() {
        let analysis = analyse("(cos t, sin t, t/5)");
        for precision in [Precision::Single, Precision::Double] {
            let program = program(&analysis, precision).expect("a curve through space");
            let curves = program.curves.as_ref().expect("its stretches");
            assert_eq!(
                curves.bytes.len() as u64,
                u64::from(curves.count) * crate::space::STRETCH_BYTES
            );
            assert!(curves.count > 1_000, "{}", curves.count);
            check(&program.source, precision);
        }
    }

    #[test]
    fn every_picture_is_a_shader_the_card_accepts() {
        for precision in [Precision::Single, Precision::Double] {
            for line in LINES {
                let Some(program) = written(line, precision) else {
                    // An equation of two real sides is a contour, which is
                    // drawn as lines rather than as a picture.
                    assert_eq!(*line, "x^2 = y", "{line} was not written out");
                    continue;
                };
                check(&program.source, precision);
            }
        }
    }

    #[test]
    fn a_line_that_needs_only_arithmetic_is_worked_out_whole() {
        for line in [
            "escape(w^2 - 0.8 + 0.156i, w, z, 300)",
            "escape(w^2 + z, w, 0, 100)",
            "(z^2 - 1)/(z^2 + 1)",
            "x*y - y^3",
            "sqrt(x^2 + y^2)",
            "abs(z)",
        ] {
            let program = written(line, Precision::Double).expect(line);
            assert!(!program.approximate, "{line} is arithmetic");
        }
        for line in ["sin(x)*y", "z^0.5", "exp(z)", "arg(z)", "x^y", "x*y!"] {
            let program = written(line, Precision::Double).expect(line);
            assert!(program.approximate, "{line} takes a single-precision step");
        }
    }

    #[test]
    fn what_the_card_cannot_answer_as_the_processor_does_is_left_to_it() {
        for line in [
            "x^2",
            "2+2",
            "x^2 + y^2 = 9",
            "(cos(t), sin(t))",
            "zeta(x) + y",
            "besselj(1, x) + y",
            "isprime(floor(x*y))",
            "primepi(x) + y",
            "int(sin(x*s), s, 0, y)",
            "sum(1/n^2, n, 1, floor(x)) + y",
        ] {
            assert!(
                written(line, Precision::Double).is_none(),
                "{line} was written out"
            );
        }
    }

    #[test]
    fn a_picture_says_how_long_one_of_its_points_may_take() {
        let escape =
            written("escape(w^2 - 0.8 + 0.156i, w, z, 300)", Precision::Double).expect("an escape");
        assert!(escape.cost >= 300 && escape.cost < 400, "{}", escape.cost);
        assert_eq!(written("x*y", Precision::Double).expect("a field").cost, 1);
        let moving = written("escape(w^2 + z, w, 0, floor(x*y))", Precision::Double)
            .expect("an escape counted by the plane");
        assert!(moving.cost > 2_000, "{}", moving.cost);
    }

    #[test]
    fn a_long_line_costs_a_step_for_every_few_of_its_parts() {
        use super::PARTS_PER_STEP;
        // A thousand products and the sums between them: four thousand
        // parts less one, the most a line may have to be written out.
        let long = vec!["x*y"; 1000].join("+");
        assert_eq!(
            checked(&long, Precision::Double).cost,
            1 + 3_999 / PARTS_PER_STEP
        );
        // A series pays for its term at every step: twenty products, their
        // forty names and nineteen sums are four steps more than one.
        let term = vec!["x*y"; 20].join("+");
        let series = written(&format!("sum({term}, n, 1, 100)"), Precision::Double)
            .expect("a series over the plane");
        assert_eq!(series.cost, 1 + 100 * (1 + 79 / PARTS_PER_STEP));
        let hypot = written("hypot(z, z)", Precision::Double).expect("a complex hypot");
        assert!(hypot.cost > 1, "{}", hypot.cost);
    }

    #[test]
    fn degrees_are_written_into_the_shader() {
        let program = program(
            &Analysis::of("sin(x) + y", Angle::Degrees),
            Precision::Single,
        )
        .expect("a field");
        assert!(program
            .source
            .contains(&format!("const ANGLE_IN: R = {:?};", 1.0_f64.to_radians())));
        check(&program.source, Precision::Single);
    }

    #[test]
    fn exact_complex_exponentials_fold_subtrees_without_bypassing_literal_guards() {
        for precision in [Precision::Single, Precision::Double] {
            for angle in [Angle::Radians, Angle::Degrees] {
                for line in ["e^(i*pi)+z", "exp(-i*pi/2)+z", "exp(i*tau)+z"] {
                    let program = program(&Analysis::of(line, angle), precision).expect(line);
                    assert!(
                        program.approximate,
                        "{line} keeps exponential zoom admission"
                    );
                    check(&program.source, precision);
                }
            }
            let mut writer = super::Writer::new(true, precision);
            writer
                .value(&parse_expr("e^(i*pi)+1e-15*i"))
                .expect("the explicit imaginary component");
            assert!(writer.body.contains("C(R(-1.0), R(0.0))"));
            assert!(writer.body.contains("R(1e-15)"));
            assert!(writer.approximate);

            let nearby = f64::from_bits(std::f64::consts::PI.to_bits() + 1);
            let program = checked(&format!("exp(i*{nearby})+z"), precision);
            assert!(
                program.approximate,
                "a nearby phase still uses the exponential"
            );
        }
        let mut real_writer = super::Writer::new(false, Precision::Double);
        real_writer
            .value(&parse_expr("exp(i*pi)"))
            .expect("the real evaluator's undefined value");
        assert!(
            real_writer.approximate,
            "real evaluation does not acquire complex identities"
        );

        for line in ["exp(i*pi*1e-40/1e-40)+z", "e^(i*pi*1e300/1e300)+z"] {
            assert!(written(line, Precision::Single).is_none(), "{line}");
            assert!(checked(line, Precision::Double).approximate);
        }
    }

    #[test]
    fn closed_arithmetic_islands_keep_plot_semantics_and_original_admission() {
        for (line, complex) in [
            ("(1e160)^(-2)*1e160*1e160+x*y", false),
            ("sqrt(1e308+1e308i)/1e154+z", true),
        ] {
            assert!(written(line, Precision::Single).is_none(), "{line}");
            let program = checked(line, Precision::Double);
            assert!(!program.approximate);
            let crate::expr::Expr::Binary { left, .. } = &parse_expr(line) else {
                panic!("the dynamic addition surrounds the closed island");
            };
            let expected = if complex {
                let value = crate::complex::evaluate(
                    left,
                    crate::eval::Point::ORIGIN,
                    Angle::Radians,
                    crate::eval::SAMPLE_TERMS,
                );
                format!("c_new(R({:?}), R({:?}))", value.re, value.im)
            } else {
                format!(
                    "R({:?})",
                    crate::eval::evaluate(left, crate::eval::Point::ORIGIN, Angle::Radians)
                )
            };
            let side = side0(&program);
            assert!(side.contains(&expected), "{line}: {side}");
            assert!(!side.contains("r_powi("));
            assert!(!side.contains("cf_sqrt("));
        }
        for angle in [Angle::Radians, Angle::Degrees] {
            let program = program(&Analysis::of("atan(2)+x*y", angle), Precision::Double).unwrap();
            assert!(
                program.approximate,
                "a folded arctangent retains its zoom guard"
            );
            let expected = eval_in("atan(2)", angle);
            assert!(side0(&program).contains(&format!("R({expected:?})")));
        }
        // Failed maximal islands retain their whole original expression;
        // no descendant folding may turn a subnormal into a different input.
        for line in ["1e-200*1e-120+x*y", "(1/0)*0+x*y"] {
            let program = checked(line, Precision::Double);
            let side = side0(&program);
            assert!(side.contains("let t"), "{line}: {side}");
        }
    }

    #[test]
    fn sparse_range_helpers_join_only_expressions_that_need_them() {
        for precision in [Precision::Single, Precision::Double] {
            for line in ["x*y", "sqrt(z)+1", "hypot(x,y)"] {
                let program = checked(line, precision);
                assert!(!program.source.contains("struct HProduct"), "{line}");
            }
            let program = checked("hypot(z,i*z)", precision);
            assert_eq!(program.source.matches("struct HProduct").count(), 1);
            assert!(!program.source.contains("fn cf_hypot_slope("));
        }
    }

    #[test]
    fn complex_sum_cost_includes_coordinate_compensation() {
        assert_eq!(
            checked("sum(z+n*i,n,1,3)", Precision::Double).cost,
            1 + 3 * super::COMPLEX_SUM_WORK
        );
        assert_eq!(checked("prod(z+n*i,n,1,3)", Precision::Double).cost, 4);
    }

    #[test]
    fn generated_derivative_calls_keep_argument_order_and_conditional_range_code() {
        use crate::expr::{Function, Var};

        for precision in [Precision::Single, Precision::Double] {
            for complex in [false, true] {
                for (function, name, count) in [
                    (Function::HypotSlope, "hypot_slope", 4),
                    (Function::Midpoint, "midpoint", 2),
                    (Function::QuotientReal, "quotient_real", 4),
                    (Function::QuotientImag, "quotient_imag", 4),
                ] {
                    let arguments = [var(Var::X), var(Var::Y), num(3.0), num(4.0)];
                    let expression = call(function, arguments[..count].to_vec());
                    let mut writer = super::Writer::new(complex, precision);
                    let side = writer.side(0, &expression).unwrap();
                    let expected = match (complex, count) {
                        (true, 4) => {
                            format!(
                                "cf_{name}(c_real(x), c_real(y), c_real(R(3.0)), c_real(R(4.0)))"
                            )
                        }
                        (true, _) => format!("cf_{name}(c_real(x), c_real(y))"),
                        (false, 4) => format!("r_{name}(x, y, R(3.0), R(4.0))"),
                        (false, _) => format!("r_{name}(x, y)"),
                    };
                    assert!(side.contains(&expected), "{side}");
                    assert!(!writer.approximate);
                    assert_eq!(writer.hypot_slope, function == Function::HypotSlope);
                    let source = wrap_planar(precision, writer.hypot, writer.hypot_slope, &side);
                    assert_eq!(
                        source.contains("struct HProduct"),
                        function == Function::HypotSlope
                    );
                    check(&source, precision);
                }
            }
        }
    }

    #[test]
    fn finite_literals_outside_single_precision_stay_on_the_processor() {
        for line in [
            "x*1e-40/1e-40 + y",
            "x*1e300/1e300 + y",
            "x*(-1e-40)/(-1e-40) + y",
            "z*1e300/1e300",
        ] {
            assert!(written(line, Precision::Single).is_none(), "{line}");
            checked(line, Precision::Double);
            let analysis = analyse(line);
            if line.starts_with("x") {
                assert_eq!(analysis.sample(crate::eval::Point::at(2.0, 3.0)), 5.0);
            } else {
                assert_eq!(
                    analysis.sample_complex(crate::eval::Point::at(2.0, 3.0)),
                    c(2.0, 3.0)
                );
            }
        }
        let writer = super::Writer::new(false, Precision::Single);
        for value in [
            0.0,
            f64::from(f32::MIN_POSITIVE),
            f64::from(f32::MAX),
            f64::INFINITY,
            f64::NAN,
        ] {
            assert!(writer.number(value).is_some(), "{value}");
        }
        for value in [
            f64::from(f32::MIN_POSITIVE) / 2.0,
            f64::from(f32::MAX) * 2.0,
        ] {
            assert!(writer.number(value).is_none());
            assert!(writer.number(-value).is_none());
        }
    }

    #[test]
    fn emitted_arithmetic_preserves_components_on_the_test_adapter() {
        use seeddesk_app_gpu::{wgpu, Options, Presenter};

        let presenter = Presenter::for_test(
            Options::new("Calculator arithmetic readback")
                .optional_features(wgpu::Features::SHADER_F64),
        )
        .expect("arithmetic readback requires the declared Vulkan test renderer");
        let adapter = presenter.adapter_info();
        eprintln!(
            "Calculator arithmetic test adapter: {:?}, {} ({:?}); CPU Vulkan is test execution, not production hardware evidence",
            adapter.device_type, adapter.name, adapter.backend
        );
        let device = presenter.device();
        let queue = presenter.queue();
        let precisions = if device.features().contains(wgpu::Features::SHADER_F64) {
            vec![Precision::Single, Precision::Double]
        } else {
            // Double is a discovered optional rendering mode. Single's entire
            // arithmetic table still executes on adapters without that mode.
            eprintln!("Calculator arithmetic modes: Single; adapter has no SHADER_F64");
            vec![Precision::Single]
        };

        let mut differences = Vec::new();
        for precision in precisions {
            let (largest, scalar_bytes, arithmetic_tolerance, huge, sum_scale, gamma_integer) =
                match precision {
                    Precision::Single => (
                        f64::from(f32::MAX),
                        4usize,
                        16.0 * f64::from(f32::EPSILON),
                        1e20,
                        2.0_f64.powi(30),
                        35u32,
                    ),
                    Precision::Double => (
                        f64::MAX,
                        8usize,
                        64.0 * f64::EPSILON,
                        1e200,
                        2.0_f64.powi(60),
                        171u32,
                    ),
                };
            let rounded = |value: f64| match precision {
                Precision::Single => f64::from(value as f32),
                Precision::Double => value,
            };
            let mut cases = Vec::new();
            let mut add = |label: &str, expression: String, expected: [f64; 2], relative: f64| {
                cases.push((label.to_owned(), expression, expected, relative));
            };
            add(
                "ordinary square root",
                "c_sqrt(C(R(3.0)+z, R(4.0)+z))".into(),
                [2.0, 1.0],
                arithmetic_tolerance,
            );
            for (label, re, im) in [
                (
                    "square root with finite extreme norm",
                    largest * 0.75,
                    largest * 0.125,
                ),
                (
                    "square root with overflowing norm",
                    largest * 0.75,
                    largest * 0.75,
                ),
                (
                    "negative-side square root",
                    -largest * 0.75,
                    -largest * 0.75,
                ),
            ] {
                let (re, im) = (rounded(re), rounded(im));
                // Independent normalized host oracle never forms re*re,
                // im*im or the overflowing unscaled norm.
                let scale = re.abs().max(im.abs());
                let radius = (re / scale).hypot(im / scale);
                let large = scale.sqrt() * ((radius + re.abs() / scale) * 0.5).sqrt();
                let expected = if re >= 0.0 {
                    [large, im / (2.0 * large)]
                } else {
                    [im.abs() / (2.0 * large), -large]
                };
                add(
                    label,
                    format!("c_sqrt(C(R({re:?})+z, R({im:?})+z))"),
                    expected,
                    arithmetic_tolerance,
                );
            }
            for (label, expression, expected) in [
                ("negative odd power", "r_powi(R(-3.0)+z, -5i)", -1.0 / 243.0),
                ("negative even power", "r_powi(R(-2.0)+z, -4i)", 0.0625),
                ("zero power", "r_powi(z, 0i)", 1.0),
                ("zero reciprocal", "r_powi(z, -3i)", f64::INFINITY),
                (
                    "infinite odd power",
                    "r_powi(-infinity(), 3i)",
                    f64::NEG_INFINITY,
                ),
                ("NaN power", "r_powi(nan_r(), 3i)", f64::NAN),
                ("NaN zero power", "r_powi(nan_r(), 0i)", 1.0),
            ] {
                add(
                    label,
                    format!("c_real({expression})"),
                    [expected, 0.0],
                    arithmetic_tolerance,
                );
            }
            add(
                "infinite reciprocal preserves legacy signed zero",
                "C(r_powi(-infinity(), -3i), R(0.0))".into(),
                [-0.0, 0.0],
                0.0,
            );
            for (label, expression, expected) in [
                (
                    "conjugate product",
                    "c_mul(C(R(0.1)+z,R(0.2)+z), C(R(0.1)+z,-R(0.2)-z))",
                    [0.05, 0.0],
                ),
                (
                    "reversed conjugate product",
                    "c_mul(C(R(0.1)+z,-R(0.2)-z), C(R(0.1)+z,R(0.2)+z))",
                    [0.05, 0.0],
                ),
                (
                    "nearby nonconjugate product",
                    "c_mul(C(R(0.5)+z,R(0.25)+z), C(R(0.5)+z,-R(0.125)-z))",
                    [0.28125, 0.0625],
                ),
                (
                    "sine zero component",
                    "c_sin(C(z,R(1000.0)+z))",
                    [0.0, f64::INFINITY],
                ),
                (
                    "cosine zero component",
                    "c_cos(C(z,-R(1000.0)-z))",
                    [f64::INFINITY, 0.0],
                ),
                (
                    "hyperbolic sine zero component",
                    "c_sinh(C(-R(1000.0)-z,z))",
                    [f64::NEG_INFINITY, 0.0],
                ),
                (
                    "hyperbolic cosine zero component",
                    "c_cosh(C(R(1000.0)+z,z))",
                    [f64::INFINITY, 0.0],
                ),
                (
                    "NaN product is not zeroed",
                    "c_real(hyperbolic_product(z,nan_r(),true))",
                    [f64::NAN, 0.0],
                ),
                (
                    "nonfinite origin is not zeroed",
                    "c_real(hyperbolic_product(z,infinity(),false))",
                    [f64::NAN, 0.0],
                ),
                (
                    "bounded inverse sine",
                    "c_asin(C(z,R(0.5)+z))",
                    [0.0, 0.5_f64.asinh()],
                ),
                (
                    "real gamma half",
                    "cf_gamma(c_real(R(0.5)+z))",
                    [std::f64::consts::PI.sqrt(), 0.0],
                ),
            ] {
                add(label, expression.into(), expected, 4e-5);
            }
            let huge = rounded(huge);
            for (label, re, im) in [
                ("inverse sine tiny positive phase", 1.0, huge),
                ("inverse sine original negative side", -1.0, huge),
                ("inverse sine conjugate side", -1.0, -huge),
            ] {
                add(
                    label,
                    format!("c_asin(C(R({re:?})+z,R({im:?})+z))"),
                    [re / huge, (huge.ln() + std::f64::consts::LN_2).copysign(im)],
                    4e-5,
                );
            }
            add(
                "inverse tangent retained imaginary component",
                "c_real(c_atan(C(R(1e8)+z,R(1.0)+z)).y*R(1e16))".into(),
                [1.0, 0.0],
                1e-5,
            );
            let factorial = (1..gamma_integer).map(f64::from).product::<f64>();
            let reflected_steps = if precision == Precision::Single {
                31
            } else {
                171
            };
            let reflected = (1..=reflected_steps).fold(std::f64::consts::PI.sqrt(), |value, k| {
                value / (0.5 - f64::from(k))
            });
            let unit_gamma = crate::complex::gamma(c(1.0, 1.0));
            let large_gamma =
                (1..gamma_integer).fold(unit_gamma, |value, k| value.times(c(f64::from(k), 1.0)));
            let reflected_gamma = crate::complex::gamma(c(-0.5, 1.0));
            for (label, expression, expected) in [
                (
                    "large positive real gamma",
                    format!("cf_gamma(c_real(R({gamma_integer}.0)+z))"),
                    [factorial, 0.0],
                ),
                (
                    "reflected real gamma",
                    format!(
                        "cf_gamma(c_real(R({:?})+z))",
                        0.5 - f64::from(reflected_steps)
                    ),
                    [reflected, 0.0],
                ),
                (
                    "combined complex gamma scale",
                    format!("c_gamma(C(R({gamma_integer}.0)+z,R(1.0)+z))"),
                    [large_gamma.re, large_gamma.im],
                ),
                (
                    "reflected complex gamma",
                    "c_gamma(C(-R(0.5)-z,R(1.0)+z))".into(),
                    [reflected_gamma.re, reflected_gamma.im],
                ),
            ] {
                add(label, expression, expected, 2e-3);
            }
            // The chain-rule tree for sum(3*x+n*x*i,n,x,x+2) has one
            // sum with term 3+(x+n)*i and the original fractional bounds.
            for (label, expression, expected) in [
                (
                    "independent complex sum compensation",
                    format!("side_0(R({sum_scale:?})+z,-R({:?})-z)", sum_scale * 2.0),
                    [1.0, 1.0],
                ),
                (
                    "moving-index derivative tree",
                    "side_1(R(0.5)+z,z)".into(),
                    [9.0, 6.0],
                ),
                (
                    "complex hypot exact cancellation",
                    format!("cf_hypot(C(R({huge:?})+z,z), C(z,R({huge:?})+z))"),
                    [0.0, 0.0],
                ),
                (
                    "generated complex hypot slope at zero root",
                    "side_2(z,z)".into(),
                    [f64::NAN, 0.0],
                ),
            ] {
                add(label, expression, expected, 0.0);
            }
            let exponent = if precision == Precision::Single {
                120
            } else {
                1000
            };
            let (high, low) = (2.0_f64.powi(exponent), 2.0_f64.powi(-exponent));
            for (label, expression, expected) in [
                (
                    "complex hypot retained cross product",
                    format!("cf_hypot(C(R({huge:?})+z,R(1.0)+z), C(z,R({huge:?})+z))"),
                    [huge.sqrt(), huge.sqrt()],
                ),
                (
                    "complex hypot retains tiny input across large square cancellation",
                    format!("cf_hypot(C(R({high:?})+z,R({low:?})+z),C(R({low:?})+z,R({high:?})+z))"),
                    [2.0_f64.sqrt(), 2.0_f64.sqrt()],
                ),
                (
                    "extreme midpoint",
                    "c_real(r_midpoint(LARGEST*R(0.75)+z,LARGEST*R(0.75)+z))".into(),
                    [rounded(largest * 0.75), 0.0],
                ),
                (
                    "extreme quotient components",
                    "C(r_quotient_real(LARGEST*R(0.75)+z,LARGEST*R(0.75)+z,LARGEST*R(0.75)+z,LARGEST*R(0.75)+z),r_quotient_imag(LARGEST*R(0.75)+z,LARGEST*R(0.75)+z,LARGEST*R(0.75)+z,LARGEST*R(0.75)+z))".into(),
                    [1.0, 0.0],
                ),
                (
                    "hypot slope after overflowing norm",
                    "c_real(r_hypot_slope(LARGEST*R(0.75)+z,LARGEST*R(0.75)+z,R(1.0)+z,R(1.0)+z))".into(),
                    [2.0_f64.sqrt(), 0.0],
                ),
            ] {
                add(label, expression, expected, arithmetic_tolerance);
            }
            // Each short-product oracle is an exact integer identity or a
            // binary rounding boundary; no rounded host multiplication is
            // used to decide the retained low product bits.
            let (product_base, carry_base, epsilon) = match precision {
                Precision::Single => (4096.0, 65535.0, f64::from(f32::EPSILON)),
                Precision::Double => (134217728.0, 4294967295.0, f64::EPSILON),
            };
            let no_product = "h_product(z,z,false,false)";
            let normalization_exponents: &[i32] = match precision {
                Precision::Single => &[-120, -65, 0, 64, 120],
                Precision::Double => &[-1000, -200, -65, 0, 65, 200, 1000],
            };
            for exponent in normalization_exponents {
                let value = 2.0_f64.powi(*exponent);
                add(
                    &format!("scaled normalization at exponent {exponent}"),
                    format!("c_real(h_pack(h_decompose(R({value:?})+z)))"),
                    [value, 0.0],
                    0.0,
                );
            }
            for (label, reverse, expected) in [
                ("short product retained low bit", false, 1.0),
                ("short product retained negative low bit", true, -1.0),
            ] {
                let (first, second) = (product_base + 1.0, product_base + 2.0);
                add(label, format!("c_real(h_pack(h_reduce(array<HProduct,4>(h_product(R({first:?})+z,R({first:?})+z,{reverse},false),h_product(R({product_base:?})+z,R({second:?})+z,{},false),{no_product},{no_product}))))", !reverse), [expected, 0.0], 0.0);
            }
            add("short product carry across limbs", format!("c_real(h_pack(h_reduce(array<HProduct,4>(h_product(R({carry_base:?})+z,R({carry_base:?})+z,false,false),h_product(R({carry_base:?})+z,R(2.0)+z,false,false),h_product(R(1.0)+z,R(1.0)+z,false,false),{no_product}))))"), [(carry_base + 1.0) * (carry_base + 1.0), 0.0], 0.0);
            for (label, first, expected) in [
                ("short product tie rounds down to even", 1.0, 1.0),
                (
                    "short product tie rounds up to even",
                    1.0 + epsilon,
                    1.0 + 2.0 * epsilon,
                ),
            ] {
                add(label, format!("c_real(h_pack(h_reduce(array<HProduct,4>(h_product(R({first:?})+z,R(1.0)+z,false,false),h_product(R({:?})+z,R(1.0)+z,false,false),{no_product},{no_product}))))", epsilon * 0.5), [expected, 0.0], 0.0);
            }

            let zero_root = call(
                crate::expr::Function::HypotSlope,
                vec![num(1.0), crate::expr::Expr::Imaginary, num(1.0), num(0.0)],
            );
            let mut sides = String::new();
            for (slot, expr) in [
                (0, parse_expr("sum((x+y*i)*(1-n)+(1+i)*n*(2-n),n,0,2)")),
                (1, parse_expr("sum(3+(x+n)*i,n,x,x+2)")),
                (2, zero_root),
            ] {
                sides.push_str(
                    &super::Writer::new(true, precision)
                        .side(slot, &expr)
                        .expect("side expression emits"),
                );
            }
            let prefix = wrap_planar(precision, true, true, &sides);
            let uniform_size = (crate::gpu::VIEW_VALUES * scalar_bytes) as u64;
            let uniform = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Calculator arithmetic dynamic zero"),
                size: uniform_size,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&uniform, 0, &vec![0u8; uniform_size as usize]);

            // Chunk by 4 to bound shader inlining for the software Vulkan compiler.
            let label = Some("Calculator arithmetic readback");
            for cases in cases.chunks(4) {
                let mut source = prefix.clone();
                source.push_str(
                    "@group(0) @binding(1) var<storage, read_write> answers: array<C>;\n\
                     @compute @workgroup_size(1) fn arithmetic_readback() { let z = nought();\n",
                );
                for (index, (_, expression, _, _)) in cases.iter().enumerate() {
                    source.push_str(&format!("answers[{index}u] = {expression};\n"));
                }
                source.push_str("}\n");
                check(&source, precision);
                let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label,
                    source: wgpu::ShaderSource::Wgsl(source.into()),
                });
                let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label,
                    layout: None,
                    module: &module,
                    entry_point: Some("arithmetic_readback"),
                    compilation_options: Default::default(),
                    cache: None,
                });
                let output_size = (cases.len() * 2 * scalar_bytes) as u64;
                let output = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("Calculator arithmetic answers"),
                    size: output_size,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                });
                let readback = device.create_buffer(&wgpu::BufferDescriptor {
                    label,
                    size: output_size,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label,
                    layout: &pipeline.get_bind_group_layout(0),
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: uniform.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: output.as_entire_binding(),
                        },
                    ],
                });
                let mut encoder =
                    device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label });
                {
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label,
                        timestamp_writes: None,
                    });
                    pass.set_pipeline(&pipeline);
                    pass.set_bind_group(0, &bindings, &[]);
                    pass.dispatch_workgroups(1, 1, 1);
                }
                encoder.copy_buffer_to_buffer(&output, 0, &readback, 0, output_size);
                let submission = queue.submit([encoder.finish()]);
                let slice = readback.slice(..);
                let (sender, receiver) = std::sync::mpsc::sync_channel(1);
                slice.map_async(wgpu::MapMode::Read, move |result| {
                    let _ = sender.send(result);
                });
                device
                    .poll(wgpu::PollType::Wait {
                        submission_index: Some(submission),
                        timeout: Some(std::time::Duration::from_secs(60)),
                    })
                    .expect("GPU arithmetic submission completes");
                receiver
                    .recv()
                    .expect("readback callback")
                    .expect("arithmetic answers map");
                let mapped = slice.get_mapped_range().expect("arithmetic answer bytes");
                for (index, (label, _, expected, tolerance)) in cases.iter().enumerate() {
                    for (component, expected) in expected.iter().copied().enumerate() {
                        let offset = (index * 2 + component) * scalar_bytes;
                        let found = match precision {
                            Precision::Single => f64::from(f32::from_ne_bytes(
                                mapped[offset..offset + 4].try_into().unwrap(),
                            )),
                            Precision::Double => {
                                f64::from_ne_bytes(mapped[offset..offset + 8].try_into().unwrap())
                            }
                        };
                        let same = if expected.is_nan() {
                            found.is_nan()
                        } else if expected.is_infinite() {
                            found == expected
                        } else if expected == 0.0 {
                            found.to_bits() == expected.to_bits()
                        } else {
                            found.is_finite() && (found / expected - 1.0).abs() <= *tolerance
                        };
                        if !same {
                            differences.push(format!(
                                "{precision:?}: {label}, component {component}: {found:?}, expected {expected:?}"
                            ));
                        }
                    }
                }
                drop(mapped);
                readback.unmap();
                eprintln!(
                    "Calculator {precision:?} arithmetic readback: {} cases",
                    cases.len()
                );
            }
        }
        assert!(differences.is_empty(), "{}", differences.join("\n"));
    }
}
