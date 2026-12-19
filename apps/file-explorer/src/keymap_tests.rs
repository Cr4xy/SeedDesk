//! Shortcuts match the layout's keysym from [`keys::pressed`], not the physical keycode (e.g.
//! German QWERTZ swaps Y and Z so Ctrl+physical-Y undoes).
//! Verifies German-keymap undo directly by compiling layouts with libxkbcommon through the real
//! worker onto disk.

use super::{Keysym, Modifiers};
use seeddesk_app_file_browser::app::{App, Request};
use seeddesk_app_file_browser::keys::{self, Key};
use seeddesk_app_file_browser::places::{Discovered, Finding};
use seeddesk_app_file_browser::test_support;
use seeddesk_app_file_browser::text::Text;
use seeddesk_app_file_browser::worker::{self, Event};
use seeddesk_ui::TextFieldModifiers;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex};
use std::time::Duration;
use xkbcommon::xkb;

/// Where two keys and Control sit on the keyboard, as the kernel numbers them.
const KEY_LEFTCTRL: u32 = 29;
const KEY_Y: u32 = 21;
const KEY_Z: u32 = 44;

/// One layout's keymap, compiled from the system's keyboard descriptions and
/// then handed over as text, which is how a Wayland window receives it.
fn keyboard(layout: &str) -> xkb::State {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let described = xkb::Keymap::new_from_names(
        &context,
        "evdev",
        "pc105",
        layout,
        "",
        None,
        xkb::COMPILE_NO_FLAGS,
    )
    .unwrap_or_else(|| panic!("the system describes the {layout} layout"));
    let sent = described.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    let keymap = xkb::Keymap::new_from_string(
        &context,
        sent,
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::COMPILE_NO_FLAGS,
    )
    .expect("the window compiles the keymap it was sent");
    xkb::State::new(&keymap)
}

fn control() -> Modifiers {
    Modifiers {
        ctrl: true,
        ..Modifiers::default()
    }
}

fn with_control(state: &mut xkb::State, key: u32) -> (Keysym, Option<String>) {
    let control_key = xkb::Keycode::new(KEY_LEFTCTRL + 8);
    state.update_key(control_key, xkb::KeyDirection::Down);
    let code = xkb::Keycode::new(key + 8);
    let keysym = state.key_get_one_sym(code);
    let text = state.key_get_utf8(code);
    state.update_key(control_key, xkb::KeyDirection::Up);
    (keysym, (!text.is_empty()).then_some(text))
}

/// Hang-only safety timeout (file work takes milliseconds); 120s avoids false failures on starved
/// hosts while turning deadlocked workers into explicit errors.
const WORKER_HANG_GUARD: Duration = Duration::from_secs(120);

struct Window {
    app: App,
    requests: Option<mpsc::Sender<Request>>,
    events: mpsc::Receiver<Event>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// Told once the worker thread's loop has returned.
    ended: mpsc::Receiver<()>,
}

impl Window {
    fn open(directory: &Path) -> Self {
        let (requests, received) = mpsc::channel::<Request>();
        let (sender, events) = mpsc::channel::<Event>();
        let (finished, ended) = mpsc::channel::<()>();
        let sender = Mutex::new(sender);
        let worker = std::thread::spawn(move || {
            worker::run(&received, &move |event| {
                sender.lock().expect("the event sender").send(event).is_ok()
            });
            let _ = finished.send(());
        });
        let mut window = Self {
            app: App::new(
                Text::new().expect("the font"),
                directory.to_owned(),
                directory.to_owned(),
            ),
            requests: Some(requests),
            events,
            worker: Some(worker),
            ended,
        };
        window.settle();
        window
    }

