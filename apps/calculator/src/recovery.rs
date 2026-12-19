//! Persists a Calculator session on close without losing edits or recalculating captured values:
//! numbers are stored bit-for-bit, trees are encoded/decoded iteratively, close waits on [`Keeper`]
//! (aborting on edit or write error), and newer or unreadable files are refused untouched.

use std::sync::Arc;

use crate::analysis::{Drawing, HistoryValue};
use crate::app::Entry;
use crate::eval::Angle;
use crate::expr::{BinaryOp, Constant, Definition, Expr, Function, Series, Var};
use crate::tape::Tape;

const MAGIC: &[u8] = b"SeedDesk Calculator session\n";

pub const VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub line: Arc<str>,
    /// Where the caret is in it, in bytes.
    pub caret: usize,
    pub angle: Angle,
    /// The number `ANS` stands for.
    pub last_answer: Option<f64>,
    /// Optional simplified, angle-frozen closed-form expression `ANS` came from.
    pub last_answer_expr: Option<Expr>,
    pub definitions: Arc<Vec<Definition>>,
    pub tape: Tape<Entry>,
    pub view: Viewed,
}

/// Exactly what a copy of the session holds, as a close compares it: the
/// content revision and where the plot looks, bit for bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Revision {
    pub content: u64,
    pub follows: bool,
    pub camera: [u64; 4],
    pub drawn_for: Option<Drawing>,
}

/// Where the plot looked: still following what it draws, or where a person
/// zoomed and panned it to, and the kind of drawing it was last fitted for,
/// so that the same kind of drawing is looked at where the person left it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewed {
    pub follows: bool,
    pub scale: (f64, f64),
    pub at: (f64, f64),
    pub drawn_for: Option<Drawing>,
}

/// A value whose last owner may be the window's thread, put down off it:
/// a whole session copy can be large, and its release is the shared
/// retirement worker's ([`seeddesk_app_storage::owned_work::retire`]).
pub struct Retiring<T: Send + 'static>(Option<T>);

impl<T: Send + 'static> Retiring<T> {
    pub const fn new(value: T) -> Self {
        Self(Some(value))
    }

    pub fn take(mut self) -> T {
        self.0.take().expect("a value not yet taken")
    }
}

impl<T: Send + 'static> std::ops::Deref for Retiring<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0.as_ref().expect("a value not yet taken")
    }
}

impl<T: Send + 'static> Drop for Retiring<T> {
    fn drop(&mut self) {
        if let Some(value) = self.0.take() {
            seeddesk_app_storage::owned_work::retire(value);
        }
    }
}

