//! Shared `#[cfg(test)]` harnesses, fixtures, and assertion helpers for
//! Calculator's unit tests.

use std::ops::Range;
use std::sync::mpsc;

use seeddesk_app_services::regional::{self, Preferences, Region};
use seeddesk_app_window::shell::{test::TestWindow, Window};
use seeddesk_ui::appearance::{self, Snapshot};

use crate::analysis::Analysis;
use crate::app::{type_in, App, Key};
use crate::canvas::Canvas;
use crate::complex::Complex;
use crate::eval::{self, Angle, Point};
use crate::expr::{
    self, parse, BinaryOp, Definition, Expr, Function, Line, Series, Statement, Var,
};
use crate::geom::Rect;
use crate::keypad::{self, Action};
use crate::text::Text;
use crate::{exact, plot, theme, Calculator};

pub(crate) fn text() -> Text {
    Text::new().expect("the compiled-in font parses")
}

pub(crate) fn plain_app(input: &str) -> App {
    let mut app = App::new(text());
    if !input.is_empty() {
        type_in(&mut app, input);
    }
    app
}

pub(crate) fn sized_app(width: i32, height: i32, input: &str) -> App {
    let mut app = App::new(text());
    app.resized(width, height);
    if !input.is_empty() {
        type_in(&mut app, input);
    }
    app
}

pub(crate) fn app() -> App {
    sized_app(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, "")
}

pub(crate) fn typing(input: &str) -> App {
    sized_app(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, input)
}

pub(crate) fn enter(app: &mut App, line: &str) {
    type_in(app, line);
    app.key(Key::Enter);
}

pub(crate) fn replace_type(app: &mut App, line: &str) {
    app.line.select_all();
    type_in(app, line);
}

pub(crate) fn record_numbers(app: &mut App, range: Range<usize>) {
    for n in range {
        replace_type(app, &n.to_string());
        app.record();
    }
}

pub(crate) fn centre(area: Rect) -> (f64, f64) {
    (
        f64::from(area.x + area.width / 2),
        f64::from(area.y + area.height / 2),
    )
}

pub(crate) fn move_to_centre(app: &mut App, area: Rect) {
    let (x, y) = centre(area);
    app.pointer_moved(x, y);
}

pub(crate) fn click_at(app: &mut App, x: f64, y: f64) {
    app.pointer_moved(x, y);
    app.press();
    app.release();
}

pub(crate) fn click_centre(app: &mut App, area: Rect) {
    let (x, y) = centre(area);
    click_at(app, x, y);
}

#[track_caller]
pub(crate) fn key_index(action: Action) -> usize {
    keypad::KEYS
        .iter()
        .position(|key| key.action == action)
        .expect("the keypad has this key")
}

pub(crate) fn count_bytes_where(
    bytes: &[u8],
    width: i32,
    height: i32,
    area: Rect,
    mut keep: impl FnMut(u32) -> bool,
) -> usize {
    (area.y.max(0)..area.bottom().min(height))
        .flat_map(|y| (area.x.max(0)..area.right().min(width)).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let at = ((y * width + x) * 4) as usize;
            keep(u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()))
        })
        .count()
}

/// Off-screen BGRA pixel buffer with convenience queries for painting tests.
pub(crate) struct Surface {
    pub(crate) bytes: Vec<u8>,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

impl Surface {
    pub(crate) fn new(width: i32, height: i32) -> Self {
        Self {
            bytes: vec![0; (width * height * 4) as usize],
            width,
            height,
        }
    }

    pub(crate) fn for_app(app: &App) -> Self {
        Self::new(app.width, app.height)
    }

    pub(crate) fn painted(app: &App) -> Self {
        let mut surface = Self::for_app(app);
        surface.paint_app(app);
        surface
    }

    pub(crate) fn canvas(&mut self) -> Canvas<'_> {
        Canvas::new(&mut self.bytes, self.width, self.height, 1)
    }

    pub(crate) fn paint_app(&mut self, app: &App) -> bool {
        let mut canvas = self.canvas();
        crate::paint::frame(&mut canvas, app, None)
    }

    pub(crate) fn pixel(&self, x: i32, y: i32) -> u32 {
        let at = ((y * self.width + x) * 4) as usize;
        u32::from_le_bytes(self.bytes[at..at + 4].try_into().unwrap())
    }

    pub(crate) fn has_colour(&self, colour: u32) -> bool {
        let target = colour.to_le_bytes();
        self.bytes.chunks_exact(4).any(|p| p == target)
    }

