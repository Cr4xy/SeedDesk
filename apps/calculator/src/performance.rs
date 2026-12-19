//! Calculator's opt-in performance workloads.
//!
//! The frame-stall record catches this window at about 25 ms of `raster` per
//! frame, which is three or four refreshes of the displays it is drawn on, and
//! says the whole of that cost is computation. So what is measured here is
//! [`paint::frame`](crate::paint::frame) over a real buffer, at the output
//! scale a high-resolution screen asks for, in the two states this window is
//! in: a keypad, which is two dozen rounded keys, and a plot, which is a field
//! of colour with a curve over it.
//!
//! A picture of the whole plane costs far more than a frame: the escape of a
//! Julia set asks hundreds of steps at every one of four points a pixel. That
//! is measured whole, worked out to its finest by the processor, and drawn by
//! the graphics card ([`crate::gpu`]) — whatever card the run finds, which
//! the measurement names — and read back.
//!
//! Numeric workloads separately measure CPU complex Hypot, reflected zeta
//! and long complex sums, with expression parsing outside the timed work.
//!
//! Nothing here runs in the app's ordinary gate: every workload is
//! `#[ignore]`d, and `cargo test` selects none of them without `--ignored`.
//! Run one through the repository harness, which owns the deadline, the
//! scales and the report:
//!
//! ```sh
//! python3 scripts/performance.py list calculator
//! python3 scripts/performance.py run --select calculator --scales 1 4 16
//! ```
//!
//! `docs/agents/reference/PERFORMANCE_HARNESS.md` explains what a measurement means.

use std::hint::black_box;

use seeddesk_app_ui::performance;

use crate::app::App;
use crate::camera::SETUP;
use crate::canvas::Canvas;
use crate::complex::{self, Complex};
use crate::eval::{Angle, Point, ANSWER_TERMS};
use crate::expr::{self, Expr};
use crate::geom::Rect;
use crate::paint;
use crate::text::Text;
use crate::theme;

/// How many buffer pixels one logical pixel is. Two is what a 4K screen at
/// 200% asks for, and it is what makes these numbers comparable with the
/// recorded ones: a frame's cost is in the pixels it writes.
const SCALE: i32 = 2;

/// Returns logical window size with `performance::scale()` applied to area (`sides = sqrt(scale)`),
/// matching rasterizer buffer-pixel cost.
fn window() -> (i32, i32) {
    let sides = (performance::scale() as f64).sqrt();
    (
        (f64::from(theme::INITIAL_WIDTH) * sides) as i32,
        (f64::from(theme::INITIAL_HEIGHT) * sides) as i32,
    )
}

fn typed(line: &str) -> (App, i32, i32) {
    let (width, height) = window();
    let mut app = App::new(Text::new().expect("the compiled-in font parses"));
    app.set_scale(SCALE);
    app.resized(width, height);
    crate::app::type_in(&mut app, line);
    (app, width * SCALE, height * SCALE)
}

fn buffer(width: i32, height: i32) -> Vec<u8> {
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    vec![0; pixels * 4]
}

/// Every pixel of the keypad window painted again, which is what this window
/// costs on every key it is given.
#[test]
#[ignore = "opt-in performance workload"]
fn redraw_the_keypad() {
    let (app, width, height) = typed("12*34+56");
    assert!(!app.shows_plot(), "a sum is not a drawing");
    let mut bytes = buffer(width, height);
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            paint::frame(&mut canvas, &app, None);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}

/// The same window drawing a curve, which is the state a pointer moving over
/// the plot repaints on every motion event.
#[test]
#[ignore = "opt-in performance workload"]
fn redraw_a_plotted_curve() {
    let (app, width, height) = typed("y=sin(x)*x");
    assert!(app.shows_plot(), "an equation in x and y is a drawing");
    let mut bytes = buffer(width, height);
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            paint::frame(&mut canvas, &app, None);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}

