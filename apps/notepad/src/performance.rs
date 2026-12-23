//! Notepad's opt-in performance workloads.
//!
//! The frame-stall record catches this window missing about a third of the
//! frames it draws, at a mean close to the refresh period of the displays it
//! is on, and says the whole of that cost is computation in `raster`. A text
//! editor's frame is a screenful of glyphs laid over a few panels, so that is
//! what these measure: the production [`view::paint`](crate::view::paint) over
//! a real buffer, at the output scale a high-resolution screen asks for.
//!
//! Nothing here runs in the app's ordinary gate: every workload is
//! `#[ignore]`d, and `cargo test` selects none of them without `--ignored`.
//! Run one through the repository harness, which owns the deadline, the
//! scales and the report:
//!
//! ```sh
//! python3 scripts/performance.py list notepad
//! python3 scripts/performance.py run --select notepad --scales 1 4 16
//! ```
//!
//! `docs/agents/reference/PERFORMANCE_HARNESS.md` explains what a measurement means.

use seeddesk_app_ui::performance;

use crate::app::{App, KeyPress, ScratchStore};
use crate::font::Fonts;
use crate::view;
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;

/// How many buffer pixels one logical pixel is. Two is what a 4K screen at
/// 200% asks for, and it is what makes these numbers comparable with the
/// recorded ones: a frame's cost is in the pixels it writes.
const SCALE: i32 = 2;

/// The window this app is opened at, in logical pixels.
const BASE_WIDTH: i32 = 960;
const BASE_HEIGHT: i32 = 680;

/// This run's window, in logical pixels. Scale multiplies its *area*, because
/// area is what a rasterizer costs.
fn window() -> (i32, i32) {
    let sides = (performance::scale() as f64).sqrt();
    (
        (f64::from(BASE_WIDTH) * sides) as i32,
        (f64::from(BASE_HEIGHT) * sides) as i32,
    )
}

/// Prose shaped like what somebody actually has open: paragraphs of ordinary
/// words with blank lines between them, long enough to fill any window this
/// sweep opens and then some.
fn prose(lines: usize) -> String {
    let mut text = String::new();
    for line in 0..lines {
        match line % 7 {
            6 => text.push('\n'),
            0 => text.push_str(&format!("Chapter {line}\n")),
            _ => text.push_str(
                "The quick brown fox jumps over the lazy dog, and then writes \
                 about it at some length in a paragraph nobody asked for.\n",
            ),
        }
    }
    text
}

fn editing(name: &str) -> (App, ScratchStore, Fonts, i32, i32) {
    let (width, height) = window();
    let (mut app, scratch) = App::scratch(name);
    app.resized(width, height, SCALE);
    app.key(&KeyPress {
        text: Some(prose(400)),
        ..KeyPress::default()
    });
    let fonts = Fonts::load().expect("the embedded face is a font");
    (app, scratch, fonts, width * SCALE, height * SCALE)
}

fn buffer(width: i32, height: i32) -> Vec<u8> {
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    vec![0; pixels * 4]
}

/// A screenful of text painted again, which is what this window costs on every
/// keystroke, every scroll and every blink of the caret.
#[test]
#[ignore = "opt-in performance workload"]
fn redraw_a_page_of_text() {
    let (mut app, _scratch, mut fonts, width, height) = editing("performance-page");
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    let mut bytes = buffer(width, height);
    let layout = view::layout(&mut app, &mut fonts);
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, 1);
            view::paint(&app, &layout, &mut fonts, &mut canvas);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}

/// The chrome around the text on its own: the tab faces, the toolbar buttons
/// and the fields, which are rounded boxes and are what a window of controls
/// is made of. Two dozen of them is one crowded tab strip.
#[test]
#[ignore = "opt-in performance workload"]
fn fill_the_rounded_chrome_around_the_text() {
    let (width, height) = window();
    let (width, height) = (width * SCALE, height * SCALE);
    let mut bytes = buffer(width, height);
    let across = 150 * SCALE;
    let down = 30 * SCALE;
    let columns = (width / across).max(1);
    let mut colour = 0xff1e_2430; // theme-ratchet: content
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, 1);
            colour ^= 1;
            for index in 0..24 {
                let (column, row) = (index % columns, index / columns);
                canvas.fill_rounded(
                    Rect::new(column * across, row * down, across - 4, down - 4),
                    down / 4,
                    colour,
                );
            }
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        usize::try_from(24 * (across - 4) * (down - 4)).expect("a strip of a sane size"),
    );
}

/// Scale through ordinary large documents without deliberately difficult
/// Unicode or pathological Markdown. Scales 1, 4 and 16 are roughly 256 KiB,
/// 1 MiB and 4 MiB; fixtures are built outside the timed operation.
fn large_text(line: &str) -> String {
    let bytes = 256 * 1024 * performance::scale();
    line.repeat((bytes / line.len()).max(1))
}

