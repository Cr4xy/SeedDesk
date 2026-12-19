//! SeedTerm's opt-in performance workloads.
//!
//! These are the questions a person asks about a terminal when they say it
//! is slow: a program is printing and the window cannot keep up, the window
//! is being resized while it holds a full scrollback, and the window lags
//! behind the pointer while text is selected. They run the production
//! [`Screen`](crate::screen::Screen) — the same parser, grid and scrollback
//! the window feeds from its pseudoterminal — and the production
//! [`frame`](crate::paint::frame) it is painted by, over synthetic output, so
//! what they measure is the code that would be repaired.
//!
//! Nothing here runs in the app's ordinary gate: every workload is
//! `#[ignore]`d, and `cargo test` selects none of them without `--ignored`.
//! Run one through the repository harness, which owns the deadline, the
//! scales and the report:
//!
//! ```sh
//! python3 scripts/performance.py list terminal
//! python3 scripts/performance.py run --select terminal --scales 1 4 16
//! ```
//!
//! `docs/agents/reference/PERFORMANCE_HARNESS.md` explains what a measurement means, and
//! `seeddesk_app_ui::performance` is the shared measurement support every
//! application's workloads use.

use seeddesk_app_ui::performance;

use crate::app::App;
use crate::screen::{Screen, SCROLLBACK_LIMIT};

/// Baseline terminal dimensions (80x24), matching SeedTerm's initial window size.
const COLUMNS: usize = 80;
const ROWS: usize = 24;

/// Lines of synthetic output per scale unit; exceeds 24 rows so even scale=1 exercises scrolling
/// rather than filling a blank screen.
const LINES_PER_SCALE: usize = 200;

/// Upper bound on fill blocks (4 normally suffice) so a screen that stops retaining scrollback
/// fails instead of looping forever.
const MAXIMUM_FILL_BLOCKS: usize = 64;

/// Generates realistic build-log output (SGR colour, in-place progress redraws, wrapped lines,
/// cursor addressing) because plain ASCII misses style and CSI bottlenecks.
fn program_output(lines: usize) -> Vec<u8> {
    let mut stream = Vec::new();
    for index in 0..lines {
        match index % 8 {
            0..=2 => stream.extend_from_slice(
                format!("   Compiling seeddesk-component v0.1.0 (unit {index})\r\n").as_bytes(),
            ),
            3 | 4 => stream.extend_from_slice(
                format!("\x1b[1;32m    Finished\x1b[0m release [optimized] unit {index}\r\n")
                    .as_bytes(),
            ),
            5 => stream.extend_from_slice(
                format!("\r\x1b[K  building [{:>3}/512] unit {index}", index % 512).as_bytes(),
            ),
            6 => stream.extend_from_slice(
                format!("warning: unit {index} {}\r\n", "detail ".repeat(24)).as_bytes(),
            ),
            _ => stream.extend_from_slice(
                format!(
                    "\x1b[{};1H\x1b[7m unit {index} \x1b[0m\r\n",
                    index % ROWS + 1
                )
                .as_bytes(),
            ),
        }
    }
    stream
}

/// Pre-saturates scrollback so benchmarks measure steady-state append/evict rather than cold fill.
/// Feeds blocks until full rather than assuming a row count, since in-place rewrites and cursor
/// addressing add no rows.
fn saturated_screen() -> Screen {
    let mut screen = Screen::new(COLUMNS, ROWS);
    let block = program_output(SCROLLBACK_LIMIT / 4);
    for _ in 0..MAXIMUM_FILL_BLOCKS {
        if screen.maximum_view() == SCROLLBACK_LIMIT {
            break;
        }
        screen.feed(&block);
    }
    assert_eq!(
        screen.maximum_view(),
        SCROLLBACK_LIMIT,
        "the fixture must start with the scrollback already at its limit"
    );
    screen
}