impl Session {
    pub fn is_empty(&self) -> bool {
        self.line.is_empty()
            && self.tape.is_empty()
            && self.definitions.is_empty()
            && self.last_answer.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Newer(u32),
    Unreadable,
}

struct Writer(Vec<u8>);

impl Writer {
    fn byte(&mut self, value: u8) {
        self.0.push(value);
    }
    fn number(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }
    fn size(&mut self, value: usize) {
        self.number(value as u64);
    }
    fn text(&mut self, text: &str) {
        self.size(text.len());
        self.0.extend_from_slice(text.as_bytes());
    }
    fn maybe_text(&mut self, text: Option<&str>) {
        match text {
            Some(text) => {
                self.byte(1);
                self.text(text);
            }
            None => self.byte(0),
        }
    }
    fn maybe_number(&mut self, value: Option<u64>) {
        match value {
            Some(value) => {
                self.byte(1);
                self.number(value);
            }
            None => self.byte(0),
        }
    }
}

/// The copy of `session`. Long, perhaps, but made off the window's thread.
pub fn encode(session: &Session) -> Vec<u8> {
    let mut out = Writer(Vec::new());
    out.0.extend_from_slice(MAGIC);
    out.0.extend_from_slice(&VERSION.to_le_bytes());
    out.text(&session.line);
    out.size(session.caret);
    out.byte(match session.angle {
        Angle::Radians => 0,
        Angle::Degrees => 1,
    });
    out.maybe_number(session.last_answer.map(f64::to_bits));
    out.size(session.definitions.len());
    for definition in session.definitions.iter() {
        out.text(&definition.name);
        out.size(definition.parameters.len());
        for parameter in &definition.parameters {
            out.text(parameter);
        }
        expression(&mut out, &definition.body);
    }
    out.size(session.tape.len());
    for entry in session.tape.iter() {
        out.text(&entry.input);
        out.text(&entry.answer);
        out.maybe_text(entry.display_answer.as_deref());
        // A note the answer was shown as is kept as the words it was shown
        // in: its wording belongs to this Calculator's catalog, not the copy.
        let note = entry
            .display_message
            .as_ref()
            .map(|_| entry.shown_answer().into_owned());
        out.maybe_text(note.as_deref());
        out.maybe_text(entry.display_detail.as_deref());
        history_value(&mut out, entry.history_value.as_ref());
    }
    let view = &session.view;
    out.byte(u8::from(view.follows));
    for value in [view.scale.0, view.scale.1, view.at.0, view.at.1] {
        out.number(value.to_bits());
    }
    drawing(&mut out, view.drawn_for);
    match &session.last_answer_expr {
        Some(expr) if session.last_answer.is_some() => {
            out.byte(1);
            expression(&mut out, expr);
        }
        _ => out.byte(0),
    }
    out.0
}

fn var_tag(var: Var) -> u8 {
    match var {
        Var::X => 0,
        Var::Y => 1,
    }
}

fn constant_tag(constant: Constant) -> u8 {
    match constant {
        Constant::Pi => 0,
        Constant::Tau => 1,
        Constant::E => 2,
        Constant::Phi => 3,
    }
}

fn read_constant(input: &mut Reader<'_>) -> Option<Constant> {
    Some(match input.byte()? {
        0 => Constant::Pi,
        1 => Constant::Tau,
        2 => Constant::E,
        3 => Constant::Phi,
        _ => return None,
    })
}

fn drawing(out: &mut Writer, drawing: Option<Drawing>) {
    let (tag, var) = match drawing {
        None => (0, None),
        Some(Drawing::Curve(var)) => (1, Some(var)),
        Some(Drawing::Equation(var)) => (2, Some(var)),
        Some(Drawing::Field) => (3, None),
        Some(Drawing::Contour) => (4, None),
        Some(Drawing::Path) => (5, None),
        Some(Drawing::Domain) => (6, None),
        Some(Drawing::Escape) => (7, None),
        Some(Drawing::Family(var)) => (8, Some(var)),
        Some(Drawing::Vectors) => (9, None),
        Some(Drawing::Orbit(var)) => (10, Some(var)),
        Some(Drawing::Cloud) => (11, None),
        Some(Drawing::Phase) => (12, None),
        Some(Drawing::Space) => (13, None),
        Some(Drawing::Solid) => (14, None),
    };
    out.byte(tag);
    if let Some(var) = var {
        out.byte(var_tag(var));
    }
}

fn read_var(input: &mut Reader<'_>) -> Option<Var> {
    match input.byte()? {
        0 => Some(Var::X),
        1 => Some(Var::Y),
        _ => None,
    }
}

fn read_drawing(input: &mut Reader<'_>) -> Option<Option<Drawing>> {
    Some(Some(match input.byte()? {
        0 => return Some(None),
        1 => Drawing::Curve(read_var(input)?),
        2 => Drawing::Equation(read_var(input)?),
        3 => Drawing::Field,
        4 => Drawing::Contour,
        5 => Drawing::Path,
        6 => Drawing::Domain,
        7 => Drawing::Escape,
        8 => Drawing::Family(read_var(input)?),
        9 => Drawing::Vectors,
        10 => Drawing::Orbit(read_var(input)?),
        11 => Drawing::Cloud,
        12 => Drawing::Phase,
        13 => Drawing::Space,
        14 => Drawing::Solid,
        _ => return None,
    }))
}

fn history_value(out: &mut Writer, value: Option<&HistoryValue>) {
    match value {
        None => out.byte(0),
        Some(HistoryValue::Real { bits, signature }) => {
            out.byte(1);
            out.number(*bits);
            out.maybe_text(signature.as_deref());
        }
        Some(HistoryValue::Complex { re, im, signature }) => {
            out.byte(2);
            out.number(*re);
            out.number(*im);
            out.maybe_text(signature.as_deref());
        }
        Some(HistoryValue::List(values)) => {
            out.byte(3);
            out.size(values.len());
            for value in values.iter() {
                out.number(value.re.to_bits());
                out.number(value.im.to_bits());
            }
        }
        Some(HistoryValue::Conversion {
            quantity,
            source,
            target,
            result,
        }) => {
            out.byte(4);
            out.number(*quantity);
            out.text(source);
            out.text(target);
            out.number(*result);
        }
    }
}

/// `expr` children first, each node after what it is made of, by an explicit
/// stack rather than recursion.
fn expression(out: &mut Writer, expr: &Expr) {
    let mut nodes = 0usize;
    let mut stack = vec![(expr, false)];
    let mut body = Writer(Vec::new());
    while let Some((node, opened)) = stack.pop() {
        let children: Vec<&Expr> = match node {
            Expr::Negate(inner) | Expr::Factorial(inner) => vec![&**inner],
            Expr::Binary { left, right, .. } => vec![&**left, &**right],
            Expr::Series { term, from, to, .. } => vec![&**term, &**from, &**to],
            Expr::Call { arguments, .. } => arguments.iter().collect(),
            Expr::Flow(flow) => flow.parts().collect(),
            _ => Vec::new(),
        };
        if !opened && !children.is_empty() {
            stack.push((node, true));
            stack.extend(children.into_iter().rev().map(|child| (child, false)));
            continue;
        }
        nodes += 1;
        match node {
            Expr::Number(value) => {
                body.byte(0);
                body.number(value.to_bits());
            }
            Expr::Decimal {
                value,
                digits,
                exp10,
            } => {
                body.byte(13);
                body.number(value.to_bits());
                body.text(digits);
                body.number(*exp10 as i64 as u64);
            }
            Expr::Constant(constant) => {
                body.byte(12);
                body.byte(constant_tag(*constant));
            }
            Expr::Variable(var) => {
                body.byte(1);
                body.byte(var_tag(*var));
            }
            Expr::AngleUnit => body.byte(2),
            Expr::Imaginary => body.byte(3),
            Expr::Index(slot) => {
                body.byte(4);
                body.size(*slot);
            }
            Expr::Series { kind, slot, .. } => {
                body.byte(5);
                body.byte(series_tag(*kind));
                body.size(*slot);
            }
            Expr::Negate(_) => body.byte(6),
            Expr::Factorial(_) => body.byte(7),
            Expr::Binary { op, .. } => {
                body.byte(8);
                let (tag, odd) = operator_tag(*op);
                body.byte(tag);
                body.byte(u8::from(odd));
            }
            Expr::Call {
                function,
                arguments,
            } => {
                body.byte(9);
                body.byte(function_tag(*function));
                body.size(arguments.len());
            }
            Expr::Flow(flow) => {
                // A flow keeps the tag it was first kept under; an iteration
                // of several names has its own, followed by which it is.
                match flow.motion {
                    crate::expr::Motion::Flow => body.byte(10),
                    crate::expr::Motion::Iterate => {
                        body.byte(11);
                        body.byte(0);
                    }
                    crate::expr::Motion::Escape => {
                        body.byte(11);
                        body.byte(1);
                    }
                }
                body.size(flow.slot);
                body.size(flow.names.len());
                for name in &flow.names {
                    body.text(name);
                }
                body.size(flow.of.len());
            }
        }
    }
    out.size(nodes);
    out.0.extend_from_slice(&body.0);
}

const SERIES: [Series; 7] = [
    Series::Sum,
    Series::Product,
    Series::Integral,
    Series::Iterate,
    Series::Escape,
    Series::Family,
    Series::Orbit,
];

const fn series_tag(kind: Series) -> u8 {
    match kind {
        Series::Sum => 0,
        Series::Product => 1,
        Series::Integral => 2,
        Series::Iterate => 3,
        Series::Escape => 4,
        Series::Family => 5,
        Series::Orbit => 6,
    }
}

const fn operator_tag(op: BinaryOp) -> (u8, bool) {
    match op {
        BinaryOp::Add => (0, false),
        BinaryOp::Subtract => (1, false),
        BinaryOp::Multiply => (2, false),
        BinaryOp::Divide => (3, false),
        BinaryOp::Power => (4, false),
        BinaryOp::OddRootPower { odd_numerator } => (5, odd_numerator),
        BinaryOp::Remainder => (6, false),
    }
}

fn operator(tag: u8, odd: bool) -> Option<BinaryOp> {
    Some(match tag {
        0 => BinaryOp::Add,
        1 => BinaryOp::Subtract,
        2 => BinaryOp::Multiply,
        3 => BinaryOp::Divide,
        4 => BinaryOp::Power,
        5 => BinaryOp::OddRootPower { odd_numerator: odd },
        6 => BinaryOp::Remainder,
        _ => return None,
    })
}

/// Every function, in the order of its tag in a copy. A tag never changes
/// meaning: a new function is added at the end.
const FUNCTIONS: [Function; 41] = [
    Function::Sin,
    Function::Cos,
    Function::Tan,
    Function::Asin,
    Function::Acos,
    Function::Atan,
    Function::Atan2,
    Function::Sinh,
    Function::Cosh,
    Function::Tanh,
    Function::Exp,
    Function::Ln,
    Function::Log,
    Function::Log2,
    Function::Sqrt,
    Function::Cbrt,
    Function::Abs,
    Function::Re,
    Function::Im,
    Function::Arg,
    Function::Conj,
    Function::Sign,
    Function::Floor,
    Function::Ceil,
    Function::Round,
    Function::Min,
    Function::Max,
    Function::Modulo,
    Function::Hypot,
    Function::Gamma,
    Function::Zeta,
    Function::BesselJ,
    Function::IsPrime,
    Function::PrimePi,
    Function::Mobius,
    Function::Gcd,
    Function::Lcm,
    Function::HypotSlope,
    Function::Midpoint,
    Function::QuotientReal,
    Function::QuotientImag,
];

const fn function_tag(function: Function) -> u8 {
    match function {
        Function::Sin => 0,
        Function::Cos => 1,
        Function::Tan => 2,
        Function::Asin => 3,
        Function::Acos => 4,
        Function::Atan => 5,
        Function::Atan2 => 6,
        Function::Sinh => 7,
        Function::Cosh => 8,
        Function::Tanh => 9,
        Function::Exp => 10,
        Function::Ln => 11,
        Function::Log => 12,
        Function::Log2 => 13,
        Function::Sqrt => 14,
        Function::Cbrt => 15,
        Function::Abs => 16,
        Function::Re => 17,
        Function::Im => 18,
        Function::Arg => 19,
        Function::Conj => 20,
        Function::Sign => 21,
        Function::Floor => 22,
        Function::Ceil => 23,
        Function::Round => 24,
        Function::Min => 25,
        Function::Max => 26,
        Function::Modulo => 27,
        Function::Hypot => 28,
        Function::Gamma => 29,
        Function::Zeta => 30,
        Function::BesselJ => 31,
        Function::IsPrime => 32,
        Function::PrimePi => 33,
        Function::Mobius => 34,
        Function::Gcd => 35,
        Function::Lcm => 36,
        Function::HypotSlope => 37,
        Function::Midpoint => 38,
        Function::QuotientReal => 39,
        Function::QuotientImag => 40,
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        if count > self.bytes.len() {
            return None;
        }
        let (taken, rest) = self.bytes.split_at(count);
        self.bytes = rest;
        Some(taken)
    }
    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|taken| taken[0])
    }
    fn number(&mut self) -> Option<u64> {
        self.take(8)
            .map(|taken| u64::from_le_bytes(taken.try_into().expect("eight bytes")))
    }
    fn count(&mut self, least: usize) -> Option<usize> {
        let count = usize::try_from(self.number()?).ok()?;
        (count.checked_mul(least.max(1))? <= self.bytes.len()).then_some(count)
    }
    fn size(&mut self) -> Option<usize> {
        usize::try_from(self.number()?).ok()
    }
    fn text(&mut self) -> Option<String> {
        let length = self.count(1)?;
        String::from_utf8(self.take(length)?.to_vec()).ok()
    }
    fn flag(&mut self) -> Option<bool> {
        match self.byte()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
    fn maybe_text(&mut self) -> Option<Option<String>> {
        if self.flag()? {
            self.text().map(Some)
        } else {
            Some(None)
        }
    }
    fn maybe_number(&mut self) -> Option<Option<u64>> {
        if self.flag()? {
            self.number().map(Some)
        } else {
            Some(None)
        }
    }
}