/// A Lorenz attractor turned a little and painted again, which is what every
/// motion of a drag over a curve through space repaints: its points are
/// worked out once with the line, so a frame is their projection and strokes.
#[test]
#[ignore = "opt-in performance workload"]
fn turn_a_curve_through_space() {
    let (mut app, width, height) = typed("(10(y - x), x(28 - z) - y, xy - 8z/3), (1, 1, 1)");
    assert!(
        app.in_space(),
        "a point in x, y and z is a curve through space"
    );
    let target = app.orbit.target;
    app.orbit.take((0.0, 0.0), true, target);
    let mut bytes = buffer(width, height);
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    performance::measure(
        || {
            app.orbit.turn((3.0, 1.0));
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            paint::frame(&mut canvas, &app, None);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}

/// The rounded boxes on their own: a keypad's worth of them, which is what a
/// window full of buttons is made of.
#[test]
#[ignore = "opt-in performance workload"]
fn fill_a_keypads_worth_of_rounded_boxes() {
    let (width, height) = window();
    let (width, height) = (width * SCALE, height * SCALE);
    let mut bytes = buffer(width, height);
    let across = width / SCALE / 5;
    let down = height / SCALE / 6;
    let mut colour = 0xff26_2c36; // theme-ratchet: content
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            colour ^= 1;
            for row in 0..6 {
                for column in 0..5 {
                    canvas.fill_rounded(
                        Rect::new(column * across, row * down, across - 6, down - 6),
                        theme::role_key_radius(),
                        colour,
                    );
                }
            }
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        usize::try_from(width * height).expect("a window of a sane size"),
    );
}

const JULIA: &str = "escape(w^2 - 0.8 + 0.156i, w, z, 300)";

fn plot_pixels(app: &App) -> usize {
    let stage = app.layout().stage;
    usize::try_from(stage.width * stage.height * SCALE * SCALE).expect("a plot of a sane size")
}

/// A family of two million points of the plane, drawn as a cloud of blocks
/// one device pixel each, painted again as every frame paints it while the
/// cloud is on show. The cloud is worked out before anything is measured.
#[test]
#[ignore = "opt-in performance workload"]
fn redraw_a_dense_point_cloud() {
    let (app, width, height) = typed("family(sqrt(n)*exp(i*n), n, 1, 2000000)");
    assert_eq!(
        app.analysis.drawing(),
        Some(crate::analysis::Drawing::Cloud)
    );
    let mut bytes = buffer(width, height);
    {
        let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
        paint::frame(&mut canvas, &app, None);
    }
    assert!(
        app.backdrop.scene_key().is_some(),
        "the cloud was worked out before it is painted again"
    );
    let pixels = plot_pixels(&app);
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            paint::frame(&mut canvas, &app, None);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}

/// One picture of an escape worked out by the processor, from nothing to its
/// finest level, as the window works it out a slice at a time.
#[test]
#[ignore = "opt-in performance workload"]
fn work_out_an_escape_picture() {
    let (app, width, height) = typed(JULIA);
    assert!(app.shows_plot(), "an escape is a drawing");
    let mut bytes = buffer(width, height);
    let pixels = plot_pixels(&app);
    let mut app = app;
    performance::measure(
        || {
            // Nothing kept from the run before.
            app.backdrop = crate::plot::Backdrop::default();
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            paint::frame(&mut canvas, &app, None);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}

/// The same picture drawn by the graphics card and read back: every pass of
/// it, as many frames as its work takes. The view moves a little each time,
/// so nothing worked out before is kept.
#[test]
#[ignore = "opt-in performance workload"]
fn work_out_an_escape_picture_on_the_card() {
    let (mut app, width, height) = typed(JULIA);
    let mut renderer = match crate::gpu::Renderer::for_test() {
        Ok(renderer) => renderer,
        Err(trouble) => panic!("no Vulkan device to measure the card with: {trouble}"),
    };
    eprintln!("drawn by {}", renderer.description());
    let mut bytes = buffer(width, height);
    let pixels = plot_pixels(&app);
    let size = (
        u32::try_from(width).expect("a width"),
        u32::try_from(height).expect("a height"),
    );
    let stride = usize::try_from(width).expect("a width") * 4;
    let start = app.plot_view();
    let mut nudge = 0.0;
    performance::measure(
        || {
            nudge += 1e-9;
            app.view = seeddesk_app_widgets::zoom_pan::ZoomPan::new(SETUP)
                .showing(start.scale(), (start.at().0 + nudge, start.at().1));
            assert!(renderer.plan(&app, SCALE), "the card draws an escape");
            app.backdrop.draw_on_card(true);
            paint::prepare_plot(&app, SCALE, None);
            while renderer
                .present(
                    size,
                    app.backdrop.magnitude(),
                    None,
                    Some(seeddesk_app_gpu::SharedMemory::new(&mut bytes, stride)),
                )
                .expect("the card draws a frame")
            {}
            u64::from(bytes[bytes.len() / 2])
        },
        pixels,
    );
}

/// Parse before measuring: these workloads measure production numeric work,
/// including expression dispatch, rather than typing or tree construction.
fn numeric_expression(input: &str) -> Expr {
    expr::parse(input, None)
        .expect("the numeric workload parses")
        .left
}

fn complex_sample(expression: &Expr, at: Point) -> Complex {
    black_box(complex::evaluate(
        black_box(expression),
        black_box(at),
        black_box(Angle::Radians),
        black_box(ANSWER_TERMS),
    ))
}

fn numeric_hash(hash: u64, value: Complex) -> u64 {
    hash.rotate_left(11)
        ^ value.re.to_bits().wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ value.im.to_bits()
}

fn measure_complex_samples(expression: &Expr, points: &[Point]) {
    performance::measure(
        || {
            black_box(points).iter().fold(0, |hash, &at| {
                numeric_hash(hash, complex_sample(expression, at))
            })
        },
        points.len(),
    );
}

/// Ordinary nonzero complex operands exercise the shared finite short-product
/// kernel through the same dispatcher that samples a plotted expression.
#[test]
#[ignore = "opt-in performance workload"]
fn evaluate_complex_hypot() {
    let expression = numeric_expression("hypot(z, 3-2i)");
    let points: Vec<_> = (0..16 * performance::scale())
        .map(|sample| Point::at(0.25 + sample as f64 / 64.0, 0.5))
        .collect();
    for &at in &points {
        let value = complex_sample(&expression, at);
        let radicand = Complex::new(at.x, at.y)
            .times(Complex::new(at.x, at.y))
            .plus(Complex::new(3.0, -2.0).times(Complex::new(3.0, -2.0)));
        assert!(value.re.is_finite() && value.im.is_finite());
        assert!(value.times(value).minus(radicand).norm() < 1e-12 * radicand.norm());
    }
    measure_complex_samples(&expression, &points);
}

/// The individual squares overflow, but their real parts cancel and the
/// surviving cross terms are exactly four times i, with either sign.
#[test]
#[ignore = "opt-in performance workload"]
fn evaluate_cancelling_complex_hypot() {
    let expression = numeric_expression("hypot(z, y+i*x)");
    let high = 2.0_f64.powi(1000);
    let tiny = 2.0_f64.powi(-1000);
    let points: Vec<_> = (0..16 * performance::scale())
        .map(|sample| {
            Point::at(
                if sample & 1 == 0 { high } else { -high },
                if sample & 2 == 0 { tiny } else { -tiny },
            )
        })
        .collect();
    for &at in &points {
        let value = complex_sample(&expression, at);
        let expected = std::f64::consts::SQRT_2;
        assert!((value.re - expected).abs() < 1e-14);
        assert!((value.im - expected.copysign(at.x * at.y)).abs() < 1e-14);
    }
    measure_complex_samples(&expression, &points);
}

/// Keep the exact zero-operand route visible separately from the general
/// kernel, including both sides of the principal square root's cut.
#[test]
#[ignore = "opt-in performance workload"]
fn evaluate_zero_operand_complex_hypot() {
    let expression = numeric_expression("hypot(z, 0)");
    let points: Vec<_> = (0..16 * performance::scale())
        .map(|sample| {
            let real = 0.25 + sample as f64 / 64.0;
            Point::at(if sample & 1 == 0 { real } else { -real }, 0.5)
        })
        .collect();
    for &at in &points {
        let input = Complex::new(at.x, at.y);
        let expected = if at.x < 0.0 { input.negated() } else { input };
        assert_eq!(complex_sample(&expression, at), expected);
    }
    measure_complex_samples(&expression, &points);
}

fn zeta_sample(at: Complex) -> Complex {
    let mut terms = ANSWER_TERMS;
    black_box(crate::zeta::zeta(black_box(at), black_box(&mut terms)))
}

/// One scalar reflection repeated at each scale; the fixture is fixed so
/// scale changes the number of evaluations, rather than the function's input.
#[test]
#[ignore = "opt-in performance workload"]
fn evaluate_zeta_on_the_negative_real_axis() {
    let at = Complex::real(-7.5);
    let value = zeta_sample(at);
    assert!(value.is_real() && value.re.is_finite() && value.re != 0.0);
    let samples = 16 * performance::scale();
    performance::measure(
        || (0..samples).fold(0, |hash, _| numeric_hash(hash, zeta_sample(at))),
        samples,
    );
}

/// Negative real parts and large imaginary parts require the reflection
/// factors to be combined before exponentiation. This is CPU evaluation;
/// it measures neither generated shader execution nor register pressure.
#[test]
#[ignore = "opt-in performance workload"]
fn evaluate_zeta_reflection_sweep() {
    let points: Vec<_> = (0..4 * performance::scale())
        .map(|sample| {
            let real = [-0.5, -1.5, -4.5, -20.5][sample % 4];
            let imaginary = 480.0 + sample as f64 * 4.0;
            Complex::new(
                real,
                if sample & 1 == 0 {
                    imaginary
                } else {
                    -imaginary
                },
            )
        })
        .collect();
    for &at in &points {
        let value = zeta_sample(at);
        assert!(value.re.is_finite() && value.im.is_finite());
        assert!(value.norm() > 0.0);
    }
    performance::measure(
        || {
            black_box(&points)
                .iter()
                .fold(0, |hash, &at| numeric_hash(hash, zeta_sample(at)))
        },
        points.len(),
    );
}

/// A long sum with the simplest complex term makes the added compensation
/// cost visible without hiding it behind trigonometry or tree construction.
#[test]
#[ignore = "opt-in performance workload"]
fn sum_simple_complex_terms() {
    let terms = 1024 * performance::scale();
    let expression = numeric_expression(&format!("sum(z,n,1,{terms})"));
    let at = Point::at(0.25, 0.5);
    assert_eq!(
        complex_sample(&expression, at),
        Complex::new(terms as f64 * 0.25, terms as f64 * 0.5),
    );
    performance::measure(|| numeric_hash(0, complex_sample(&expression, at)), terms);
}

/// Both components of this alternating harmonic sum cancel repeatedly.
/// Its even partial sum lies within one term of minus log two.
#[test]
#[ignore = "opt-in performance workload"]
fn sum_cancelling_complex_terms() {
    let terms = 1024 * performance::scale();
    let expression = numeric_expression(&format!("sum((-1)^n*(1+i)/n,n,1,{terms})"));
    let value = complex_sample(&expression, Point::ORIGIN);
    assert!((value.re + std::f64::consts::LN_2).abs() <= 1.0 / terms as f64);
    assert!((value.im + std::f64::consts::LN_2).abs() <= 1.0 / terms as f64);
    performance::measure(
        || numeric_hash(0, complex_sample(&expression, Point::ORIGIN)),
        terms,
    );
}

fn long_session(entries: usize) -> App {
    assert!(entries >= 2);
    let mut app = App::new(Text::new().expect("the compiled-in font parses"));
    app.resized(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
    for definition in ["a = 4", "f(t) = a t^2 + sum(t^n, n, 0, 3)"] {
        crate::app::type_in(&mut app, definition);
        app.key(crate::app::Key::Enter);
    }
    assert_eq!(app.history.len(), 2, "both definitions are entered lines");
    for index in 0..entries - 2 {
        let value = index as f64 * 1.5;
        app.history.push(crate::app::Entry {
            input: format!("{index}*1.5"),
            answer: format!("{value:e}"),
            display_answer: Some(format!("{value}")),
            display_message: None,
            display_detail: None,
            history_value: Some(crate::analysis::HistoryValue::Real {
                bits: value.to_bits(),
                signature: None,
            }),
        });
    }
    crate::app::type_in(&mut app, "f(3) + ");
    app
}

fn session_entries() -> usize {
    1024 * performance::scale()
}

/// Taking the copy a close hands to the writer, from a long session: every
/// part of it is shared, so it costs the same however long the session is.
#[test]
#[ignore = "opt-in performance workload"]
fn capture_a_long_session() {
    let entries = session_entries();
    let app = long_session(entries);
    assert_eq!(app.session().tape.len(), entries);
    performance::measure(|| app.session().tape.len() as u64, entries);
}

/// Entering a line while a copy of the session is held: one short path of
/// the list is copied, never the list.
#[test]
#[ignore = "opt-in performance workload"]
fn enter_a_line_while_a_copy_is_held() {
    let entries = session_entries();
    let app = long_session(entries);
    let tape = app.history.clone();
    let entry = tape.last().expect("an entered line").clone();
    let held = tape.clone();
    performance::measure(
        || {
            // Reuse the same starting length for every calibrated operation,
            // including releasing only this append's short copied path.
            let mut edited = tape.clone();
            edited.push(entry.clone());
            (edited.len() - black_box(&held).len()) as u64
        },
        1,
    );
}

/// The copy of a long session written out, as the recovery writer encodes
/// it off the window's thread when the window closes.
#[test]
#[ignore = "opt-in performance workload"]
fn encode_a_long_session() {
    let entries = session_entries();
    let session = long_session(entries).session();
    let length = crate::recovery::encode(&session).len();
    assert!(length > entries * 8);
    performance::measure(
        || crate::recovery::encode(black_box(&session)).len() as u64,
        entries,
    );
}

/// A long session's copy read back and checked, as the next start does off
/// the window's thread before offering it, and let go of again.
#[test]
#[ignore = "opt-in performance workload"]
fn read_back_a_long_session() {
    let entries = session_entries();
    let bytes = crate::recovery::encode(&long_session(entries).session());
    performance::measure(
        || {
            let session = crate::recovery::decode(black_box(&bytes)).expect("it reads back");
            session.tape.len() as u64
        },
        entries,
    );
}

/// The list of a long session painted, which reads only the rows in view:
/// the cost of finding them grows with the logarithm of the list.
#[test]
#[ignore = "opt-in performance workload"]
fn paint_a_long_history() {
    let entries = session_entries();
    let mut app = long_session(entries);
    app.line.select_all();
    crate::app::type_in(&mut app, "1+1");
    assert!(!app.shows_plot());
    app.set_scale(SCALE);
    let (width, height) = (theme::INITIAL_WIDTH * SCALE, theme::INITIAL_HEIGHT * SCALE);
    let mut bytes = buffer(width, height);
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            paint::frame(&mut canvas, &app, None);
            u64::from(canvas.pixel(width / 2, height / 3))
        },
        entries,
    );
}

/// Bessel functions of tiny arguments, from order nought to an order whose
/// value underflows: the small-argument series and its underflow proof,
/// paid for in terms. Scale multiplies the orders worked out.
#[test]
#[ignore = "opt-in performance workload"]
fn bessel_of_tiny_arguments() {
    let orders: Vec<f64> = (0..=64 * performance::scale())
        .map(|step| (step * 3000 / (64 * performance::scale())) as f64)
        .collect();
    let mut remaining = ANSWER_TERMS;
    let underflowed = crate::bessel::bessel_j(3000.0, 1e-5, &mut remaining);
    assert!(
        underflowed.abs() < f64::MIN_POSITIVE,
        "order 3000 of a tiny argument underflows: {underflowed}"
    );
    let mut terms = 6;
    let small = crate::bessel::bessel_j(2.0, 1e-6, &mut terms);
    assert!((small / (1e-12 / 8.0) - 1.0).abs() < 1e-12);
    assert_eq!(terms, 0, "two prefactor and four correction steps");
    performance::measure(
        || {
            let mut hash = 0u64;
            for &order in &orders {
                let mut terms = ANSWER_TERMS;
                hash ^= crate::bessel::bessel_j(black_box(order), 1e-5, &mut terms).to_bits();
                hash ^= ANSWER_TERMS - terms;
            }
            let mut terms = 6;
            hash ^= crate::bessel::bessel_j(black_box(2.0), 1e-6, &mut terms).to_bits();
            hash ^= terms;
            hash
        },
        orders.len() + 1,
    );
}

/// Least common multiples of whole numbers just below 2^53, which leave
/// every whole-number type behind; scale multiplies the operands.
#[test]
#[ignore = "opt-in performance workload"]
fn lcm_past_every_whole_number_type() {
    let operands: Vec<f64> = (0..3 * performance::scale())
        .map(|step| 4_503_599_627_370_496.0 - step as f64)
        .collect();
    assert!(!crate::whole::lcm_value(&operands).is_nan());
    assert_eq!(
        crate::whole::lcm_value(&[
            4_503_599_627_370_496.0,
            4_503_599_627_370_495.0,
            4_503_599_627_370_497.0
        ]),
        2f64.powi(156)
    );
    performance::measure(
        || crate::whole::lcm_value(black_box(&operands)).to_bits(),
        operands.len(),
    );
}

/// Least common multiples that stay within 128 bits, the fast path; scale
/// multiplies the operands.
#[test]
#[ignore = "opt-in performance workload"]
fn lcm_within_128_bits() {
    let operands: Vec<f64> = (0..8 * performance::scale())
        .map(|step| [12.0, 18.0, 30.0, 7.0][step % 4])
        .collect();
    assert_eq!(crate::whole::lcm_value(&operands), 1260.0);
    performance::measure(
        || crate::whole::lcm_value(black_box(&operands)).to_bits(),
        operands.len(),
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn classify_a_nested_real_expression() {
    let depth = 8 * performance::scale();
    let input = format!("{}x^2+1{}", "sqrt(".repeat(depth), ")".repeat(depth));
    let expression = numeric_expression(&input);
    assert!(crate::realness::real(&expression));
    performance::measure(
        || u64::from(crate::realness::real(black_box(&expression))),
        depth,
    );
}

/// Benchmarks end-to-end polynomial solve and certification on a pre-parsed degree-4 statement;
/// `scale` repeats solves so degree stays within the solver's structural limit.
#[test]
#[ignore = "opt-in performance workload"]
fn solve_and_certify_a_polynomial() {
    let degree = 4;
    let solves = performance::scale();
    let input = format!("x^{degree} - 3*x + 1 = 0");
    let statement = expr::parse(&input, None).expect("the equation parses");
    let (solution, counts) = crate::solve::solve_measured(&statement, expr::Var::X, Angle::Radians)
        .expect("the equation's source is built");
    assert!(
        matches!(solution, crate::solve::Solution::Certified { total: 2, .. }),
        "{solution:?}"
    );
    assert!(counts[0] > 0, "AST nodes were visited");
    performance::measure(
        || {
            let mut hash = 0;
            for _ in 0..solves {
                let (_, counts) = crate::solve::solve_measured(
                    black_box(&statement),
                    expr::Var::X,
                    Angle::Radians,
                )
                .expect("the same equation remains admitted");
                hash ^= counts.iter().sum::<usize>() as u64;
            }
            hash
        },
        solves,
    );
}

/// Build and release the expanded derivative, including its recipe analysis
/// and final materialization. The original product is constructed untimed.
#[test]
#[ignore = "opt-in performance workload"]
fn materialize_a_product_derivative() {
    let terms = 8 * performance::scale();
    let mut expression = Expr::Variable(expr::Var::X);
    for _ in 1..terms {
        expression = Expr::Binary {
            op: expr::BinaryOp::Multiply,
            left: Box::new(expression),
            right: Box::new(Expr::Variable(expr::Var::X)),
        };
    }
    let derivative = || {
        crate::derive::derivative(
            black_box(&expression),
            crate::derive::By::Axis(expr::Var::X),
        )
        .expect("the fixture's final derivative is admitted")
    };
    assert_eq!(
        crate::eval::evaluate(&derivative(), Point::at(1.0, 0.0), Angle::Radians),
        terms as f64
    );
    performance::measure(
        || {
            let slope = derivative();
            black_box(&slope);
            terms as u64
        },
        terms,
    );
}

fn measure_integrals(extreme: bool) {
    let integrals = performance::scale();
    let integral = || {
        crate::quadrature::integrate(
            &mut |coordinate: f64| {
                if extreme {
                    1e308
                } else {
                    coordinate * coordinate
                }
            },
            0.0,
            black_box(if extreme { 1e-308 } else { 1.0 }),
            crate::quadrature::POINTS_PER_INTERVAL,
        )
        .expect("the fixed quadrature rule resolves this fixture")
    };
    let expected = if extreme { 1.0 } else { 1.0 / 3.0 };
    assert!((integral() - expected).abs() < 1e-14);
    performance::measure(
        || {
            let mut hash = 0;
            for _ in 0..integrals {
                hash ^= black_box(integral()).to_bits();
            }
            hash
        },
        integrals,
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn integrate_an_ordinary_polynomial() {
    measure_integrals(false);
}

#[test]
#[ignore = "opt-in performance workload"]
fn integrate_a_large_value_over_a_tiny_interval() {
    measure_integrals(true);
}

fn generated_derivative(input: &str, order: usize) -> Expr {
    (0..order).fold(numeric_expression(input), |expression, _| {
        crate::derive::derivative(&expression, crate::derive::By::Axis(expr::Var::X))
            .expect("the fixed derivative remains admitted")
    })
}

/// Confirm these fixtures retain the generated calls rather than folding
/// away the numerical operations this workload is meant to measure.
fn generated_helper_mask(expression: &Expr) -> u8 {
    match expression {
        Expr::Call {
            function,
            arguments,
        } => {
            let own = match function {
                expr::Function::HypotSlope => 1,
                expr::Function::Midpoint => 2,
                expr::Function::QuotientReal => 4,
                expr::Function::QuotientImag => 8,
                _ => 0,
            };
            arguments
                .iter()
                .fold(own, |mask, argument| mask | generated_helper_mask(argument))
        }
        Expr::Negate(inner) | Expr::Factorial(inner) => generated_helper_mask(inner),
        Expr::Binary { left, right, .. } => {
            generated_helper_mask(left) | generated_helper_mask(right)
        }
        Expr::Series { term, from, to, .. } => {
            generated_helper_mask(term) | generated_helper_mask(from) | generated_helper_mask(to)
        }
        Expr::Flow(flow) => flow
            .parts()
            .fold(0, |mask, part| mask | generated_helper_mask(part)),
        Expr::Number(_)
        | Expr::Decimal { .. }
        | Expr::Constant(_)
        | Expr::Variable(_)
        | Expr::Index(_)
        | Expr::AngleUnit
        | Expr::Imaginary => 0,
    }
}

fn generated_sample(expression: &Expr, at: Point, in_plane: bool) -> Complex {
    if in_plane {
        complex_sample(expression, at)
    } else {
        Complex::real(black_box(crate::eval::evaluate(
            black_box(expression),
            black_box(at),
            black_box(Angle::Radians),
        )))
    }
}

/// Scale repeats a fixed set of small trees and points. Neither calibrated
/// operations nor larger scales enlarge a derivative or change its inputs.
fn measure_generated_derivatives(fixtures: &[(&str, usize, Point, Complex, bool)]) {
    let mut samples = Vec::new();
    let mut helpers = 0;
    for &(input, order, at, expected, in_plane) in fixtures {
        let expression = generated_derivative(input, order);
        helpers |= generated_helper_mask(&expression);
        let value = generated_sample(&expression, at, in_plane);
        let tolerance = (expected.norm() * 1e-12).max(4.0 * f64::from_bits(1));
        assert!(
            value.re.is_finite() && value.im.is_finite(),
            "{input}: {value:?}"
        );
        assert!(
            value.minus(expected).norm() <= tolerance,
            "{input}: {value:?} != {expected:?}"
        );
        assert!(value.norm() > 0.0, "the fixed slope is nonzero: {input}");
        samples.push((expression, at, in_plane));
    }
    assert_eq!(helpers, 15, "all four generated helper calls remain");
    let repetitions = 16 * performance::scale();
    performance::measure(
        || {
            let mut hash = 0;
            for _ in 0..repetitions {
                for (expression, at, in_plane) in black_box(&samples) {
                    hash = numeric_hash(hash, generated_sample(expression, *at, *in_plane));
                }
            }
            hash
        },
        repetitions * samples.len(),
    );
}

/// First derivatives generate HypotSlope and Midpoint; differentiating
/// Atan2 twice generates both quotient components. Real and complex
/// dispatch are measured, with construction and assertions left untimed.
#[test]
#[ignore = "opt-in performance workload"]
fn evaluate_generated_derivatives() {
    measure_generated_derivatives(&[
        (
            "sum(x*n,n,x,x+2)",
            1,
            Point::at(0.5, 0.0),
            Complex::real(6.0),
            false,
        ),
        (
            "hypot(x,y)",
            1,
            Point::at(3.0, 4.0),
            Complex::real(0.6),
            false,
        ),
        (
            "min(x*x,3*x*x)",
            1,
            Point::at(0.5, 0.0),
            Complex::ONE,
            false,
        ),
        (
            "atan2(x,y)",
            2,
            Point::at(3.0, 4.0),
            Complex::real(-24.0 / 625.0),
            false,
        ),
        (
            "hypot(x+i*y,x+i*y)",
            1,
            Point::at(3.0, 4.0),
            Complex::real(std::f64::consts::SQRT_2),
            true,
        ),
        (
            "hypot(x+i*y,x+i*y)",
            1,
            Point::at(-3.0, 4.0),
            Complex::real(-std::f64::consts::SQRT_2),
            true,
        ),
    ]);
}

/// The same generated operations retain finite slopes when an unscaled
/// norm, mean or quotient product would overflow or underflow.
#[test]
#[ignore = "opt-in performance workload"]
fn evaluate_generated_derivatives_at_range_limits() {
    let mut fixtures = Vec::new();
    for value in [1e308, -1e308, 1e-308, -1e-308] {
        fixtures.push((
            "hypot(x,x)",
            1,
            Point::at(value, 0.0),
            Complex::real(std::f64::consts::SQRT_2.copysign(value)),
            false,
        ));
    }
    for coefficient in [1e308, -1e308, f64::from_bits(2), -f64::from_bits(2)] {
        fixtures.push((
            "min(y*x*x,y*x*x)",
            1,
            Point::at(0.5, coefficient),
            Complex::real(coefficient),
            false,
        ));
    }
    for (value, expected) in [(1e150, -5e-301), (1e-150, -5e299)] {
        fixtures.push((
            "atan2(x,y)",
            2,
            Point::at(value, value),
            Complex::real(expected),
            false,
        ));
    }
    for value in [1e308, -1e308, 1e-308, -1e-308] {
        fixtures.push((
            "hypot(x+i*y,x+i*y)",
            1,
            Point::at(value, value.abs()),
            Complex::real(std::f64::consts::SQRT_2.copysign(value)),
            true,
        ));
    }
    measure_generated_derivatives(&fixtures);
}

/// Parse the same small call, preflight its expanded size, materialize its
/// parameter and counting-slot substitutions, then release the result. All
/// definitions are constructed untimed and remain below the existing limit.
#[test]
#[ignore = "opt-in performance workload"]
fn substitute_a_bounded_expression() {
    let mut definitions = Vec::new();
    for input in [
        format!("f(u)={}", vec!["sum(u+n,n,1,4)"; 32].join("+")),
        "a=sum(k,k,1,3)+x".to_owned(),
    ] {
        let expr::Line::Definition(definition) =
            expr::read_line(&input, None, &definitions).expect("the fixed definition parses")
        else {
            panic!("a definition fixture");
        };
        definitions.push(definition);
    }
    let substitute = || {
        let expr::Line::Statement(statement) =
            expr::read_line(black_box("f(a)"), None, black_box(&definitions))
                .expect("the fixed substitution remains admitted")
        else {
            panic!("a substituted expression");
        };
        statement.left
    };
    let expression = substitute();
    let nodes = crate::derive::size(&expression);
    assert!(nodes < crate::derive::LARGEST);
    // Each of 32 sums is four copies of (1+2+3+x), plus 1+2+3+4.
    assert_eq!(
        crate::eval::evaluate(&expression, Point::at(2.0, 0.0), Angle::Radians),
        1344.0
    );
    let substitutions = performance::scale();
    performance::measure(
        || {
            let mut hash = 0_u64;
            for _ in 0..substitutions {
                let expression = substitute();
                black_box(&expression);
                hash = hash.rotate_left(11) ^ nodes as u64;
            }
            hash
        },
        substitutions,
    );
}

/// Real gamma through its expression dispatcher. Independent factorial and
/// downward half-integer recurrences check ordinary growth, reflection and
/// retained subnormal results before the fixed inputs are measured.
#[test]
#[ignore = "opt-in performance workload"]
fn evaluate_real_gamma_and_reflection() {
    let expression = numeric_expression("gamma(x)");
    let root_pi = std::f64::consts::PI.sqrt();
    let mut fixtures = vec![(0.5, root_pi), (1.0, 1.0), (5.0, 24.0)];
    let mut factorial = 1.0;
    for integer in 2..=171 {
        factorial *= f64::from(integer - 1);
        if integer == 150 || integer == 171 {
            fixtures.push((f64::from(integer), factorial));
        }
    }
    let mut reflected = root_pi;
    for step in 0..=176 {
        let argument = -f64::from(step) - 0.5;
        reflected /= argument;
        if [0, 1, 171, 176].contains(&step) {
            fixtures.push((argument, reflected));
        }
    }
    let points: Vec<_> = fixtures
        .iter()
        .map(|&(argument, expected)| {
            let at = Point::at(argument, 0.0);
            let value = generated_sample(&expression, at, false).re;
            let tolerance = (expected.abs() * 2e-12).max(4.0 * f64::from_bits(1));
            assert!(
                value.is_finite() && value != 0.0,
                "gamma({argument}): {value}"
            );
            assert_eq!(value.is_sign_negative(), expected.is_sign_negative());
            assert!(
                (value - expected).abs() <= tolerance,
                "gamma({argument}): {value} != {expected}"
            );
            at
        })
        .collect();
    let repetitions = 16 * performance::scale();
    performance::measure(
        || {
            let mut hash = 0;
            for _ in 0..repetitions {
                for &at in black_box(&points) {
                    hash = numeric_hash(hash, generated_sample(&expression, at, false));
                }
            }
            hash
        },
        repetitions * points.len(),
    );
}
