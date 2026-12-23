//! Shared test harnesses, builders, pixel buffers, and deterministic fixtures for SeedTerm.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_storage::test_support::{Directory, TestEnvironment};
use seeddesk_app_window::shell::test::TestWindow;

use crate::app::{App, Effect, PasteDestination};
use crate::geom::Rect;
use crate::keys::{Key, Modifiers};
use crate::layout;
use crate::screen::Screen;
use crate::{Pane, Terminal};

#[track_caller]
pub(crate) fn app(width: i32, height: i32) -> App {
    let mut app = App::for_test();
    app.resized(width, height);
    app
}

#[track_caller]
pub(crate) fn window() -> App {
    app(800, 500)
}

#[track_caller]
pub(crate) fn scrolled_window() -> App {
    let mut app = window();
    fill_scrollback(&mut app, 100, "line\r\n");
    let grid = layout::compute(&app).grid;
    app.pointer_moved(f64::from(grid.x + 1), f64::from(grid.y + 1));
    app
}

#[track_caller]
pub(crate) fn test_window() -> TestWindow<Terminal> {
    TestWindow::open(
        seeddesk_app_ui::this_application!(),
        crate::new_window(),
        |_, first| {
            let mut terminal = Terminal::new(None, crate::startup::Pool::default());
            terminal.panes.push(Pane {
                window: first,
                app: App::for_test(),
                flash_until: None,
                appearance_stamp: (0, 0, false),
                last_controls_revision: None,
                last_text_stamp: None,
            });
            terminal
        },
    )
}

#[track_caller]
pub(crate) fn pane_app(window: &TestWindow<Terminal>) -> &App {
    &window.app().panes[0].app
}

#[track_caller]
pub(crate) fn pane_app_mut(window: &mut TestWindow<Terminal>) -> &mut App {
    &mut window.app_mut().panes[0].app
}

#[track_caller]
pub(crate) fn screen_of(app: &App) -> &Screen {
    &app.tab().expect("a tab").screen
}

#[track_caller]
pub(crate) fn write(app: &mut App, text: &str) {
    app.tab_mut().expect("a tab").screen.feed(text.as_bytes());
}

#[track_caller]
pub(crate) fn fill_scrollback(app: &mut App, count: usize, line: &str) {
    let screen = &mut app.tab_mut().expect("a tab").screen;
    for _ in 0..count {
        screen.feed(line.as_bytes());
    }
}

pub(crate) fn plain() -> Modifiers {
    Modifiers::default()
}

pub(crate) fn control() -> Modifiers {
    Modifiers {
        control: true,
        ..Modifiers::default()
    }
}

pub(crate) fn shift() -> Modifiers {
    Modifiers {
        shift: true,
        ..Modifiers::default()
    }
}

pub(crate) fn alt() -> Modifiers {
    Modifiers {
        alt: true,
        ..Modifiers::default()
    }
}

pub(crate) fn control_shift() -> Modifiers {
    Modifiers {
        control: true,
        shift: true,
        ..Modifiers::default()
    }
}

pub(crate) fn type_chars(app: &mut App, text: &str) {
    let mut buffer = [0_u8; 4];
    for character in text.chars() {
        app.key(
            Key::Character,
            plain(),
            Some(character.encode_utf8(&mut buffer)),
        );
    }
}

#[track_caller]
pub(crate) fn point_at_cell(app: &mut App, row: usize, column: usize) {
    let area = layout::compute(app).cell_box(row, column, 1);
    app.pointer_moved(f64::from(area.x) + 1.0, f64::from(area.y) + 1.0);
}

#[track_caller]
pub(crate) fn click_cell(app: &mut App, row: usize, column: usize, clicks: u32) {
    point_at_cell(app, row, column);
    app.press(clicks);
    app.release();
}

#[track_caller]
pub(crate) fn click_rect(app: &mut App, area: Rect) {
    let (x, y) = area.middle();
    app.pointer_moved(x, y);
    app.press(1);
    app.release();
}

