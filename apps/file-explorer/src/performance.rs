//! File Explorer's opt-in performance workloads.
//!
//! The frame-stall record catches this window missing about a fifth of the
//! frames it draws, at a mean close to the refresh period of the displays it
//! is on, and says the whole of that cost is computation in `raster`. A file
//! list is a few hundred rows of text with a mark beside each, so that is what
//! these measure: the shared browser's own
//! [`paint::frame`](seeddesk_app_file_browser::paint::frame) over a real buffer, at
//! the output scale a high-resolution screen asks for.
//!
//! The window is the shared browser, so what is measured here is what the
//! window answering another program's **Save as** question costs too.
//!
//! Nothing here runs in the app's ordinary gate: every workload is
//! `#[ignore]`d, and `cargo test` selects none of them without `--ignored`.
//! Run one through the repository harness, which owns the deadline, the
//! scales and the report:
//!
//! ```sh
//! python3 scripts/performance.py list explorer
//! python3 scripts/performance.py run --select explorer --scales 1 4 16
//! ```
//!
//! `docs/agents/reference/PERFORMANCE_HARNESS.md` explains what a measurement means.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use seeddesk_app_file_browser::app::App;
use seeddesk_app_file_browser::canvas::Canvas;
use seeddesk_app_file_browser::picture::Picture;
use seeddesk_app_file_browser::preview::{self, Preview};
use seeddesk_app_file_browser::shell::{self, test::TestWindow};
use seeddesk_app_file_browser::test_support::Directory;
use seeddesk_app_file_browser::text::Text;
use seeddesk_app_file_browser::views::View;
use seeddesk_app_file_browser::{layout, paint};
use seeddesk_app_ui::performance;

/// How many buffer pixels one logical pixel is. Two is what a 4K screen at
/// 200% asks for, and it is what makes these numbers comparable with the
/// recorded ones: a frame's cost is in the pixels it writes.
const SCALE: i32 = 2;

/// The window this app is opened at, in logical pixels.
const BASE_WIDTH: i32 = 980;
const BASE_HEIGHT: i32 = 660;

/// How many files one unit of scale puts in the directory. More than fills the
/// window at every size this sweep opens, so what is measured is a list being
/// scrolled rather than a half-empty window.
const FILES: usize = 400;

/// This run's window, in logical pixels. Scale multiplies its *area*, because
/// area is what a rasterizer costs.
fn window() -> (i32, i32) {
    let sides = (performance::scale() as f64).sqrt();
    (
        (f64::from(BASE_WIDTH) * sides) as i32,
        (f64::from(BASE_HEIGHT) * sides) as i32,
    )
}

/// Process-private directory of FILES files; concurrent sweeps of the same build cannot collide,
/// and it is deleted when the returned Directory owner drops.
fn directory(name: &str) -> (Directory, PathBuf) {
    directory_of(name, FILES)
}

fn directory_of(name: &str, files: usize) -> (Directory, PathBuf) {
    let owner = Directory::new("file-explorer-performance");
    let path = owner.join(name);
    fs::create_dir_all(&path).expect("a scratch directory");
    for index in 0..files {
        let name = format!("a report about something, number {index:03}.txt");
        seeddesk_atomic_file::write(path.join(name), "x").expect("a file");
    }
    for index in 0..12 {
        fs::create_dir_all(path.join(format!("folder {index:02}"))).expect("a folder");
    }
    (owner, path)
}

/// A window over a full directory, sized for this run, and the owner of that
/// directory, which the workload keeps until it is done measuring.
fn browsing(name: &str, view: View) -> (App, Directory, i32, i32) {
    let (width, height) = window();
    let (owner, path) = directory(name);
    let mut app = App::new(
        Text::new().expect("the compiled-in font"),
        path.clone(),
        path,
    );
    app.text.set_scale(SCALE);
    app.set_view(view);
    app.resized(width, height);
    // The directory is read in the background; without its answer every
    // workload built on this painted an empty window.
    super::finish_fixture_listing(&mut app);
    assert!(
        !layout::compute(&app).list.rows.is_empty(),
        "the window has to be showing the directory to measure"
    );
    (app, owner, width * SCALE, height * SCALE)
}

fn buffer(width: i32, height: i32) -> Vec<u8> {
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    vec![0; pixels * 4]
}

