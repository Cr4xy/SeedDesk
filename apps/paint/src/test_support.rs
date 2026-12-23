//! Shared test fixtures, harnesses, and input helpers for Paint.

use std::cell::RefCell;
use std::io::Write;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc;

use seeddesk_app_documents::document::save_order::{Intent, Owner};
use seeddesk_app_documents::document::SaveScript;
use seeddesk_app_services::file_question;
use seeddesk_app_widgets::keys::Key;
use seeddesk_app_window::shell::{
    self, test::TestWindow, TabletCapabilities, TabletToolEvent, TabletToolEventKind, TabletToolId,
    TabletToolSample, TabletToolType,
};
use seeddesk_ui::appearance::{self, Snapshot};

use crate::app::{App, Floating, KeyPress};
use crate::formats;
use crate::image::Image;
use crate::recovery;
use crate::{Paint, Text, INITIAL_HEIGHT, INITIAL_WIDTH, TITLE};

pub const RED: u32 = 0xffff_0000; // theme-ratchet: content
pub const BLUE: u32 = 0xff00_00ff; // theme-ratchet: content
pub const GIB: u64 = 1 << 30;

pub type HeldWork<J, R> = Rc<RefCell<Vec<(J, mpsc::Sender<R>)>>>;

#[track_caller]
pub fn started_app() -> App {
    let mut app = App::start().expect("a window");
    app.resized(INITIAL_WIDTH, INITIAL_HEIGHT, 1);
    app
}

#[track_caller]
pub fn open_window() -> TestWindow<Paint> {
    open_window_with(
        crate::messages::text(TITLE),
        INITIAL_WIDTH,
        INITIAL_HEIGHT,
        || App::start().expect("a picture"),
    )
}

#[track_caller]
pub fn open_window_with(
    title: impl Into<String>,
    width: i32,
    height: i32,
    build_app: impl FnOnce() -> App,
) -> TestWindow<Paint> {
    TestWindow::open(
        seeddesk_app_ui::this_application!(),
        shell::Window::new(title, width, height),
        |desk, window| Paint {
            pending_paste: Default::default(),
            pending_drop: None,
            copy_intent: None,
            follower: None,
            app: build_app(),
            text: Text::new().expect("compiled fonts"),
            window,
            opened: desk.now(),
        },
    )
}

/// A picture whose neighbouring pixels differ, so that it takes more room the finer it is kept.
pub fn shaded_picture(width: i32, height: i32) -> Image {
    let pixels = (0..width * height)
        .map(|index| {
            let (x, y) = ((index % width) as u32, (index / width) as u32);
            let mixed = (x * 7 + y * 13) ^ (x * y);
            0xff00_0000 | (x & 0xff) << 16 | (y & 0xff) << 8 | (mixed & 0xff) // theme-ratchet: content
        })
        .collect();
    Image::from_argb(width, height, pixels).expect("a picture")
}

pub fn at(app: &App, x: i32, y: i32) -> (f64, f64) {
    app.placement()
        .window_point(f64::from(x) + 0.5, f64::from(y) + 0.5)
}

pub fn moved(app: &mut App, x: i32, y: i32) {
    let point = at(app, x, y);
    app.pointer_moved(point.0, point.1);
}

pub fn named(key: Key) -> KeyPress {
    KeyPress {
        named: Some(key),
        ..KeyPress::default()
    }
}

pub fn hold_work<J: Clone + Send + 'static, R: Send + 'static>(
    lane: &mut crate::work::Lane<J, R>,
) -> HeldWork<J, R> {
    let held: HeldWork<J, R> = Default::default();
    let kept = Rc::clone(&held);
    lane.executor = Some(Box::new(move |job| {
        let (send, receive) = mpsc::channel();
        kept.borrow_mut().push((job, send));
        receive
    }));
    held
}

pub fn plain_floating(image: Image, x: i32, y: i32) -> Floating {
    Floating {
        image,
        x,
        y,
        lifted: None,
        origin: None,
    }
}

pub fn plain_recovery_copy(image: Image) -> recovery::Copy {
    recovery::Copy {
        image,
        draft: None,
        selection: None,
        floating: None,
        shape: None,
        origin_shape: None,
        before: None,
    }
}

#[track_caller]
pub fn offered_clipboard_image(app: &App) -> Image {
    let offered = app.prepared_copy_for_test().expect("something was offered");
    formats::decode(offered).expect("it is a picture")
}

#[track_caller]
pub fn finish_scripted_save(script: &SaveScript, app: &mut App, path: &Path) {
    script
        .take_resolution()
        .expect("pending save resolution")
        .finish(Ok(path.to_path_buf()));
    app.tick(0);
    script.take_write().expect("pending save write").finish();
    app.tick(0);
}

#[track_caller]
pub fn publish_external(owner: &Owner, path: &Path, bytes: &[u8]) {
    let other = owner.admit(path, Intent::capture()).unwrap();
    let mut stage = seeddesk_atomic_file::Replacing::create(other.destination()).unwrap();
    stage.write_all(bytes).unwrap();
    assert!(other.publish(stage).unwrap());
}

pub fn chose_file(path: &Path) -> file_question::Answer {
    file_question::Answer::Files {
        files: vec![path.to_path_buf()],
        replace: Vec::new(),
        filter: 0,
    }
}

pub fn tablet_event(
    tool: TabletToolId,
    tool_type: TabletToolType,
    kind: TabletToolEventKind,
    at: (f64, f64),
    pressure: f64,
    tilt: Option<(f64, f64)>,
) -> TabletToolEvent {
    TabletToolEvent {
        tool,
        tool_type,
        capabilities: TabletCapabilities {
            pressure: true,
            tilt: tilt.is_some(),
            ..Default::default()
        },
        hardware_serial: None,
        hardware_id: None,
        time: 1,
        kind,
        changed: Default::default(),
        sample: TabletToolSample {
            position: Some(at),
            pressure: Some(pressure),
            tilt,
            proximity: true,
            down: true,
            ..Default::default()
        },
    }
}

/// Panic-safe guard that restores the thread-local [`appearance`] snapshot on drop.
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