#[track_caller]
pub(crate) fn paste_request(app: &mut App) -> PasteDestination {
    app.take_effects();
    app.key(Key::Character, control_shift(), Some("v"));
    app.take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::RequestPaste(destination) => Some(destination),
            _ => None,
        })
        .expect("the paste asked for the clipboard")
}

/// An owned RGBA frame buffer for paint and box-drawing assertions.
pub(crate) struct CanvasBuffer {
    pub bytes: Vec<u8>,
    pub width: i32,
    pub height: i32,
}

impl CanvasBuffer {
    #[track_caller]
    pub(crate) fn new(width: i32, height: i32) -> Self {
        Self {
            bytes: vec![0; usize::try_from(width * height * 4).expect("positive buffer size")],
            width,
            height,
        }
    }

    #[track_caller]
    pub(crate) fn cleared(width: i32, height: i32, background: u32) -> Self {
        let mut buffer = Self::new(width, height);
        buffer.canvas().clear(background);
        buffer
    }

    #[track_caller]
    pub(crate) fn paint_app(app: &mut App) -> Self {
        let mut buffer = Self::new(app.width, app.height);
        crate::paint::frame(&mut buffer.canvas(), app);
        seeddesk_app_media::frame_png::keep(&buffer.bytes, buffer.width, buffer.height, 1);
        buffer
    }

    #[track_caller]
    pub(crate) fn canvas(&mut self) -> Canvas<'_> {
        crate::paint::canvas(&mut self.bytes, self.width, self.height)
    }

    #[track_caller]
    pub(crate) fn pixel(&self, x: i32, y: i32) -> u32 {
        let offset = usize::try_from((y * self.width + x) * 4).expect("inside the buffer");
        u32::from_le_bytes(self.bytes[offset..offset + 4].try_into().expect("four"))
    }

    #[track_caller]
    pub(crate) fn inked(&self, x: i32, y: i32, background: u32) -> bool {
        self.pixel(x, y) != background
    }

    #[track_caller]
    pub(crate) fn ink(&self, area: Rect, background: u32) -> usize {
        (area.y..area.bottom())
            .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
            .filter(|(x, y)| self.inked(*x, *y, background))
            .count()
    }
}

/// An auto-cleaned scratch directory paired with its canonical path as the kernel reports it.
/// Declare before any `Pty` or `App` using it so reverse drop order ends processes first.
#[track_caller]
pub(crate) fn canonical_dir(purpose: &str) -> (Directory, PathBuf) {
    let dir = Directory::new(purpose);
    let path = std::fs::canonicalize(&dir.path).expect("canonical scratch directory");
    (dir, path)
}

#[track_caller]
pub(crate) fn write_executable(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent directory");
    }
    seeddesk_atomic_file::write(path, content).expect("write executable fixture");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .expect("mark fixture executable");
}

static MANUAL_CLOCK: OnceLock<Mutex<Instant>> = OnceLock::new();

/// Process-global manual UI clock installed only inside an `isolated_test` subprocess.
pub(crate) struct ManualClock;

impl ManualClock {
    #[track_caller]
    pub(crate) fn install(_env: &TestEnvironment, start: Instant) {
        MANUAL_CLOCK
            .set(Mutex::new(start))
            .expect("manual clock installed once per isolated process");
        seeddesk_ui::clock::install(seeddesk_ui::clock::Source {
            behaviour: Self::now,
            measurement: Self::now,
            measurement_wall: || SystemTime::UNIX_EPOCH,
        });
    }

    #[track_caller]
    pub(crate) fn now() -> Instant {
        *MANUAL_CLOCK
            .get()
            .expect("manual clock installed")
            .lock()
            .unwrap()
    }

    #[track_caller]
    pub(crate) fn advance(by: Duration) {
        *MANUAL_CLOCK
            .get()
            .expect("manual clock installed")
            .lock()
            .unwrap() += by;
    }
}
