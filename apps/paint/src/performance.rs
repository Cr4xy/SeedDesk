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

use seeddesk_app_window::shell::test::TestWindow;
use seeddesk_app_window::shell::BTN_LEFT;

use crate::app::{App, Command};
use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::image::{Image, WHITE};
use crate::test_support::{at, open_window};
use crate::text::Text;
use crate::tool::Tool;
use crate::view;
use crate::Paint;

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

/// The whole window painted again, picture and chrome: what everything costs
/// that changes more than what follows the pointer.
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

/// A 4K picture in a window shown on a 200% screen, which is what a person
/// painting over a screenshot of their own display has open.
const PICTURE: (i32, i32) = (3840, 2160);

/// The real window around that picture, so a step costs what it costs a
/// person: the event, what it changes, and the frame it asks for.
fn painting(tool: Tool) -> TestWindow<Paint> {
    let (width, height) = window();
    let mut window = open_window();
    window.resize(width, height).set_scale(SCALE);
    window.with(|paint, desk| {
        paint.app.image = Image::new(PICTURE.0, PICTURE.1, WHITE).expect("memory for a 4K picture");
        paint.app.run(Command::ZoomFit);
        paint.app.choose_tool(tool);
        paint.app.settings.size = 16;
        desk.redraw(paint.window);
    });
    window
}

/// Step `step` of a pointer going round the middle of the picture.
fn around(window: &TestWindow<Paint>, step: &mut u32) -> (f64, f64) {
    *step += 1;
    let angle = f64::from(*step) * 0.05;
    at(
        &window.app,
        (600.0f64.mul_add(angle.cos(), 1920.0)) as i32,
        (400.0f64.mul_add(angle.sin(), 1080.0)) as i32,
    )
}

/// A 4K picture fitted into the window, every shown pixel averaged out of
/// several: what says whether a smaller copy of the picture is worth keeping.
#[test]
#[ignore = "opt-in performance workload"]
fn redraw_a_large_picture_shown_smaller() {
    let (mut app, width, height) = editing();
    app.image = Image::new(PICTURE.0, PICTURE.1, 0xff20_60a0).expect("memory for a 4K picture"); // theme-ratchet: content
    app.run(Command::ZoomFit);
    let text = Text::new().expect("the compiled-in font");
    let mut bytes = buffer(width, height);
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            view::paint(&app, &text, &mut canvas);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        usize::try_from(width * height).expect("a window of a sane size"),
    );
}

/// One motion of a pointer drawing nothing, from the event to its frame.
#[test]
#[ignore = "opt-in performance workload"]
fn follow_the_pointer_over_the_picture() {
    let mut window = painting(Tool::Brush);
    let mut step = 0;
    performance::measure(
        || {
            let (x, y) = around(&window, &mut step);
            window.move_to(x, y);
            window.painted()
        },
        1,
    );
}

/// One motion of a brush held down on a 4K picture, from the event to its frame.
#[test]
#[ignore = "opt-in performance workload"]
fn draw_one_step_of_a_stroke() {
    let mut window = painting(Tool::Brush);
    let mut step = 0;
    let (x, y) = around(&window, &mut step);
    window.move_to(x, y).press(BTN_LEFT);
    performance::measure(
        || {
            let (x, y) = around(&window, &mut step);
            window.move_to(x, y);
            window.painted()
        },
        1,
    );
    assert!(window.app.drag.is_some());
}

/// One motion of a box being pulled out on a 4K picture.
#[test]
#[ignore = "opt-in performance workload"]
fn pull_a_box_one_step_further() {
    let mut window = painting(Tool::Rectangle);
    let mut step = 0;
    let (x, y) = at(&window.app, 1200, 600);
    window.move_to(x, y).press(BTN_LEFT);
    performance::measure(
        || {
            let (x, y) = around(&window, &mut step);
            window.move_to(x, y);
            window.painted()
        },
        1,
    );
    assert!(window.app.drag.is_some());
}

/// One dot on a 4K picture: the press, the release, and the step Undo keeps.
#[test]
#[ignore = "opt-in performance workload"]
fn put_one_dot_down() {
    let mut window = painting(Tool::Brush);
    let mut step = 0;
    performance::measure(
        || {
            let (x, y) = around(&window, &mut step);
            window.click(x, y);
            window.painted()
        },
        1,
    );
    assert!(window.app.can_undo());
}
