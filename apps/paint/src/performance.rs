//! Paint's opt-in performance workloads.
//!
//! The frame-stall record catches this window missing about a tenth of the
//! frames it draws, at a mean that is exactly the refresh period of the 4K
//! display it is on, and says the whole of that cost is computation in
//! `raster`. What this window mostly draws is a picture — every buffer pixel
//! of the canvas area is sampled out of the image being edited — with a wall
//! of buttons around it, so that is what these measure: the production
//! [`view::paint`](crate::view::paint) over a real buffer, at the output scale
//! a high-resolution screen asks for.
//!
//! Nothing here runs in the app's ordinary gate: every workload is
//! `#[ignore]`d, and `cargo test` selects none of them without `--ignored`.
//! Run one through the repository harness, which owns the deadline, the
//! scales and the report:
//!
//! ```sh
//! python3 scripts/performance.py list paint
//! python3 scripts/performance.py run --select paint --scales 1 4 16
//! ```
//!
//! `docs/agents/reference/PERFORMANCE_HARNESS.md` explains what a measurement means.

use seeddesk_app_ui::performance;

use crate::app::App;
use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::text::Text;
use crate::view;

/// How many buffer pixels one logical pixel is. Two is what a 4K screen at
/// 200% asks for, and it is what makes these numbers comparable with the
/// recorded ones: a frame's cost is in the pixels it writes.
const SCALE: i32 = 2;

/// The window this app is opened at, in logical pixels.
const BASE_WIDTH: i32 = 1100;
const BASE_HEIGHT: i32 = 760;

/// This run's window, in logical pixels. Scale multiplies its *area*, because
/// area is what a rasterizer costs.
fn window() -> (i32, i32) {
    let sides = (performance::scale() as f64).sqrt();
    (
        (f64::from(BASE_WIDTH) * sides) as i32,
        (f64::from(BASE_HEIGHT) * sides) as i32,
    )
}

fn editing() -> (App, i32, i32) {
    let (width, height) = window();
    let mut app = App::start().expect("a window starts");
    app.resized(width, height, SCALE);
    (app, width * SCALE, height * SCALE)
}

fn buffer(width: i32, height: i32) -> Vec<u8> {
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    vec![0; pixels * 4]
}

/// The whole window painted again, picture and chrome, which is what one
/// stroke of the brush costs.
#[test]
#[ignore = "opt-in performance workload"]
fn redraw_the_picture_and_its_chrome() {
    let (app, width, height) = editing();
    let text = Text::new().expect("the compiled-in font");
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    let mut bytes = buffer(width, height);
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            view::paint(&app, &text, &mut canvas);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}

/// The wall of buttons on its own: rounded boxes, which is what the toolbar,
/// the column beside it and the palette are made of.
#[test]
#[ignore = "opt-in performance workload"]
fn fill_the_wall_of_buttons() {
    let (width, height) = window();
    let (buffer_width, buffer_height) = (width * SCALE, height * SCALE);
    let mut bytes = buffer(buffer_width, buffer_height);
    let across = 120;
    let down = 32;
    let columns = (width / across).max(1);
    let mut colour = 0xff26_2c36; // theme-ratchet: content
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, buffer_width, buffer_height, SCALE);
            colour ^= 1;
            for index in 0..36 {
                let (column, row) = (index % columns, index / columns);
                canvas.fill_rounded(
                    Rect::new(column * across, row * down, across - 4, down - 4),
                    6,
                    colour,
                );
            }
            u64::from(canvas.pixel(buffer_width / 2, buffer_height / 2))
        },
        usize::try_from(36 * (across - 4) * (down - 4) * SCALE * SCALE)
            .expect("a wall of a sane size"),
    );
}

/// The review's connected-region trigger, including a no-op fill and a real
/// recolour. This remains an opt-in measurement, never a timing gate.
#[test]
#[ignore = "opt-in performance workload"]
fn fill_a_large_connected_region() {
    let side = (4000.0 * (performance::scale() as f64).sqrt()) as i32;
    let base = crate::image::Image::new(side, side, crate::image::WHITE).unwrap();
    performance::measure(
        || {
            let mut image = base.clone();
            assert!(!image.flood(0, 0, crate::image::WHITE, 0).unwrap());
            image.flood(0, 0, 0xff20_60a0, 0).unwrap(); // theme-ratchet: content
            u64::from(image.pixel(side - 1, side - 1))
        },
        usize::try_from(side).unwrap().saturating_pow(2),
    );
}
