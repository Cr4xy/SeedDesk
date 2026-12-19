//! Stopwatch's opt-in performance workloads.
//!
//! This app misses its display's refresh budget on every frame it draws, and
//! the frame-stall record says the whole of that cost is in `raster`. So what
//! is measured here is exactly [`paint::frame`](crate::paint::frame) over a
//! real buffer, at the window size and output scale the worst recorded frame
//! was drawn at, with the fixture a person actually has on screen: a clock
//! that has been running with laps on it.
//!
//! Both halves of the fix are measurable separately. `redraw_a_whole_window`
//! is what a steady tick used to cost — every pixel of the window painted
//! again because one digit changed. `redraw_a_ticking_face` is what the same
//! tick costs once the raster respects the damage the app already worked out,
//! and the difference between the two is the structural saving rather than a
//! constant factor.
//!
//! Nothing here runs in the app's ordinary gate: every workload is
//! `#[ignore]`d, and `cargo test` selects none of them without `--ignored`.
//! Run one through the repository harness, which owns the deadline, the
//! scales and the report:
//!
//! ```sh
//! python3 scripts/performance.py list stopwatch
//! python3 scripts/performance.py run --select stopwatch --scales 1 4 16
//! ```
//!
//! `docs/agents/reference/PERFORMANCE_HARNESS.md` explains what a measurement means.

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_ui::performance;

use crate::app::{App, Tab};
use crate::fixture;
use crate::geom::Rect;
use crate::layout;
use crate::paint;

/// Half of 1966x793 logical pixels (4K at 200%, 6.2M pixels written in the worst recorded
/// frame-stall); scale 4 reproduces that frame exactly, while scale 1 is a typical initial window
/// size.
const BASE_WIDTH: i32 = 983;
const BASE_HEIGHT: i32 = 397;

/// HiDPI buffer-to-logical scale (4K at 200% = 4 buffer pixels per logical pixel) so benchmark
/// pixel counts match recorded frame-stall numbers.
const SCALE: i32 = 2;

/// How many laps the fixture carries. Enough to fill the list beside the dial
/// and to put marks round the ring, which is a stopwatch somebody has been
/// using rather than one just opened.
const LAPS: usize = 24;

/// Logical window size; multiplies sides by sqrt(performance::scale()) because the sweep scales
/// pixel area (rasterizer cost) reported by units_per_operation.
fn window() -> (i32, i32) {
    let sides = (performance::scale() as f64).sqrt();
    (
        (f64::from(BASE_WIDTH) * sides) as i32,
        (f64::from(BASE_HEIGHT) * sides) as i32,
    )
}

fn running(name: &str) -> (App, i32, i32) {
    let (width, height) = window();
    let mut app = fixture::lapped(name, LAPS);
    app.text.set_scale(SCALE);
    app.now = 96_400;
    app.resized(width, height);
    (app, width * SCALE, height * SCALE)
}

fn buffer(width: i32, height: i32) -> Vec<u8> {
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    vec![0; pixels * 4]
}

/// Every pixel of the window painted again, which is what one tick of the
/// clock used to cost: a digit changed, so several megapixels were written.
#[test]
#[ignore = "opt-in performance workload"]
fn redraw_a_whole_window() {
    let (app, width, height) = running("performance-whole");
    let mut bytes = buffer(width, height);
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            paint::frame(&mut canvas, &app);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}

/// Damage-clipped clock tick (dials box only); unit count intentionally stays full-window pixels so
/// cost compares directly against redraw_a_whole_window.
#[test]
#[ignore = "opt-in performance workload"]
fn redraw_a_ticking_face() {
    let (app, width, height) = running("performance-face");
    let mut bytes = buffer(width, height);
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    let damage = layout::compute(&app).dials();
    performance::measure(
        || {
            let mut canvas = Canvas::damaged(&mut bytes, width, height, SCALE, damage);
            paint::frame(&mut canvas, &app);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}

/// A grid of countdown faces, which is the tab with the most drawing on it:
/// every one of them has a ring, marks round it and digits inside it.
#[test]
#[ignore = "opt-in performance workload"]
fn redraw_a_grid_of_countdowns() {
    let (mut app, width, height) = running("performance-grid");
    app.tab = Tab::Countdown;
    for _ in 1..6 {
        app.add_countdown();
    }
    let mut bytes = buffer(width, height);
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            paint::frame(&mut canvas, &app);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}

/// The one shape on this window that is not a letter, on its own: the ring,
/// its marks, the arc round it and a mark for every lap.
#[test]
#[ignore = "opt-in performance workload"]
fn draw_the_dial_alone() {
    let (app, width, height) = running("performance-dial");
    let mut bytes = buffer(width, height);
    let layout = layout::compute(&app);
    let face = *layout.faces.first().expect("a face");
    let pixels = usize::try_from(face.dial.width * face.dial.height * SCALE * SCALE)
        .expect("a dial of a sane size");
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            crate::art::track(
                &mut canvas,
                face.ring,
                crate::theme::dial_thickness(),
                0xff23_2935, // theme-ratchet: content
            );
            crate::art::arc(
                &mut canvas,
                face.ring,
                crate::theme::dial_thickness(),
                0.0,
                0.6,
                0xff54_c8c0, // theme-ratchet: content
            );
            u64::from(canvas.pixel(face.dial.x * SCALE + 1, face.dial.centre_y() * SCALE))
        },
        pixels,
    );
}

/// A box of flat colour the size of the whole window, which is the one thing
/// every frame of every app does before anything else.
#[test]
#[ignore = "opt-in performance workload"]
fn fill_a_windowful_of_pixels() {
    let (width, height) = window();
    let (width, height) = (width * SCALE, height * SCALE);
    let mut bytes = buffer(width, height);
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    let area = Rect::new(0, 0, width / SCALE, height / SCALE);
    let mut colour = 0xff10_2030; // theme-ratchet: content
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            colour ^= 1;
            canvas.fill(area, colour);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn fill_a_windowful_of_scrim() {
    let (width, height) = window();
    let (width, height) = (width * SCALE, height * SCALE);
    let mut bytes = buffer(width, height);
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = if index % 4 == 3 {
            0xff
        } else {
            (index & 0xff) as u8
        };
    }
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    let area = Rect::new(0, 0, width / SCALE, height / SCALE);
    let scrim = seeddesk_app_drawing::theme::role_scrim();
    let alternate = seeddesk_app_drawing::theme::role_paper();
    let alpha = seeddesk_app_drawing::theme::role_scrim_alpha();
    assert!(
        alpha > 0.0 && alpha < 1.0,
        "a dialog scrim must be translucent"
    );
    assert_ne!(
        scrim, alternate,
        "alternating colours must keep changing pixels across iterations"
    );
    let mut use_scrim = false;
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            use_scrim = !use_scrim;
            let colour = if use_scrim { scrim } else { alternate };
            canvas.fill_blended(area, colour, alpha);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}