#[test]
#[ignore = "opt-in performance workload"]
fn find_in_an_ordinary_large_log() {
    let text = large_text("2026-01-01 INFO request completed successfully in 12 ms\n");
    performance::measure(
        || {
            let found =
                seeddesk_app_widgets::find_bar::occurrences(&text, "completed", Default::default());
            assert!(!found.is_empty());
            found.len() as u64
        },
        text.len(),
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn type_into_an_ordinary_large_wrapped_document() {
    let mut text = String::new();
    let target = 256 * 1024 * performance::scale();
    let mut paragraph = 0;
    while text.len() < target {
        text.push_str(&format!("Paragraph {paragraph}: Ordinary words wrap at the window edge and continue onto the following row.\n"));
        paragraph += 1;
    }
    let mut document = crate::document::Document::new(&text, crate::document::LineEnding::Lf);
    let fonts = Fonts::load().unwrap();
    let fit = crate::wrap::Fit {
        columns: 80,
        pixels: 640,
        size: 15,
        font: fonts.editor_font(),
    };
    let cache = std::cell::RefCell::new(crate::editor::Cache::default());
    let mut rows = crate::wrap::Rows::new();
    performance::measure(
        || {
            document.insert("x");
            cache.borrow_mut().clear();
            rows.measure(&document, Some(80));
            rows.measure_shaped(&document, &fit, &cache);
            let count = rows.count(&document);
            assert!(count >= document.line_count());
            assert!(document.undo());
            count as u64
        },
        text.len(),
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn display_an_ordinary_large_minified_json_line_after_an_edit() {
    let text = format!("[{}0]", large_text("{\"name\":\"sample\",\"value\":123},"));
    let (mut app, _scratch, mut fonts, width, height) = editing("performance-long-json");
    app.wrap = false;
    app.active_tab_mut()
        .unwrap()
        .document
        .replace_all(&text, crate::document::LineEnding::Lf);
    let mut bytes = buffer(width, height);
    performance::measure(
        || {
            app.key(&KeyPress {
                text: Some(" ".into()),
                ..KeyPress::default()
            });
            let layout = view::layout(&mut app, &mut fonts);
            let mut canvas = Canvas::new(&mut bytes, width, height, 1);
            view::paint(&app, &layout, &mut fonts, &mut canvas);
            fonts.finish_paint();
            let sample = u64::from(canvas.pixel(width / 2, height / 2));
            app.run_command(crate::app::Command::Undo);
            sample
        },
        text.len(),
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn highlight_the_end_of_an_ordinary_large_source_file_after_an_edit() {
    let text = large_text("fn sample() { let message = \"ordinary source text\"; }\n");
    let mut document = crate::document::Document::new(&text, crate::document::LineEnding::Lf);
    let mut carries = crate::highlight::Carries::default();
    let last = document.line_count().saturating_sub(2);
    performance::measure(
        || {
            document.insert(" ");
            let (syntax, carry) = carries.at(&document, crate::highlight::Syntax::Rust, last, None);
            let (tokens, _) = crate::highlight::line(syntax, document.line(last), carry);
            assert!(!tokens.is_empty());
            assert!(document.undo());
            tokens.len() as u64
        },
        text.len(),
    );
}

/// A medium document: fewer lines than the window has rows, but more rows than
/// that once its lines are broken to fit, so the window has to find out whether
/// the scrollbar takes room from the text. Nothing changes between the passes,
/// which is what an idle or scrolled frame, and each of the several layouts one
/// key asks for, costs.
#[test]
#[ignore = "opt-in performance workload"]
fn lay_out_an_unchanged_medium_wrapped_document_again() {
    let (width, height) = window();
    let (mut app, _scratch) = App::scratch("performance-medium-wrap");
    app.resized(width * SCALE, height * SCALE, SCALE);
    app.wrap = true;
    let mut fonts = Fonts::load().expect("the embedded face is a font");
    let visible = view::layout(&mut app, &mut fonts).visible_rows();
    let lines = visible.saturating_sub(2).max(1);
    // One line is wider than any window this sweep opens, so every line is
    // broken whatever the scale.
    let line = "The quick brown fox jumps over the lazy dog and writes about it. ".repeat(12);
    let text = (0..lines)
        .map(|index| format!("{index}: {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.active_tab_mut()
        .unwrap()
        .document
        .replace_all(&text, crate::document::LineEnding::Lf);
    let layout = view::layout(&mut app, &mut fonts);
    let tab = app.active_tab().unwrap();
    assert!(tab.document.line_count() <= layout.visible_rows());
    assert!(tab.row_count() > layout.visible_rows());
    performance::measure(
        || {
            let layout = view::layout(&mut app, &mut fonts);
            assert!(layout.vertical.is_some());
            layout.text.width as u64
        },
        text.len(),
    );
}

/// A side-by-side comparison painted again, with a changed line in every other
/// row of both sides: what scrolling over it, or moving the pointer across it,
/// costs.
#[test]
#[ignore = "opt-in performance workload"]
fn redraw_a_side_by_side_comparison() {
    let (width, height) = window();
    let side = |changed: &str| {
        (0..400)
            .map(|line| {
                let word = if line % 2 == 0 { changed } else { "same" };
                format!("    let value_{line} = compute({word}, {line}) + offset_{line}; // note")
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let (mut app, _scratch, _path) = crate::test_support::comparing_app(
        "performance-comparison",
        "compared.rs",
        &side("before"),
        &side("after"),
    );
    app.resized(width * SCALE, height * SCALE, SCALE);
    let mut fonts = Fonts::load().expect("the embedded face is a font");
    let layout = view::layout(&mut app, &mut fonts);
    assert!(layout.comparison.is_some());
    let (width, height) = (width * SCALE, height * SCALE);
    let mut bytes = buffer(width, height);
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, 1);
            view::paint(&app, &layout, &mut fonts, &mut canvas);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        usize::try_from(width * height).expect("a window of a sane size"),
    );
}
