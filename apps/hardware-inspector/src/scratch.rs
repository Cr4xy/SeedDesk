//! A directory of a test's own, to build a machine in.
//!
//! Nothing in this app reaches `/proc` or `/sys` by name: every reading is
//! taken from a [`crate::machine::Machine`] that was told where its root is. So
//! a test builds a whole computer out of ordinary files — a battery, a second
//! graphics card, a disk whose model the kernel left blank — and watches the
//! real code describe it.

use std::fs;
use std::path::Path;

use seeddesk_app_services::regional::{Language, Preferences, Region};
use seeddesk_app_storage::owned_work::OwnedWorkSlot;
use seeddesk_app_storage::test_support::Directory;
use seeddesk_app_window::shell::calloop::channel;
use seeddesk_app_window::shell::{self, test::TestWindow};
use seeddesk_ui::TextFieldModifiers;

use crate::app::{App, Key, ScanFailure};
use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::machine::Machine;
use crate::report::{Category, Group, Report, Row};

pub struct Scratch {
    directory: Directory,
}

impl Scratch {
    #[track_caller]
    pub fn new(name: &str) -> Self {
        Self {
            directory: Directory::new(&format!("hardware-inspector-{name}")),
        }
    }

    pub fn path(&self) -> &Path {
        &self.directory.path
    }

    pub fn machine(&self) -> Machine {
        Machine::at(self.path())
    }

    #[track_caller]
    pub fn write(&self, relative: &str, contents: &str) {
        self.write_bytes(relative, contents.as_bytes());
    }

    #[track_caller]
    pub fn write_bytes(&self, relative: &str, contents: &[u8]) {
        let path = self.path().join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("a scratch directory");
        }
        seeddesk_atomic_file::write(path, contents).expect("write a scratch file");
    }

    #[track_caller]
    pub fn write_all(&self, files: &[(&str, &str)]) {
        for (relative, contents) in files {
            self.write(relative, contents);
        }
    }

    #[track_caller]
    pub fn write_under(&self, prefix: &str, files: &[(&str, &str)]) {
        for (relative, contents) in files {
            self.write(&format!("{prefix}/{relative}"), contents);
        }
    }

    #[track_caller]
    pub fn directory(&self, relative: &str) {
        fs::create_dir_all(self.path().join(relative)).expect("a scratch directory");
    }

    #[track_caller]
    pub fn directories(&self, dirs: &[&str]) {
        for relative in dirs {
            self.directory(relative);
        }
    }

    #[track_caller]
    pub fn link(&self, relative: &str, target: &str) {
        let path = self.path().join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("a scratch directory");
        }
        std::os::unix::fs::symlink(target, path).expect("a scratch link");
    }
}

#[track_caller]
pub fn row<'a>(group: &'a Group, label: &str) -> &'a Row {
    group
        .rows
        .iter()
        .find(|row| row.label == label)
        .unwrap_or_else(|| panic!("no {label} row in {}", group.title))
}

#[track_caller]
pub fn value<'a>(group: &'a Group, label: &str) -> &'a str {
    row(group, label).value.as_str()
}

pub fn maybe_value<'a>(group: &'a Group, label: &str) -> Option<&'a str> {
    group
        .rows
        .iter()
        .find(|row| row.label == label)
        .map(|row| row.value.as_str())
}

#[track_caller]
pub fn group<'a>(category: &'a Category, title: &str) -> &'a Group {
    category
        .groups
        .iter()
        .find(|group| group.title == title)
        .unwrap_or_else(|| panic!("no {title} group in {}", category.id))
}

pub fn centre(area: Rect) -> (f64, f64) {
    (
        f64::from(area.x + area.width / 2),
        f64::from(area.centre_y()),
    )
}

pub fn german() -> Preferences {
    Preferences {
        language: Language::German,
        language_selected: true,
        region: Some(Region::Germany),
        ..Preferences::default()
    }
}

pub struct Painted {
    pub bytes: Vec<u8>,
    pub width: i32,
    pub height: i32,
}

impl Painted {
    #[track_caller]
    pub fn of(app: &App) -> Self {
        let frame = Self::scaled(app, 1);
        seeddesk_app_media::frame_png::keep(&frame.bytes, frame.width, frame.height, 1);
        frame
    }

    #[track_caller]
    pub fn scaled(app: &App, scale: i32) -> Self {
        let (width, height) = (app.width * scale, app.height * scale);
        let mut bytes = vec![0_u8; usize::try_from(width * height * 4).expect("a window")];
        {
            let mut canvas = Canvas::new(&mut bytes, width, height, scale);
            crate::paint::frame(&mut canvas, app);
        }
        Self {
            bytes,
            width,
            height,
        }
    }

    #[track_caller]
    pub fn pixel(&mut self, x: i32, y: i32) -> u32 {
        Canvas::new(&mut self.bytes, self.width, self.height, 1).pixel(x, y)
    }

    #[track_caller]
    pub fn ink(&mut self, area: Rect, background: u32) -> usize {
        (area.y..area.bottom())
            .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
            .filter(|(x, y)| self.pixel(*x, *y) != background)
            .count()
    }

    #[track_caller]
    pub fn holds(&mut self, area: Rect, colour: u32) -> bool {
        (area.y..area.bottom()).any(|y| (area.x..area.right()).any(|x| self.pixel(x, y) == colour))
    }
}

#[track_caller]
pub fn open_inspector(app: App) -> TestWindow<crate::Inspector> {
    let (width, height) = (app.width, app.height);
    let (scanned, _replies) = channel::channel();
    TestWindow::open(
        seeddesk_app_ui::this_application!(),
        shell::Window::new(crate::locale::text(crate::TITLE), width, height),
        |_, _| crate::Inspector {
            app,
            scanned,
            scan: OwnedWorkSlot::default(),
            panes: None,
            activation: None,
        },
    )
}

impl App {
    #[track_caller]
    pub fn select_id(&mut self, id: &str) {
        let index = self
            .report
            .position(id)
            .unwrap_or_else(|| panic!("a {id} page"));
        self.select(index);
    }

    #[track_caller]
    pub fn select_longest(&mut self) {
        let longest = (0..self.report.categories.len())
            .max_by_key(|index| self.report.categories[*index].rows())
            .expect("a page");
        self.select(longest);
    }

    pub fn plain_key(&mut self, key: Key) -> bool {
        self.key(key, TextFieldModifiers::default(), None)
    }

    pub fn type_key(&mut self, text: &str) -> bool {
        self.key(Key::Character, TextFieldModifiers::default(), Some(text))
    }

    pub fn ctrl_key(&mut self, key: Key, text: Option<&str>) -> bool {
        self.key(
            key,
            TextFieldModifiers {
                control: true,
                ..TextFieldModifiers::default()
            },
            text,
        )
    }

    pub fn move_to(&mut self, x: i32, y: i32) -> bool {
        self.pointer_moved(f64::from(x), f64::from(y))
    }

    pub fn click_at(&mut self, x: i32, y: i32) {
        self.move_to(x, y);
        self.press();
        self.release();
    }

    pub fn search_for(&mut self, query: &str) {
        self.search.insert(query);
        self.rebuild();
    }

    #[track_caller]
    pub fn finish_scan(&mut self, result: Result<Report, ScanFailure>) {
        let (epoch, _) = self.take_scan().expect("requested scan");
        self.scan_finished(epoch, result);
    }
}
