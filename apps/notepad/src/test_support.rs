//! Shared test fixtures, harnesses, window builders, and input helpers for Notepad.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_services::file_question::{stand_in, Answer, Question};
use seeddesk_app_services::regional::{self, Language, Preferences, Region};
use seeddesk_app_storage::test_support::Directory;
use seeddesk_app_window::shell::{self, test::TestWindow, Application, Launches};
use seeddesk_ui::appearance::{self, Snapshot};
use seeddesk_ui::TextFieldModifiers;

use crate::app::{App, Key, KeyPress};
use crate::font::Fonts;
use crate::highlight::{Carry, Syntax, Token};
use crate::owner;
use crate::store::{Record, Store};
use crate::view::{self, Layout};
use crate::{Notepad, INITIAL_HEIGHT, INITIAL_WIDTH, TITLE};

pub struct ScratchStore {
    _dir: Directory,
    pub root: PathBuf,
}

impl ScratchStore {
    #[track_caller]
    pub fn new(name: &str) -> Self {
        let dir = Directory::new(&format!("notepad-{name}"));
        let root = dir.path.clone();
        Self { _dir: dir, root }
    }

    /// Reserve a non-pre-created store root below a fresh scratch directory
    /// (for tests exercising `Store::open` directory creation or symlink refusal).
    #[track_caller]
    pub fn uncreated(name: &str) -> Self {
        let dir = Directory::new(&format!("notepad-store-{name}"));
        let root = dir.join("store");
        Self { _dir: dir, root }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub fn content_path(&self, id: &str) -> PathBuf {
        self.root.join("content").join(format!("{id}.txt"))
    }
}

#[track_caller]
pub fn open_store(name: &str) -> (Store, ScratchStore) {
    let scratch = ScratchStore::uncreated(name);
    let store = Store::open(scratch.root.clone()).expect("the scratch store opens");
    (store, scratch)
}

#[track_caller]
pub fn open_adopted_store(name: &str) -> (Store, ScratchStore, Record) {
    let (mut store, scratch) = open_store(name);
    let record = store.adopt().expect("adoption succeeds").remove(0);
    (store, scratch, record)
}

#[track_caller]
pub fn open_app(root: &Path) -> App {
    App::start(Store::open(root.to_path_buf()).expect("a store")).expect("a window")
}

/// Release `app`'s store claim and drop `app` without calling `finish()`, then
/// start a fresh [`App`] on `scratch.root` (simulating restart / crash recovery).
#[track_caller]
pub fn reopen_after_release(mut app: App, scratch: &ScratchStore) -> App {
    app.store.release();
    drop(app);
    open_app(&scratch.root)
}

#[track_caller]
pub fn open_window(app: App) -> TestWindow<Notepad> {
    open_window_with(app, TITLE, INITIAL_WIDTH, INITIAL_HEIGHT, None)
}

#[track_caller]
pub fn open_window_sized(app: App, width: i32, height: i32) -> TestWindow<Notepad> {
    open_window_with(app, TITLE, width, height, None)
}

#[track_caller]
pub fn open_window_with(
    mut app: App,
    title: impl Into<String>,
    width: i32,
    height: i32,
    owner: Option<owner::Owner>,
) -> TestWindow<Notepad> {
    TestWindow::open(
        seeddesk_app_ui::this_application!(),
        shell::Window::new(title, width, height),
        |_, window| {
            let mut fonts = Fonts::load().expect("the embedded fonts");
            let layout = view::layout(&mut app, &mut fonts);
            Notepad {
                app: crate::measured::Measured::new(app),
                fonts,
                layout,
                laid_for: None,
                window,
                logical: (width, height),
                scale: 1,
                launches: Launches::default(),
                started: Vec::new(),
                pending_paste: Default::default(),
                activation: None,
                owner,
            }
        },
    )
}

#[track_caller]
pub fn open_viewer(owner: Option<owner::Owner>) -> TestWindow<Notepad> {
    open_window_with(
        App::start(Store::unkept()).expect("a viewer"),
        TITLE,
        INITIAL_WIDTH,
        INITIAL_HEIGHT,
        owner,
    )
}

pub fn run_window_command(window: &mut TestWindow<Notepad>, command: u32) -> bool {
    window.with(|notepad, desk| notepad.command(desk, notepad.window, command))
}

pub fn typed(text: &str) -> KeyPress {
    KeyPress {
        text: Some(text.to_owned()),
        ..KeyPress::default()
    }
}

pub fn shortcut(letter: char) -> KeyPress {
    KeyPress {
        letter: Some(letter),
        modifiers: TextFieldModifiers {
            control: true,
            ..TextFieldModifiers::default()
        },
        ..KeyPress::default()
    }
}

pub fn named(named: Key) -> KeyPress {
    KeyPress {
        named: Some(named),
        ..KeyPress::default()
    }
}

pub fn shifted(named: Key) -> KeyPress {
    KeyPress {
        named: Some(named),
        modifiers: TextFieldModifiers {
            shift: true,
            ..TextFieldModifiers::default()
        },
        ..KeyPress::default()
    }
}

pub fn ctrl_named(named: Key) -> KeyPress {
    KeyPress {
        named: Some(named),
        modifiers: TextFieldModifiers {
            control: true,
            ..TextFieldModifiers::default()
        },
        ..KeyPress::default()
    }
}

pub fn alt_named(named: Key) -> KeyPress {
    KeyPress {
        named: Some(named),
        modifiers: TextFieldModifiers {
            alt: true,
            ..TextFieldModifiers::default()
        },
        ..KeyPress::default()
    }
}

pub fn type_text(app: &mut App, text: &str) {
    for character in text.chars() {
        if character == '\n' {
            app.key(&named(Key::Enter));
        } else {
            app.key(&typed(&character.to_string()));
        }
    }
}

#[track_caller]
pub fn open_file(
    app: &mut App,
    scratch: &ScratchStore,
    name: &str,
    contents: impl AsRef<[u8]>,
) -> PathBuf {
    let path = scratch.path(name);
    seeddesk_atomic_file::write(&path, contents).expect("a file");
    app.open_path(&path);
    app.finish_open_for_test();
    path
}

#[track_caller]
pub fn opened_app(
    category: &str,
    file: &str,
    contents: impl AsRef<[u8]>,
) -> (App, ScratchStore, PathBuf) {
    let (mut app, scratch) = App::scratch(category);
    let path = open_file(&mut app, &scratch, file, contents);
    (app, scratch, path)
}

#[track_caller]
pub fn comparing_app(
    category: &str,
    file: &str,
    initial: &str,
    changed: &str,
) -> (App, ScratchStore, PathBuf) {
    let (mut app, scratch, path) = opened_app(category, file, initial);
    seeddesk_atomic_file::write(&path, changed).expect("the file changed");
    app.show_differences();
    app.finish_comparison_for_test();
    (app, scratch, path)
}

pub fn drain_store(app: &mut App) {
    while app.store.step_for_test() {}
    app.store_woke();
}

/// Replace directory `name` under `scratch.root` with a regular file so writes
/// into it fail even under elevated permissions; retain it under `retained-<name>`.
#[track_caller]
pub fn block_dir_with_file(scratch: &ScratchStore, name: &str) {
    std::fs::rename(
        scratch.path(name),
        scratch.path(&format!("retained-{name}")),
    )
    .expect("retain the stored directory");
    seeddesk_atomic_file::write(scratch.path(name), b"not a directory")
        .expect("block directory writes");
}

#[track_caller]
pub fn restore_blocked_dir(scratch: &ScratchStore, name: &str) {
    std::fs::remove_file(scratch.path(name)).expect("remove the blocker");
    std::fs::rename(
        scratch.path(&format!("retained-{name}")),
        scratch.path(name),
    )
    .expect("restore the stored directory");
}

/// Replace file `name` under `scratch.root` with a directory so atomic writes
/// over it fail; retain it under `retained-<name>`.
#[track_caller]
pub fn block_file_with_dir(scratch: &ScratchStore, name: &str) {
    std::fs::rename(
        scratch.path(name),
        scratch.path(&format!("retained-{name}")),
    )
    .expect("retain the file");
    std::fs::create_dir(scratch.path(name)).expect("block file writes");
}

#[track_caller]
pub fn restore_blocked_file(scratch: &ScratchStore, name: &str) {
    std::fs::remove_dir(scratch.path(name)).expect("remove the blocker");
    std::fs::rename(
        scratch.path(&format!("retained-{name}")),
        scratch.path(name),
    )
    .expect("restore the file");
}

/// Captures File Explorer questions on this thread in a waiting state until answered with
/// `stand_in::answer_waiting`.
pub fn file_explorer() -> (Rc<RefCell<Vec<Question>>>, stand_in::Guard) {
    let asked = Rc::new(RefCell::new(Vec::new()));
    let kept = Rc::clone(&asked);
    let guard = stand_in::answering(move |question| {
        kept.borrow_mut().push(question.clone());
        None
    });
    (asked, guard)
}

pub fn chose(path: &Path) -> Answer {
    Answer::Files {
        files: vec![path.to_path_buf()],
        replace: Vec::new(),
        filter: 0,
    }
}

pub fn chose_replacing(path: &Path) -> Answer {
    Answer::Files {
        files: vec![path.to_path_buf()],
        replace: vec![path.to_path_buf()],
        filter: 0,
    }
}

#[track_caller]
pub fn answer_explorer(app: &mut App, answer: Answer) {
    assert!(stand_in::answer_waiting(answer), "File Explorer was asked");
    app.tick(Instant::now());
}

#[track_caller]
pub fn measure(app: &mut App, width: i32, height: i32, scale: i32) -> (Layout, Fonts) {
    app.resized(width, height, scale);
    let mut fonts = Fonts::load().expect("the embedded face is a font");
    let layout = view::layout(app, &mut fonts);
    (layout, fonts)
}

#[track_caller]
pub fn measured(app: &mut App) -> Layout {
    measure(app, INITIAL_WIDTH, INITIAL_HEIGHT, 1).0
}

/// Allocate a zeroed BGRA pixel buffer for `width × height`.
#[track_caller]
pub fn rgba_buffer(width: i32, height: i32) -> Vec<u8> {
    vec![0; usize::try_from(width * height * 4).expect("a test window fits in memory")]
}

#[track_caller]
pub fn paint_measured(app: &App, layout: &Layout, fonts: &mut Fonts) -> Vec<u8> {
    let mut bytes = rgba_buffer(app.width, app.height);
    {
        let mut canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        view::paint(app, layout, fonts, &mut canvas);
    }
    seeddesk_app_media::frame_png::keep(&bytes, app.width, app.height, 1);
    bytes
}

#[track_caller]
pub fn paint_frame(app: &mut App, fonts: &mut Fonts) -> (Layout, Vec<u8>) {
    let layout = view::layout(app, fonts);
    let bytes = paint_measured(app, &layout, fonts);
    (layout, bytes)
}

/// Count pixels in `area` whose ARGB value matches `pred`.
pub fn count_pixels(canvas: &Canvas, area: Rect, pred: impl Fn(u32) -> bool) -> usize {
    (area.y..area.bottom())
        .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
        .filter(|(x, y)| pred(canvas.pixel(*x, *y)))
        .count()
}

pub fn click_at(app: &mut App, layout: &Layout, x: f64, y: f64, time: u32) {
    app.pointer_moved(layout, x, y);
    app.pointer_pressed(layout, time, false);
    app.pointer_released(layout);
}

pub fn click_rect(app: &mut App, layout: &Layout, rect: Rect) {
    let (x, y) = rect.middle();
    click_at(app, layout, x, y, 100);
}

pub struct AppearanceGuard(Snapshot);

impl AppearanceGuard {
    pub fn new() -> Self {
        Self(appearance::current())
    }