    pub(crate) fn count_in(&self, area: Rect, colour: u32) -> usize {
        count_bytes_where(&self.bytes, self.width, self.height, area, |c| c == colour)
    }

    pub(crate) fn count_other_in(&self, area: Rect, background: u32) -> usize {
        count_bytes_where(&self.bytes, self.width, self.height, area, |c| {
            c != background
        })
    }

    pub(crate) fn count(&self, colour: u32) -> usize {
        self.count_in(Rect::new(0, 0, self.width, self.height), colour)
    }

    pub(crate) fn has_near(&self, x: i32, y: i32, radius: i32, colour: u32) -> bool {
        let x0 = (x - radius).max(0);
        let x1 = (x + radius).min(self.width - 1);
        let y0 = (y - radius).max(0);
        let y1 = (y + radius).min(self.height - 1);
        (y0..=y1).any(|py| (x0..=x1).any(|px| self.pixel(px, py) == colour))
    }
}

pub(crate) fn plot_view(app: &App) -> plot::View<'_> {
    plot::View {
        area: app.layout().stage,
        analysis: &app.analysis,
        placed: app.plot_view(),
        pointer: app.pointer,
        backdrop: &app.backdrop,
        serial: app.analysis_revision,
        deadline: None,
        along: app.along,
    }
}

pub(crate) fn calculator(app: App, recovery: crate::session::Recovery) -> Calculator {
    Calculator {
        app,
        card: crate::preparation::Card::unavailable(),
        interface: Vec::new(),
        interface_over_card: false,
        refining: false,
        recovery,
        copier: crate::copying::Copier::inline(),
    }
}

pub(crate) fn test_window_with(
    app: App,
    window: Window,
    recovery: crate::session::Recovery,
) -> TestWindow<Calculator> {
    TestWindow::open(seeddesk_app_ui::this_application!(), window, |_, _| {
        calculator(app, recovery)
    })
}

pub(crate) fn test_window(app: App) -> TestWindow<Calculator> {
    test_window_with(
        app,
        Window::new("Calculator", theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT),
        crate::session::Recovery::none(),
    )
}

pub(crate) fn wake_channel() -> (
    impl Fn() + Clone + Send + Sync + 'static,
    mpsc::Receiver<()>,
) {
    let (tx, rx) = mpsc::channel();
    (
        move || {
            let _ = tx.send(());
        },
        rx,
    )
}

pub(crate) fn with_region<R>(region: Region, body: impl FnOnce() -> R) -> R {
    let preferences = Preferences {
        region: Some(region),
        ..Preferences::default()
    };
    regional::with_preferences(&preferences, body)
}

pub(crate) fn with_all_regions(mut body: impl FnMut(Region)) {
    for region in Region::ALL {
        with_region(region, || body(region));
    }
}

/// Restores global appearance on drop, even if a test unwinds.
pub(crate) struct RestoreAppearance(Snapshot);

impl RestoreAppearance {
    pub(crate) fn capture() -> Self {
        Self(appearance::current())
    }
}

impl Drop for RestoreAppearance {
    fn drop(&mut self) {
        appearance::adopt(self.0.clone());
    }
}

#[track_caller]
pub(crate) fn parse_stmt(input: &str) -> Statement {
    parse(input, None).unwrap_or_else(|error| panic!("{input:?} did not read: {}", error.message))
}

#[track_caller]
pub(crate) fn parse_expr(input: &str) -> Expr {
    parse_stmt(input).left
}

#[track_caller]
pub(crate) fn define(input: &str, definitions: &[Definition]) -> Definition {
    match expr::read_line(input, None, definitions) {
        Ok(Line::Definition(definition)) => definition,
        other => panic!("{input:?} was not read as a definition: {other:?}"),
    }
}

#[track_caller]
pub(crate) fn define_all(inputs: &[&str]) -> Vec<Definition> {
    let mut definitions = Vec::new();
    for &input in inputs {
        let definition = Analysis::after(None, input, Angle::Radians, &definitions)
            .definition
            .unwrap_or_else(|| panic!("{input:?} is a definition"));
        definitions.push(definition);
    }
    definitions
}

#[track_caller]
pub(crate) fn parse_using(input: &str, definitions: &[Definition]) -> Expr {
    match expr::read_line(input, None, definitions) {
        Ok(Line::Statement(statement)) => statement.left,
        other => panic!("{input:?} was not read as a calculation: {other:?}"),
    }
}

pub(crate) fn analyse(input: &str) -> Analysis {
    Analysis::of(input, Angle::Radians)
}

#[track_caller]
pub(crate) fn eval_in(input: &str, angle: Angle) -> f64 {
    eval::evaluate(&parse_expr(input), Point::ORIGIN, angle)
}