/// A full list of files painted again, which is what this window costs on
/// every scroll step and every move of the pointer across a row.
#[test]
#[ignore = "opt-in performance workload"]
fn redraw_a_full_file_list() {
    let (app, _files, width, height) = browsing("performance-list", View::List);
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    let mut bytes = buffer(width, height);
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            paint::frame(&mut canvas, &app);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn redraw_a_grid_of_tiles() {
    let (app, _files, width, height) = browsing("performance-tiles", View::Grid);
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    let mut bytes = buffer(width, height);
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            paint::frame(&mut canvas, &app);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}

/// Exercises Canvas::picture thumbnail reduction on every grid frame, which text-only benchmarks
/// skip.
/// Separated from text frames in the frame-stall record only by cost per device pixel.
#[test]
#[ignore = "opt-in performance workload"]
fn redraw_a_grid_of_pictures() {
    let (mut app, _files, width, height) = browsing("performance-pictures", View::Grid);
    let made = supply_pictures(&mut app);
    assert!(made > 0, "the grid has to be showing pictures to measure");
    let pixels = usize::try_from(width * height).expect("a window of a sane size");
    let mut bytes = buffer(width, height);
    performance::measure(
        || {
            let mut canvas = Canvas::new(&mut bytes, width, height, SCALE);
            paint::frame(&mut canvas, &app);
            u64::from(canvas.pixel(width / 2, height / 2))
        },
        pixels,
    );
}

/// Measures full TestWindow hover cost (routing, hit-testing, cursor shape, status-bar summary
/// scaling with file count) with screen_reader active.
/// Hover must not trigger full window re-description (re-describing costs tens of ms per row, ~3
/// rows/s).
#[test]
#[ignore = "opt-in performance workload"]
fn hover_from_row_to_row() {
    let (width, height) = (BASE_WIDTH, BASE_HEIGHT);
    let files = FILES * performance::scale();
    let (_files, path) = directory_of("performance-hover", files);
    let mut window = TestWindow::open(
        seeddesk_app_ui::this_application!(),
        shell::Window::new(super::TITLE, width, height),
        |desk, window| {
            super::Explorer::fixture_open(desk, window, path.clone(), path.clone())
                .expect("File Explorer's window opens on a scratch directory")
        },
    );
    window.set_scale(SCALE);
    window.screen_reader();
    let rows: Vec<_> = layout::compute(&window.app().app)
        .list
        .rows
        .iter()
        .map(|(row, _)| *row)
        .collect();
    assert!(
        rows.len() > 10,
        "the list has to be full of rows to move across"
    );
    let mut next = 0;
    performance::measure(
        || {
            window.hover(rows[next % rows.len()]);
            next += 1;
            window.painted()
        },
        files,
    );
}

/// Measures draw-thread screen-reader window description triggered on structural changes
/// (selection, scroll, filter).
/// Described controls stay bounded to the viewport while directory size scales.
#[test]
#[ignore = "opt-in performance workload"]
fn describe_the_window_to_a_screen_reader() {
    let files = FILES * performance::scale();
    let (_files, path) = directory_of("performance-describe", files);
    let mut app = App::new(
        Text::new().expect("the compiled-in font"),
        path.clone(),
        path,
    );
    app.text.set_scale(SCALE);
    app.set_view(View::List);
    app.resized(BASE_WIDTH, BASE_HEIGHT);
    super::finish_fixture_listing(&mut app);
    let describe = || {
        seeddesk_app_ui::inventory::semantic(|| {
            seeddesk_app_file_browser::inspect::inventory(&app, u32::MAX)
        })
    };
    let controls = describe().nodes.len();
    assert!(
        controls > 10,
        "the window has to be full of controls to describe"
    );
    performance::measure(|| describe().nodes.len() as u64, controls);
}

/// Guards against rebuilding the full screen-reader semantic inventory on every event-loop wake
/// while a compositor frame callback is pending after a single change.
#[test]
#[ignore = "opt-in performance workload"]
fn describe_once_across_pending_frame_wakes() {
    let (width, height) = (BASE_WIDTH, BASE_HEIGHT);
    let files = FILES * performance::scale();
    let (_files, path) = directory_of("performance-pending-frame", files);
    let mut window = TestWindow::open(
        seeddesk_app_ui::this_application!(),
        shell::Window::new(super::TITLE, width, height).paced(),
        |desk, window| {
            super::Explorer::fixture_open(desk, window, path.clone(), path.clone())
                .expect("File Explorer's window opens on a scratch directory")
        },
    );
    window.set_scale(SCALE);
    window.screen_reader();
    let id = window.window();
    // Paint one frame so `frame_pending` is armed, then hold the frame callback.
    let _ = window.repaint();
    window.hold_frames(true);
    performance::measure(
        || {
            let painted_before = window.painted();
            let described_before = window.described();
            window.with(|_, desk| desk.redraw(id));
            for _ in 0..8 {
                window.turn();
            }
            window.hold_frames(false).turn();
            window.hold_frames(true);
            assert_eq!(
                window.painted(),
                painted_before + 1,
                "one owed frame draws once the frame callback arrives"
            );
            let described = window.described() - described_before;
            assert_eq!(
                described, 1,
                "one change describes the window once across pending-frame wakes"
            );
            described
        },
        files,
    );
}

fn supply_pictures(app: &mut App) -> usize {
    app.queue_visible_work();
    let jobs = app.take_preview_jobs();
    let mut made = 0;
    for (index, job) in jobs.into_iter().enumerate() {
        app.previewed(preview::Made {
            stamp: job.stamp,
            preview: Preview::Picture(Arc::new(a_thumbnail(index))),
            original: None,
            generation: job.generation,
            look: job.look.is_some(),
            whole: job.whole,
        });
        made += 1;
    }
    made
}

/// One of a folder's photographs as a thumbnail, every file its own, in the shapes cameras and
/// phones take them in, and in a deliberately noisy pattern so downscaling reductions cannot pass
/// by accident.
fn a_thumbnail(index: usize) -> Picture {
    const SHAPES: [(i32, i32); 4] = [(4, 3), (3, 2), (3, 4), (16, 9)];
    let (across, down) = SHAPES[index % SHAPES.len()];
    let longer = across.max(down);
    let width = preview::THUMBNAIL * across / longer;
    let height = preview::THUMBNAIL * down / longer;
    let mut pixels = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        for x in 0..width {
            let red = (x * 255 / width) as u32;
            let green = (y * 255 / height) as u32;
            let blue = (((x ^ y) + index as i32) & 0xff) as u32;
            pixels.push(0xff00_0000 | (red << 16) | (green << 8) | blue); // theme-ratchet: content
        }
    }
    Picture::new(width, height, pixels).expect("a thumbnail")
}