#[test]
#[ignore = "opt-in performance workload"]
fn feed_program_output() {
    let lines = LINES_PER_SCALE * performance::scale();
    let stream = program_output(lines);
    let units = stream.len();
    let mut screen = saturated_screen();
    performance::measure(
        || {
            screen.feed(&stream);
            // Returned as an anti-DCE value and asserted below so a screen that drops lines cannot
            // look fast.
            screen.total_rows() as u64
        },
        units,
    );
    assert_eq!(
        screen.maximum_view(),
        SCROLLBACK_LIMIT,
        "a saturated window must stay at its scrollback limit"
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn resize_a_full_scrollback() {
    // Models per-frame edge-drag reflow across all retained lines; scale widens the window since
    // scrollback is already capped.
    let widest = COLUMNS + 8 * performance::scale();
    let mut screen = saturated_screen();
    let mut columns = widest;
    performance::measure(
        || {
            // Alternate widths because resizing to the current width is a no-op.
            columns = if columns == widest { COLUMNS } else { widest };
            screen.resize(columns, ROWS);
            screen.total_rows() as u64
        },
        SCROLLBACK_LIMIT + ROWS,
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn scroll_through_retained_output() {
    let mut screen = saturated_screen();
    let mut step = 0_isize;
    performance::measure(
        || {
            step += 1;
            // Reverse periodically so the scroll view does not saturate at the bounds.
            let lines = if (step / 64) % 2 == 0 { 3 } else { -3 };
            screen.scroll_view(lines);
            let first = screen.first_visible_row();
            (0..ROWS).filter_map(|row| screen.line(first + row)).count() as u64
        },
        ROWS,
    );
}

/// Live 1080p selection-drag frames took 30-40ms vs ~1ms for plain coloured output, showing frame
/// cost depends on displayed content rather than grid size. Measures per-buffer-pixel cost across
/// scaled window sizes.
#[test]
#[ignore = "opt-in performance workload"]
fn paint_a_full_window() {
    let scale = i32::try_from(performance::scale()).expect("a small scale");
    let mut app = App::for_test();
    app.resized(960 * (scale + 1), 508 * (scale + 1));
    let rows = crate::layout::compute(&app).rows;
    app.tab_mut()
        .expect("a tab")
        .screen
        .feed(&program_output(rows * 4));
    let (width, height) = (app.width, app.height);
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    let mut bytes = vec![0_u8; pixels * 4];
    performance::measure(
        || {
            let mut canvas = crate::paint::canvas(&mut bytes, width, height);
            crate::paint::frame(&mut canvas, &mut app);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_synthetic_stream_exercises_text_colour_and_addressing() {
        let stream = program_output(16);
        let text = String::from_utf8(stream).expect("synthetic output is UTF-8");
        assert!(text.contains("Compiling"), "plain output is missing");
        assert!(text.contains("\x1b[1;32m"), "colour output is missing");
        assert!(text.contains("\x1b[K"), "in-place redrawing is missing");
        assert!(text.contains("H\x1b[7m"), "absolute addressing is missing");
    }

    #[test]
    fn the_fixture_saturates_the_scrollback_before_anything_is_measured() {
        let screen = saturated_screen();
        assert_eq!(screen.maximum_view(), SCROLLBACK_LIMIT);
    }

    #[test]
    fn the_scroll_workloads_view_stays_inside_the_retained_output() {
        let mut screen = saturated_screen();
        for step in 1..=256_isize {
            let lines = if (step / 64) % 2 == 0 { 3 } else { -3 };
            screen.scroll_view(lines);
            assert!(screen.first_visible_row() <= SCROLLBACK_LIMIT);
        }
    }
}

// These measure capture, COW mutation and matching together. The two background
// cases exercise the same reconciliation boundary but must capture no rows.
fn find_after_output(dense: bool, active: bool) {
    let mut screen = saturated_screen();
    let mut background = Screen::new(COLUMNS, ROWS);
    let mut search = crate::search::Search::default();
    search.controlled();
    search
        .bar
        .open(Some(if dense { "unit" } else { "warning" }));
    search.reconcile(1, &screen, None);
    let receipt = search.take_receipt().unwrap();
    search.receive(receipt);
    let mut turns = 0;
    let mut feed_ns = 0;
    let mut capture_ns = 0;
    let initial = search.scans;
    performance::measure(
        || {
            turns += 1;
            let start = std::time::Instant::now();
            if active {
                screen.feed(b"unit warning\r\n");
            } else {
                background.feed(b"unit warning\r\n");
            }
            feed_ns += start.elapsed().as_nanos();
            let start = std::time::Instant::now();
            search.reconcile(1, &screen, None);
            capture_ns += start.elapsed().as_nanos();
            if active {
                // This write happens while the snapshot still owns the row.
                let start = std::time::Instant::now();
                screen.feed(b"unit warning");
                feed_ns += start.elapsed().as_nanos();
                search.reconcile(1, &screen, None);
            }
            if let Some(receipt) = search.take_receipt() {
                search.receive(receipt);
            }
            if active {
                let start = std::time::Instant::now();
                search.reconcile(1, &screen, None);
                capture_ns += start.elapsed().as_nanos();
                let receipt = search.take_receipt().unwrap();
                search.receive(receipt);
            }
            search.hits.len() as u64
        },
        SCROLLBACK_LIMIT + ROWS,
    );
    assert_eq!(search.scans - initial, if active { 2 * turns } else { 0 });
    println!(
        "Caller observations: mean feed/COW {} ns, mean reconciliation/capture {} ns",
        feed_ns / turns as u128,
        capture_ns / turns as u128
    );
    println!(
        "Find observations: {turns} turns, {} snapshots; {} rows retained, {} hits",
        search.scans - initial,
        screen.total_rows(),
        search.hits.len()
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn find_sparse_active_output() {
    find_after_output(false, true);
}
#[test]
#[ignore = "opt-in performance workload"]
fn find_dense_active_output() {
    find_after_output(true, true);
}
#[test]
#[ignore = "opt-in performance workload"]
fn find_sparse_background_output() {
    find_after_output(false, false);
}
#[test]
#[ignore = "opt-in performance workload"]
fn find_dense_background_output() {
    find_after_output(true, false);
}