#[track_caller]
pub(crate) fn eval_rad(input: &str) -> f64 {
    eval_in(input, Angle::Radians)
}

#[track_caller]
pub(crate) fn eval_at(input: &str, x: f64, y: f64) -> f64 {
    eval::evaluate(&parse_expr(input), Point::at(x, y), Angle::Radians)
}

#[track_caller]
pub(crate) fn exact_in(input: &str, angle: Angle) -> f64 {
    exact::value(&parse_expr(input), angle)
}

#[track_caller]
pub(crate) fn exact_rad(input: &str) -> f64 {
    exact_in(input, Angle::Radians)
}

#[track_caller]
pub(crate) fn eval_complex_in(input: &str, angle: Angle, terms: u64) -> Complex {
    crate::complex::evaluate(&parse_expr(input), Point::ORIGIN, angle, terms)
}

#[track_caller]
pub(crate) fn eval_complex(input: &str) -> Complex {
    eval_complex_in(input, Angle::Radians, 1_000_000)
}

pub(crate) fn c(re: f64, im: f64) -> Complex {
    Complex::new(re, im)
}

pub(crate) fn close_within(actual: f64, expected: f64, tol: f64) -> bool {
    (actual - expected).abs() <= tol * expected.abs().max(1.0)
}

#[track_caller]
pub(crate) fn assert_near(actual: f64, expected: f64, tol: f64) {
    assert!(
        (actual - expected).abs() < tol,
        "{actual} != {expected} (tol {tol})"
    );
}

#[track_caller]
pub(crate) fn assert_rel_le(actual: f64, expected: f64, tol: f64) {
    assert!(
        actual.is_finite() && (actual / expected - 1.0).abs() <= tol,
        "{actual} instead of {expected} (rel tol {tol})"
    );
}

#[track_caller]
pub(crate) fn assert_rel_lt(actual: f64, expected: f64, tol: f64) {
    assert!(
        actual.is_finite() && (actual / expected - 1.0).abs() < tol,
        "{actual} instead of {expected} (rel tol {tol})"
    );
}

pub(crate) fn nested_unary_postfix(
    open: &str,
    base: &str,
    depth: usize,
    post: &str,
    count: usize,
) -> String {
    format!(
        "{}{base}{}{}",
        open.repeat(depth),
        ")".repeat(depth),
        post.repeat(count)
    )
}

pub(crate) mod ast {
    use super::{BinaryOp, Expr, Function, Series, Var};

    pub(crate) fn num(value: f64) -> Expr {
        Expr::Number(value)
    }

    pub(crate) fn var(var: Var) -> Expr {
        Expr::Variable(var)
    }

    pub(crate) fn neg(inner: Expr) -> Expr {
        Expr::Negate(Box::new(inner))
    }

    pub(crate) fn fact(inner: Expr) -> Expr {
        Expr::Factorial(Box::new(inner))
    }

    pub(crate) fn bin(op: BinaryOp, left: Expr, right: Expr) -> Expr {
        Expr::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
        }
    }

    pub(crate) fn add(left: Expr, right: Expr) -> Expr {
        bin(BinaryOp::Add, left, right)
    }

    pub(crate) fn sub(left: Expr, right: Expr) -> Expr {
        bin(BinaryOp::Subtract, left, right)
    }

    pub(crate) fn mul(left: Expr, right: Expr) -> Expr {
        bin(BinaryOp::Multiply, left, right)
    }

    pub(crate) fn div(left: Expr, right: Expr) -> Expr {
        bin(BinaryOp::Divide, left, right)
    }

    pub(crate) fn pow(left: Expr, right: Expr) -> Expr {
        bin(BinaryOp::Power, left, right)
    }

    pub(crate) fn call(function: Function, arguments: Vec<Expr>) -> Expr {
        Expr::Call {
            function,
            arguments,
        }
    }

    pub(crate) fn call1(function: Function, arg: Expr) -> Expr {
        call(function, vec![arg])
    }

    pub(crate) fn series(kind: Series, slot: usize, term: Expr, from: Expr, to: Expr) -> Expr {
        Expr::Series {
            kind,
            slot,
            term: Box::new(term),
            from: Box::new(from),
            to: Box::new(to),
        }
    }
}

#[track_caller]
pub(crate) fn assert_cancelled<R>(permits: usize, work: impl FnOnce() -> R) {
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::work::with_checkpoints(permits, || {
            let _ = work();
        });
    }))
    .expect_err("expected checkpoint cancellation");
    assert!(panic.is::<crate::work::Cancelled>());
}