pub fn decode(bytes: &[u8]) -> Result<Session, Refusal> {
    let Some(rest) = bytes.strip_prefix(MAGIC) else {
        return Err(Refusal::Unreadable);
    };
    let mut input = Reader { bytes: rest };
    let version = input
        .take(4)
        .map(|taken| u32::from_le_bytes(taken.try_into().expect("four bytes")))
        .ok_or(Refusal::Unreadable)?;
    if version == 0 {
        return Err(Refusal::Unreadable);
    }
    if version > VERSION {
        return Err(Refusal::Newer(version));
    }
    session(&mut input, version).ok_or(Refusal::Unreadable)
}

fn session(input: &mut Reader<'_>, version: u32) -> Option<Session> {
    let line = input.text()?;
    let caret = input.size()?;
    if !line.is_char_boundary(caret.min(line.len())) || caret > line.len() {
        return None;
    }
    let angle = match input.byte()? {
        0 => Angle::Radians,
        1 => Angle::Degrees,
        _ => return None,
    };
    let last_answer = input.maybe_number()?.map(f64::from_bits);
    let count = input.count(9)?;
    let mut definitions = Vec::with_capacity(count);
    for _ in 0..count {
        let name = input.text()?;
        let parameters = (0..input.count(8)?)
            .map(|_| input.text())
            .collect::<Option<Vec<_>>>()?;
        let body = read_expression(input)?;
        if !slots_in_place(&body, parameters.len()) {
            return None;
        }
        definitions.push(Definition {
            name,
            parameters,
            body,
        });
    }
    let mut tape = Tape::new();
    for _ in 0..input.count(19)? {
        let input_text = input.text()?;
        let answer = input.text()?;
        let mut display_answer = input.maybe_text()?;
        if let Some(note) = input.maybe_text()? {
            display_answer = Some(note);
        }
        let display_detail = input.maybe_text()?;
        let history_value = read_history_value(input)?;
        tape.push(Entry {
            input: input_text,
            answer,
            display_answer,
            display_message: None,
            display_detail,
            history_value,
        });
    }
    let follows = input.flag()?;
    let mut parts = [0.0; 4];
    for part in &mut parts {
        *part = f64::from_bits(input.number()?);
    }
    let view = Viewed {
        follows,
        scale: (parts[0], parts[1]),
        at: (parts[2], parts[3]),
        drawn_for: read_drawing(input)?,
    };
    let last_answer_expr = if version >= 2 {
        if input.flag()? {
            let expr = read_expression(input)?;
            if last_answer.is_none()
                || !slots_in_place(&expr, 0)
                || !expr.variables().is_empty()
                || expr.is_complex()
                || !crate::analysis::is_valid_symbolic_ans(&expr)
            {
                None
            } else {
                Some(expr)
            }
        } else {
            None
        }
    } else {
        None
    };
    if !input.bytes.is_empty() {
        return None;
    }
    Some(Session {
        line: Arc::from(line),
        caret,
        angle,
        last_answer,
        last_answer_expr,
        definitions: Arc::new(definitions),
        tape,
        view,
    })
}