    /// Runs pending browser requests through the worker until idle; disk fullness is out of scope
    /// for this test.
    fn settle(&mut self) {
        loop {
            let requests = self.app.take_requests();
            if requests.is_empty() {
                return;
            }
            for request in requests {
                match request {
                    Request::Space { .. }
                    | Request::SpaceMeasured { .. }
                    | Request::CancelMainListing => {}
                    Request::DiscoverPlaces { home, generation } => {
                        assert_eq!(home, self.app.home);
                        assert!(self.app.worker_event(Event::PlacesDiscovered(Discovered {
                            scope: home,
                            generation,
                            finding: Finding::Settings(Ok(Vec::new())),
                        })));
                    }
                    request @ Request::ListDirectory { .. } => {
                        self.requests
                            .as_ref()
                            .expect("the worker is running")
                            .send(request)
                            .expect("the worker takes the listing");
                        match self.events.recv_timeout(WORKER_HANG_GUARD) {
                            Ok(event @ Event::DirectoryListed { .. }) => {
                                self.app.worker_event(event);
                            }
                            Ok(event) => panic!("listing answered with {event:?}"),
                            Err(error) => panic!("the listing worker did not answer: {error}"),
                        }
                    }
                    request @ Request::FileOperation(_) => {
                        let asked = format!("{request:?}");
                        self.requests
                            .as_ref()
                            .expect("the worker is running")
                            .send(request)
                            .expect("the worker takes the request");
                        while self.app.file_operation_pending() {
                            match self.events.recv_timeout(WORKER_HANG_GUARD) {
                                Ok(Event::FileOperation { identity, event }) => {
                                    assert!(self.app.file_operation_event(identity, *event));
                                }
                                Ok(event) => panic!("file work answered with {event:?}"),
                                Err(mpsc::RecvTimeoutError::Timeout) => panic!(
                                    "the worker never answered {asked} within \
                                 {WORKER_HANG_GUARD:?}: it hangs"
                                ),
                                Err(mpsc::RecvTimeoutError::Disconnected) => {
                                    panic!("the worker ended without answering {asked}")
                                }
                            }
                        }
                    }
                    request => panic!("this test never asks for {request:?}"),
                }
            }
        }
    }

    fn press_with_control(&mut self, state: &mut xkb::State, key: u32) -> Option<String> {
        let (keysym, text) = with_control(state, key);
        let modifiers = keys::modifiers(control());
        let pressed = keys::pressed(keysym.raw(), text.as_deref(), modifiers);
        if let Some((key, typed)) = &pressed {
            self.app.window_key(*key, modifiers, typed.as_deref());
        }
        self.settle();
        pressed.and_then(|(_, typed)| typed)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        drop(self.requests.take());
        let Some(worker) = self.worker.take() else {
            return;
        };
        // Skip waiting on unwind so a timed-out worker does not wait another guard interval.
        if std::thread::panicking() {
            return;
        }
        match self.ended.recv_timeout(WORKER_HANG_GUARD) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                worker.join().expect("the worker thread ended cleanly");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => panic!(
                "the worker thread did not end within {WORKER_HANG_GUARD:?} of its window \
                 closing: it hangs"
            ),
        }
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        Self(test_support::scratch_directory("keymap", name))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        test_support::remove_scratch(&self.0);
    }
}

#[test]
fn a_german_keyboard_types_z_where_a_us_one_types_y() {
    let mut german = keyboard("de");
    let (keysym, _) = with_control(&mut german, KEY_Y);
    assert_eq!(keysym, Keysym::z);
    let (keysym, _) = with_control(&mut german, KEY_Z);
    assert_eq!(keysym, Keysym::y);
    let mut us = keyboard("us");
    let (keysym, _) = with_control(&mut us, KEY_Y);
    assert_eq!(keysym, Keysym::y);
}

#[test]
fn control_and_the_key_a_german_layout_calls_z_undoes_a_rename() {
    let scratch = Scratch::new("german-undo");
    let note = scratch.0.join("note");
    let renamed = scratch.0.join("renamed");
    seeddesk_atomic_file::write(&note, b"kept").unwrap();
    let mut window = Window::open(&scratch.0);
    window.app.select(0);
    window
        .app
        .window_key(Key::F2, TextFieldModifiers::default(), None);
    for character in "renamed".chars() {
        window.app.window_key(
            Key::Character,
            TextFieldModifiers::default(),
            Some(&character.to_string()),
        );
    }
    window
        .app
        .window_key(Key::Enter, TextFieldModifiers::default(), None);
    window.settle();
    assert!(!note.exists());
    assert_eq!(fs::read(&renamed).unwrap(), b"kept");
    assert!(window.app.undo_available);

    let mut us = keyboard("us");
    assert_eq!(
        window.press_with_control(&mut us, KEY_Y).as_deref(),
        Some("y")
    );
    assert!(renamed.exists(), "Ctrl+Y is not Undo");

    let mut german = keyboard("de");
    assert_eq!(
        window.press_with_control(&mut german, KEY_Z).as_deref(),
        Some("y")
    );
    assert!(renamed.exists(), "the German Ctrl+Y is not Undo");

    assert_eq!(
        window.press_with_control(&mut german, KEY_Y).as_deref(),
        Some("z")
    );
    assert!(!renamed.exists());
    assert_eq!(fs::read(&note).unwrap(), b"kept");
    assert!(!window.app.undo_available, "the one step was taken back");
}