    pub fn adopt_with(&self, edit: impl FnOnce(&mut Snapshot)) {
        let mut next = self.0.clone();
        edit(&mut next);
        appearance::adopt(next);
    }
}

impl Drop for AppearanceGuard {
    fn drop(&mut self) {
        appearance::adopt(self.0.clone());
    }
}

pub fn preferences(language: Language) -> Preferences {
    Preferences {
        language,
        region: Some(Region::UnitedStates),
        ..Preferences::default()
    }
}

pub fn with_language<R>(language: Language, f: impl FnOnce() -> R) -> R {
    regional::with_preferences(&preferences(language), f)
}

#[track_caller]
pub fn highlight_pieces(syntax: Syntax, text: &str, carry: Carry) -> (Vec<(&str, Token)>, Carry) {
    let (pieces, next) = crate::highlight::line(syntax, text, carry);
    let mut end = 0;
    for (range, _) in &pieces {
        assert!(range.start >= end, "{text}: pieces stand in order");
        end = range.end;
    }
    (
        pieces
            .into_iter()
            .map(|(range, token)| (&text[range], token))
            .collect(),
        next,
    )
}

#[track_caller]
pub fn highlight_of(syntax: Syntax, text: &str) -> Vec<(&str, Token)> {
    let mut found = highlight_pieces(syntax, text, Carry::Nothing).0;
    found.retain(|(_, token)| *token != Token::Punctuation);
    found
}