fn read_history_value(input: &mut Reader<'_>) -> Option<Option<HistoryValue>> {
    Some(Some(match input.byte()? {
        0 => return Some(None),
        1 => HistoryValue::Real {
            bits: input.number()?,
            signature: input.maybe_text()?,
        },
        2 => HistoryValue::Complex {
            re: input.number()?,
            im: input.number()?,
            signature: input.maybe_text()?,
        },
        3 => HistoryValue::List(
            (0..input.count(16)?)
                .map(|_| {
                    Some(crate::complex::Complex::new(
                        f64::from_bits(input.number()?),
                        f64::from_bits(input.number()?),
                    ))
                })
                .collect::<Option<Vec<_>>>()?
                .into(),
        ),
        4 => {
            let quantity = input.number()?;
            let source = input.text()?;
            let target = input.text()?;
            let result = input.number()?;
            // The unit names are the conversion table's own; one this
            // Calculator no longer knows is not taken back.
            let Ok(crate::queries::Answer::Conversion { source, target, .. }) =
                crate::queries::convert("1", &source, &target)
            else {
                return None;
            };
            HistoryValue::Conversion {
                quantity,
                source,
                target,
                result,
            }
        }
        _ => return None,
    }))
}

/// One tree, written children first: built back on a stack of finished
/// subtrees, each node taking the ones it is made of off the top.
fn read_expression(input: &mut Reader<'_>) -> Option<Expr> {
    let nodes = input.count(1)?;
    let mut built: Vec<Expr> = Vec::new();
    for _ in 0..nodes {
        let node = match input.byte()? {
            0 => Expr::Number(f64::from_bits(input.number()?)),
            13 => {
                let value = f64::from_bits(input.number()?);
                let digits = input.text()?;
                let exp10 = i32::try_from(input.number()? as i64).ok()?;
                if !value.is_finite()
                    || value.is_sign_negative()
                    || digits.is_empty()
                    || digits.len() > 256
                    || !digits.bytes().all(|b| b.is_ascii_digit())
                    || digits.starts_with('0')
                    || digits.ends_with('0')
                    || exp10.unsigned_abs() > 10_000
                    || format!("{digits}e{exp10}")
                        .parse::<f64>()
                        .ok()
                        .is_none_or(|parsed| parsed.to_bits() != value.to_bits())
                {
                    return None;
                }
                Expr::Decimal {
                    value,
                    digits: digits.into_boxed_str(),
                    exp10,
                }
            }
            12 => Expr::Constant(read_constant(input)?),
            1 => Expr::Variable(read_var(input)?),
            2 => Expr::AngleUnit,
            3 => Expr::Imaginary,
            4 => Expr::Index(input.size()?),
            5 => {
                let kind = *SERIES.get(usize::from(input.byte()?))?;
                let slot = input.size()?;
                let to = Box::new(built.pop()?);
                let from = Box::new(built.pop()?);
                let term = Box::new(built.pop()?);
                Expr::Series {
                    kind,
                    slot,
                    term,
                    from,
                    to,
                }
            }
            6 => Expr::Negate(Box::new(built.pop()?)),
            7 => Expr::Factorial(Box::new(built.pop()?)),
            8 => {
                let tag = input.byte()?;
                let op = operator(tag, input.flag()?)?;
                let right = Box::new(built.pop()?);
                let left = Box::new(built.pop()?);
                Expr::Binary { op, left, right }
            }
            9 => {
                let function = *FUNCTIONS.get(usize::from(input.byte()?))?;
                let count = input.size()?;
                let start = built.len().checked_sub(count)?;
                let arguments = built.split_off(start);
                Expr::Call {
                    function,
                    arguments,
                }
            }
            tag @ (10 | 11) => {
                let motion = match (tag, if tag == 11 { input.byte()? } else { 0 }) {
                    (10, _) => crate::expr::Motion::Flow,
                    (_, 0) => crate::expr::Motion::Iterate,
                    (_, 1) => crate::expr::Motion::Escape,
                    _ => return None,
                };
                let slot = input.size()?;
                let names = (0..input.count(8)?)
                    .map(|_| input.text())
                    .collect::<Option<Vec<_>>>()?;
                let answers = input.size()?;
                let count = names.len();
                if count == 0 || count > crate::expr::MOST_FLOWING || !(1..=2).contains(&answers) {
                    return None;
                }
                let of = built.split_off(built.len().checked_sub(answers)?);
                let to = built.pop()?;
                let from = built.pop()?;
                let start = built.split_off(built.len().checked_sub(count)?);
                let rates = built.split_off(built.len().checked_sub(count)?);
                Expr::Flow(Box::new(crate::expr::Flow {
                    motion,
                    slot,
                    names,
                    rates,
                    start,
                    from,
                    to,
                    of,
                }))
            }
            _ => return None,
        };
        built.push(node);
    }
    if built.len() != 1 {
        return None;
    }
    built.pop()
}

/// Validates that every binder slot, slot index, and function arity in a decoded definition body is
/// well-scoped relative to `parameters`; malformed definitions would otherwise read missing slots
/// or shift slots below parameters at evaluation time.
fn slots_in_place(body: &Expr, parameters: usize) -> bool {
    let mut stack = vec![(body, parameters)];
    while let Some((node, depth)) = stack.pop() {
        match node {
            Expr::Index(slot) => {
                if *slot >= depth {
                    return false;
                }
            }
            Expr::Series {
                slot,
                term,
                from,
                to,
                ..
            } => {
                if *slot != depth {
                    return false;
                }
                stack.extend([(&**term, depth + 1), (&**from, depth), (&**to, depth)]);
            }
            Expr::Negate(inner) | Expr::Factorial(inner) => stack.push((inner, depth)),
            Expr::Binary { left, right, .. } => {
                stack.extend([(&**left, depth), (&**right, depth)]);
            }
            Expr::Call {
                function,
                arguments,
            } => {
                let (fewest, most) = function.arity();
                if arguments.len() < fewest || arguments.len() > most {
                    return false;
                }
                stack.extend(arguments.iter().map(|argument| (argument, depth)));
            }
            Expr::Flow(flow) => {
                if flow.slot != depth
                    || flow.names.is_empty()
                    || flow.names.len() > crate::expr::MOST_FLOWING
                    || flow.rates.len() != flow.names.len()
                    || flow.start.len() != flow.names.len()
                    || !(1..=2).contains(&flow.of.len())
                {
                    return false;
                }
                stack.extend(flow.bound_parts().map(|part| (part, depth + flow.bound())));
                stack.extend(flow.outer_parts().map(|part| (part, depth)));
            }
            Expr::Number(_)
            | Expr::Decimal { .. }
            | Expr::Constant(_)
            | Expr::Variable(_)
            | Expr::AngleUnit
            | Expr::Imaginary => {}
        }
    }
    true
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Receipt {
    Pending,
    Stored,
    /// Not written, in words for the person.
    Failed(String),
    /// Replaced before it was written, so it answers for nothing.
    Superseded,
}

pub trait Store {
    type Ticket: Copy + PartialEq + std::fmt::Debug;
    /// Hand `session` to the writer, to encode and write off the window's
    /// thread.
    fn submit(&mut self, session: Session) -> Self::Ticket;
    /// What became of the copy `ticket` named; a later copy never answers
    /// for an earlier one.
    fn receipt(&self, ticket: Self::Ticket) -> Receipt;
    fn clear(&mut self);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Closing<T> {
    /// Nobody asked to close, or the person went on typing.
    Open,
    /// The copy of content `revision` is being written; the window closes
    /// once it is, if nothing changed meanwhile.
    Writing { revision: Revision, ticket: T },
    /// The copy could not be written; the window stays open, saying why.
    /// Closing again tries again.
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Close,
    Stay,
}

pub struct Keeper<S: Store> {
    pub store: S,
    closing: Closing<S::Ticket>,
    /// The revision whose copy was last written whole.
    kept: Option<Revision>,
}

impl<S: Store> Keeper<S> {
    pub const fn new(store: S) -> Self {
        Self {
            store,
            closing: Closing::Open,
            kept: None,
        }
    }

    pub const fn closing(&self) -> &Closing<S::Ticket> {
        &self.closing
    }

    /// The person asked to close the window, holding content `revision`,
    /// which `session` copies. Nothing to keep closes at once; otherwise the
    /// copy is handed over and the window waits for it, taking keys meanwhile.
    pub fn close_requested(
        &mut self,
        revision: Revision,
        session: impl FnOnce() -> Session,
    ) -> Verdict {
        if let Closing::Writing {
            revision: writing, ..
        } = self.closing
        {
            if writing == revision {
                return Verdict::Stay;
            }
        }
        let session = session();
        if session.is_empty() {
            self.store.clear();
            self.closing = Closing::Open;
            return Verdict::Close;
        }
        let ticket = self.store.submit(session);
        self.closing = Closing::Writing { revision, ticket };
        Verdict::Stay
    }

    /// Best-effort flush on non-cancellable session end (e.g. logout): submits `revision` unless
    /// already written or in flight, without waiting; the writer finishes after windows exit as far
    /// as session teardown allows.
    pub fn session_ending(&mut self, revision: Revision, session: impl FnOnce() -> Session) {
        if self.kept == Some(revision)
            || matches!(self.closing, Closing::Writing { revision: writing, .. } if writing == revision)
        {
            return;
        }
        let session = session();
        if session.is_empty() {
            return;
        }
        let ticket = self.store.submit(session);
        self.closing = Closing::Writing { revision, ticket };
    }

    /// The session changed: a close waiting for its copy does not happen,
    /// though the copy is still written.
    #[cfg(test)]
    pub fn edited(&mut self) {
        if matches!(self.closing, Closing::Writing { .. }) {
            self.closing = Closing::Open;
        }
    }

    pub fn dismiss(&mut self) {
        if matches!(self.closing, Closing::Failed(_)) {
            self.closing = Closing::Open;
        }
    }

    /// See what became of the copy a close waits for, with the session now at
    /// content `revision`. Answers whether to close now, and whether anything
    /// on show changed.
    pub fn poll(&mut self, revision: Revision) -> (Verdict, bool) {
        let Closing::Writing {
            revision: writing,
            ticket,
        } = self.closing
        else {
            return (Verdict::Stay, false);
        };
        match self.store.receipt(ticket) {
            Receipt::Pending => (Verdict::Stay, false),
            Receipt::Stored if writing == revision => {
                self.closing = Closing::Open;
                self.kept = Some(writing);
                (Verdict::Close, true)
            }
            Receipt::Stored => {
                self.closing = Closing::Open;
                self.kept = Some(writing);
                (Verdict::Stay, true)
            }
            Receipt::Failed(reason) => {
                self.closing = Closing::Failed(reason);
                (Verdict::Stay, true)
            }
            // The copy a close waited for will never be answered: the close
            // does not happen, and closing again writes a fresh copy.
            Receipt::Superseded => {
                self.closing = Closing::Open;
                (Verdict::Stay, true)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::Arc;

    use super::{
        decode, encode, Closing, Keeper, Receipt, Refusal, Session, Store, Verdict, FUNCTIONS,
        MAGIC, SERIES, VERSION,
    };
    use crate::app::{type_in, App};
    use crate::eval::Angle;
    use crate::expr::{BinaryOp, Constant, Definition, Expr, Var};
    use crate::test_support::ast::{bin, call, fact, neg, num, series, var};
    use crate::test_support::{enter, plain_app, replace_type};

    fn session_with_def(name: &str, body: Expr) -> Session {
        let mut session = plain_app("").session();
        session.definitions = Arc::new(vec![Definition {
            name: name.to_owned(),
            parameters: vec!["t".to_owned()],
            body,
        }]);
        session
    }

    /// A session with a bit of everything: answers of every kind, a name
    /// that captured an `ANS` since moved on, notes, a list, a conversion,
    /// and an unfinished line nothing can work out.
    fn full_session() -> App {
        let mut app = plain_app("");
        for line in [
            "10",
            "a = ANS*2",
            "f(t) = a t^2 + sum(t^n, n, 0, 3)",
            "f(3)",
            "2=2",
            "x^2 = 4",
            "family(n, n, 1, 4)",
            "convert: 12 in to cm",
            "1 + 1e-15i",
            "0.1 + 0.2",
        ] {
            enter(&mut app, line);
        }
        app.act(crate::keypad::Action::Angle);
        type_in(&mut app, "sin(3) + (");
        app
    }

    #[test]
    fn a_whole_session_comes_back_exactly_as_it_was_kept() {
        let kept = full_session();
        let session = kept.session();
        assert!(!session.is_empty());
        let restored = decode(&encode(&session)).expect("it reads back");
        assert_eq!(restored.line, session.line);
        assert_eq!(restored.caret, session.caret);
        assert_eq!(restored.angle, Angle::Degrees);
        assert_eq!(
            restored.last_answer.map(f64::to_bits),
            session.last_answer.map(f64::to_bits)
        );
        assert_eq!(restored.definitions, session.definitions);
        assert_eq!(restored.tape.len(), session.tape.len());
        for (back, before) in restored.tape.iter().zip(session.tape.iter()) {
            assert_eq!(back.input, before.input);
            assert_eq!(back.answer, before.answer);
            assert_eq!(back.history_value, before.history_value);
            assert_eq!(
                back.shown_answer(),
                before.shown_answer(),
                "{}",
                before.input
            );
        }
        // Carried on with, it answers as the window that kept it did: `a`
        // still means what the ANS of its moment made it, not today's.
        let mut window = plain_app("");
        window.adopt(restored);
        assert_eq!(window.line.text(), "sin(3) + (");
        assert_eq!(window.angle, Angle::Degrees);
        replace_type(&mut window, "f(1) + a");
        assert_eq!(
            window.analysis.outcome,
            crate::analysis::Outcome::Value(20.0 + 4.0 + 20.0)
        );
        assert_eq!(window.history.len(), kept.history.len());
        replace_type(&mut window, "ANS");
        assert_eq!(
            window.analysis.outcome,
            crate::analysis::Outcome::Value(kept.last_answer.expect("a number"))
        );
    }

    /// Every kind of node, every function, series and operator, and numbers
    /// no text would keep exactly, each in a definition of one parameter.
    #[test]
    fn every_kind_of_tree_is_kept_bit_for_bit() {
        let mut parts = vec![
            num(f64::NAN),
            num(-0.0),
            num(f64::INFINITY),
            num(0.1 + 0.2),
            Expr::Constant(Constant::Pi),
            Expr::Constant(Constant::Tau),
            Expr::Constant(Constant::E),
            Expr::Constant(Constant::Phi),
            var(Var::X),
            var(Var::Y),
            Expr::AngleUnit,
            Expr::Imaginary,
            Expr::Index(0),
            neg(Expr::Index(0)),
            fact(num(5.0)),
        ];
        for op in [
            BinaryOp::Add,
            BinaryOp::Subtract,
            BinaryOp::Multiply,
            BinaryOp::Divide,
            BinaryOp::Power,
            BinaryOp::OddRootPower {
                odd_numerator: true,
            },
            BinaryOp::OddRootPower {
                odd_numerator: false,
            },
            BinaryOp::Remainder,
        ] {
            parts.push(bin(op, Expr::Index(0), num(2.0)));
        }
        for kind in SERIES {
            // The parameter is slot nought, so a series counts in slot one.
            parts.push(series(kind, 1, Expr::Index(1), Expr::Index(0), num(3.0)));
        }
        // A flow binds `t` and its names in the slots after the parameter's:
        // its rate and answers read them, where it starts and how long it
        // runs read the parameter.
        for (answers, motion) in [
            (1, crate::expr::Motion::Flow),
            (2, crate::expr::Motion::Flow),
            (1, crate::expr::Motion::Iterate),
            (1, crate::expr::Motion::Escape),
        ] {
            parts.push(Expr::Flow(Box::new(crate::expr::Flow {
                motion,
                slot: 1,
                names: vec!["p".to_owned(), "q".to_owned()],
                rates: vec![Expr::Index(3), neg(Expr::Index(2))],
                start: vec![Expr::Index(0), num(0.5)],
                from: num(0.0),
                to: Expr::Index(0),
                of: (0..answers).map(|name| Expr::Index(2 + name)).collect(),
            })));
        }
        for function in FUNCTIONS {
            let (fewest, most) = function.arity();
            for count in [fewest, most] {
                parts.push(call(function, (0..count).map(|_| Expr::Index(0)).collect()));
            }
        }
        let mut session = plain_app("").session();
        session.definitions = Arc::new(
            parts
                .into_iter()
                .enumerate()
                .map(|(index, body)| Definition {
                    name: format!("g{index}"),
                    parameters: vec!["t".to_owned()],
                    body,
                })
                .collect(),
        );
        let back = decode(&encode(&session)).expect("it reads back");
        assert_eq!(back.definitions.len(), session.definitions.len());
        for (kept, read) in session.definitions.iter().zip(back.definitions.iter()) {
            match (&kept.body, &read.body) {
                (Expr::Number(a), Expr::Number(b)) => assert_eq!(a.to_bits(), b.to_bits()),
                _ => assert_eq!(kept, read),
            }
        }
    }

    #[test]
    fn a_session_let_go_of_is_put_down_off_the_window_thread() {
        struct Watched(std::sync::mpsc::Sender<std::thread::ThreadId>);
        impl Drop for Watched {
            fn drop(&mut self) {
                let _ = self.0.send(std::thread::current().id());
            }
        }
        let (dropped, on) = std::sync::mpsc::channel();
        drop(super::Retiring::new(Watched(dropped)));
        seeddesk_app_storage::owned_work::finish_retirements_for_test();
        assert_ne!(on.recv().unwrap(), std::thread::current().id());
        // Taken back, it is the caller's and is not put down at all.
        let (dropped, on) = std::sync::mpsc::channel();
        let kept = super::Retiring::new(Watched(dropped)).take();
        seeddesk_app_storage::owned_work::finish_retirements_for_test();
        assert!(on.try_recv().is_err());
        drop(kept);
        assert_eq!(on.recv().unwrap(), std::thread::current().id());
    }

    /// A view the person zoomed and panned comes back where they left it,
    /// for the same kind of drawing; one that followed its drawing follows
    /// again.
    #[test]
    fn a_view_the_person_moved_comes_back_where_they_left_it() {
        use seeddesk_app_widgets::zoom_pan::ZoomPan;
        let mut kept = plain_app("x^2");
        kept.view = ZoomPan::new(crate::camera::SETUP).showing((8.0, 8.0), (1.0, 2.0));
        let session = decode(&encode(&kept.session())).expect("it reads back");
        assert!(!session.view.follows);
        let mut window = plain_app("");
        window.adopt(session);
        let placed = window.plot_view();
        assert_eq!(placed.scale(), (8.0, 8.0));
        assert_eq!(placed.at(), (1.0, 2.0));
        // Moving the view is a change a close waits for, as typing is.
        let before = window.session_revision();
        window.view = ZoomPan::new(crate::camera::SETUP).showing((4.0, 4.0), (1.0, 2.0));
        assert_ne!(window.session_revision(), before);
    }

    /// A definition Calculator could never have made is not taken back, so
    /// using its name never reaches a slot below its parameters.
    #[test]
    fn a_definition_with_a_misplaced_slot_or_a_wrong_count_of_values_is_refused() {
        let invalid = [
            // A series counting in the parameter's own slot.
            series(SERIES[0], 0, Expr::Index(1), num(0.0), num(3.0)),
            // A slot nothing around it counts in.
            Expr::Index(1),
            // A series's bounds cannot read the slot it counts in.
            series(SERIES[0], 1, Expr::Index(1), Expr::Index(1), num(3.0)),
            call(
                crate::expr::Function::Sin,
                vec![Expr::Index(0), Expr::Index(0)],
            ),
        ];
        for body in invalid {
            assert_eq!(
                decode(&encode(&session_with_def("h", body))),
                Err(Refusal::Unreadable)
            );
        }
    }

    #[test]
    fn a_tree_too_deep_for_recursion_is_kept_and_read_back() {
        let body = (0..200_000).fold(Expr::Index(0), |acc, _| neg(acc));
        let back = decode(&encode(&session_with_def("deep", body))).expect("it reads back");
        let mut depth = 0;
        let mut node = &back.definitions[0].body;
        while let Expr::Negate(inner) = node {
            depth += 1;
            node = inner;
        }
        assert_eq!(depth, 200_000);
        assert_eq!(*node, Expr::Index(0));
    }

    #[test]
    fn a_copy_from_a_newer_calculator_or_one_damaged_is_refused() {
        let bytes = encode(&full_session().session());
        let mut newer = bytes.clone();
        newer[MAGIC.len()..MAGIC.len() + 4].copy_from_slice(&(VERSION + 1).to_le_bytes());
        assert_eq!(decode(&newer), Err(Refusal::Newer(VERSION + 1)));
        assert_eq!(decode(b"something else"), Err(Refusal::Unreadable));
        for cut in [MAGIC.len() + 4, bytes.len() / 2, bytes.len() - 1] {
            assert_eq!(decode(&bytes[..cut]), Err(Refusal::Unreadable), "{cut}");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(decode(&longer), Err(Refusal::Unreadable));
        // A body naming a slot nothing binds is not taken back.
        assert_eq!(
            decode(&encode(&session_with_def("h", Expr::Index(3)))),
            Err(Refusal::Unreadable)
        );
    }

    #[derive(Default)]
    struct Scripted {
        submitted: Vec<Session>,
        answers: RefCell<Vec<Receipt>>,
        cleared: usize,
    }

    impl Store for Scripted {
        type Ticket = usize;
        fn submit(&mut self, session: Session) -> usize {
            self.submitted.push(session);
            self.answers.get_mut().push(Receipt::Pending);
            self.submitted.len() - 1
        }
        fn receipt(&self, ticket: usize) -> Receipt {
            self.answers.borrow()[ticket].clone()
        }
        fn clear(&mut self) {
            self.cleared += 1;
        }
    }

    struct ScriptedKeeper {
        app: App,
        keeper: Keeper<Scripted>,
    }

    impl ScriptedKeeper {
        fn new() -> Self {
            Self {
                app: plain_app(""),
                keeper: Keeper::new(Scripted::default()),
            }
        }
        fn close(&mut self) -> Verdict {
            self.keeper
                .close_requested(self.app.session_revision(), || self.app.session())
        }
        fn poll(&mut self) -> (Verdict, bool) {
            self.keeper.poll(self.app.session_revision())
        }
        fn ending(&mut self) {
            self.keeper
                .session_ending(self.app.session_revision(), || self.app.session());
        }
        fn answer(&mut self, ticket: usize, receipt: Receipt) {
            self.keeper.store.answers.get_mut()[ticket] = receipt;
        }
    }

    #[test]
    fn a_window_closes_only_once_the_copy_of_what_it_holds_is_written() {
        let mut s = ScriptedKeeper::new();
        assert_eq!(s.close(), Verdict::Close);
        assert_eq!(s.keeper.store.cleared, 1);
        assert!(s.keeper.store.submitted.is_empty());
        // Typed, still being worked out: the copy holds the line as typed.
        s.app.hold_work();
        type_in(&mut s.app, "2+");
        assert_eq!(s.close(), Verdict::Stay);
        assert_eq!(&*s.keeper.store.submitted[0].line, "2+");
        assert_eq!(s.poll(), (Verdict::Stay, false));
        // Asking again while it is written hands nothing over twice.
        assert_eq!(s.close(), Verdict::Stay);
        assert_eq!(s.keeper.store.submitted.len(), 1);
        s.answer(0, Receipt::Stored);
        assert_eq!(s.poll(), (Verdict::Close, true));
    }

    #[test]
    fn typing_while_the_copy_is_written_keeps_the_window_open() {
        let mut s = ScriptedKeeper::new();
        type_in(&mut s.app, "1+1");
        s.close();
        type_in(&mut s.app, "+1");
        s.keeper.edited();
        s.answer(0, Receipt::Stored);
        assert_eq!(s.poll(), (Verdict::Stay, false));
        assert_eq!(*s.keeper.closing(), Closing::Open);
        // A receipt for an earlier revision never closes a later one.
        s.close();
        type_in(&mut s.app, "+1");
        s.answer(1, Receipt::Stored);
        assert_eq!(s.poll(), (Verdict::Stay, true));
        s.close();
        assert_eq!(&*s.keeper.store.submitted[2].line, "1+1+1+1");
        s.answer(2, Receipt::Stored);
        assert_eq!(s.poll(), (Verdict::Close, true));
    }

    #[test]
    fn a_session_ending_hands_over_what_is_not_kept_yet_and_waits_for_nothing() {
        let mut s = ScriptedKeeper::new();
        s.ending();
        assert!(s.keeper.store.submitted.is_empty(), "nothing to keep");
        enter(&mut s.app, "6*7");
        s.close();
        s.answer(0, Receipt::Stored);
        assert_eq!(s.poll(), (Verdict::Close, true));
        s.ending();
        assert_eq!(s.keeper.store.submitted.len(), 1, "already kept");
        type_in(&mut s.app, "+1");
        s.ending();
        assert_eq!(s.keeper.store.submitted.len(), 2);
        assert_eq!(&*s.keeper.store.submitted[1].line, "+1");
    }

    #[test]
    fn a_copy_that_cannot_be_written_keeps_the_window_and_closing_again_retries() {
        let mut s = ScriptedKeeper::new();
        enter(&mut s.app, "6*7");
        s.close();
        s.answer(0, Receipt::Failed("The disk is full.".to_owned()));
        assert_eq!(s.poll(), (Verdict::Stay, true));
        assert_eq!(
            *s.keeper.closing(),
            Closing::Failed("The disk is full.".to_owned())
        );
        assert_eq!(s.poll(), (Verdict::Stay, false));
        assert_eq!(s.close(), Verdict::Stay);
        assert_eq!(s.keeper.store.submitted.len(), 2, "retried");
        assert_eq!(s.keeper.store.submitted[1].tape.len(), 1);
        s.answer(1, Receipt::Stored);
        assert_eq!(s.poll(), (Verdict::Close, true));
    }

    #[test]
    fn symbolic_last_answer_round_trips_and_v1_sessions_still_decode() {
        let mut app = plain_app("");
        enter(&mut app, "sqrt(2)");
        assert!(app.last_answer_expr.is_some());
        let encoded = encode(&app.session());
        let decoded = decode(&encoded).expect("v2 session decodes");
        assert_eq!(decoded.last_answer_expr, app.last_answer_expr);

        let mut restored = plain_app("");
        restored.adopt(decoded);
        replace_type(&mut restored, "ANS^2 = 2");
        assert_eq!(
            restored.analysis.outcome,
            crate::analysis::Outcome::Truth(crate::analysis::Truth::True)
        );

        // Exact decimal literals (Expr::Decimal) also round-trip via symbolic ANS.
        let mut dec_app = plain_app("");
        enter(&mut dec_app, "18446744073709551616");
        let dec_decoded = decode(&encode(&dec_app.session())).expect("decimal session decodes");
        assert_eq!(dec_decoded.last_answer_expr, dec_app.last_answer_expr);
        let mut dec_restored = plain_app("");
        dec_restored.adopt(dec_decoded);
        replace_type(&mut dec_restored, "ANS = 2^64");
        assert_eq!(
            dec_restored.analysis.outcome,
            crate::analysis::Outcome::Truth(crate::analysis::Truth::True)
        );
        replace_type(&mut dec_restored, "ANS = 18446744073709552000");
        assert_eq!(
            dec_restored.analysis.outcome,
            crate::analysis::Outcome::Truth(crate::analysis::Truth::False)
        );

        // A v1 payload (without the trailing symbolic ANS flag/expression) must still decode.
        let mut v1_source = plain_app("");
        enter(&mut v1_source, "2+2");
        assert!(v1_source.last_answer_expr.is_none());
        let mut v1_bytes = encode(&v1_source.session());
        // Rewrite version header to 1 and strip the final 0 byte for last_answer_expr = None.
        v1_bytes[MAGIC.len()..MAGIC.len() + 4].copy_from_slice(&1_u32.to_le_bytes());
        assert_eq!(v1_bytes.pop(), Some(0));
        let v1_decoded = decode(&v1_bytes).expect("v1 session still decodes");
        assert_eq!(v1_decoded.last_answer, Some(4.0));
        assert_eq!(v1_decoded.last_answer_expr, None);

        // An inadmissible symbolic ANS (e.g. containing zeta) degrades to None instead of losing the session.
        let mut session = app.session();
        session.last_answer_expr = Some(crate::expr::Expr::Call {
            function: crate::expr::Function::Zeta,
            arguments: vec![crate::expr::Expr::Number(3.0)],
        });
        let encoded_bad_ans = encode(&session);
        let degraded = decode(&encoded_bad_ans).expect("session still decodes");
        assert_eq!(degraded.last_answer, session.last_answer);
        assert_eq!(degraded.last_answer_expr, None);

        // Iter-5 N1: crafted Expr::Decimal with exp10 = i32::MIN must be rejected without panic.
        let mut crafted = app.session();
        crafted.last_answer_expr = Some(crate::expr::Expr::Decimal {
            value: 0.0,
            digits: "1".into(),
            exp10: i32::MIN,
        });
        let encoded_min_exp = encode(&crafted);
        assert!(
            decode(&encoded_min_exp).is_err(),
            "crafted i32::MIN decimal exponent must be refused"
        );
    }
}
