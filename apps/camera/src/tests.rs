//! The window through the shared shell's test window, with the portal and
//! the camera replaced by stand-ins a test feeds.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use seeddesk_app_drawing::text::Text;
use seeddesk_app_window::shell::test::TestWindow;
use seeddesk_pipewire::camera::{Frame as Picture, Status};

use crate::portal::{Event, Pictures};
use crate::view::State;
use crate::CameraWindow;

include!("style_gallery.rs");

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<FakeCamera>>);

#[derive(Default)]
struct FakeCamera {
    status: Option<Status>,
    next: Option<Picture>,
    recycled: usize,
}

impl Pictures for Fake {
    fn take(&self) -> (Status, Option<Picture>) {
        let mut camera = self.0.lock().unwrap();
        (
            camera.status.clone().unwrap_or(Status::Starting),
            camera.next.take(),
        )
    }

    fn recycle(&self, _: Picture) {
        self.0.lock().unwrap().recycled += 1;
    }
}

impl Fake {
    fn deliver(&self, picture: Picture) {
        let mut camera = self.0.lock().unwrap();
        camera.status = Some(Status::Showing);
        camera.next = Some(picture);
    }

    fn say(&self, status: Status) {
        self.0.lock().unwrap().status = Some(status);
    }
}

const RED: [u8; 4] = [0, 0, 255, 255];
const BLUE: [u8; 4] = [255, 0, 0, 255];

/// A 4:3 picture, red on its left half and blue on its right.
fn halves() -> Picture {
    let (width, height) = (640_u32, 480_u32);
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..height {
        for x in 0..width {
            pixels.extend_from_slice(if x < width / 2 { &RED } else { &BLUE });
        }
    }
    Picture {
        width,
        height,
        pixels,
    }
}

fn open() -> (
    TestWindow<CameraWindow>,
    mpsc::Sender<Event>,
    Arc<AtomicBool>,
) {
    let (events, received) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    let window = TestWindow::open(
        seeddesk_app_ui::this_application!(),
        crate::window(),
        move |_, window| CameraWindow::new(window, Text::new().unwrap(), received, stopping, None),
    );
    (window, events, stop)
}

fn label_at(window: &mut TestWindow<CameraWindow>, x: f64, y: f64) -> String {
    window
        .inspect(x, y)
        .map(|answer| answer.to_string())
        .unwrap_or_default()
}

#[test]
fn the_window_asks_first_and_says_so() {
    let (mut window, _events, _) = open();
    assert_eq!(window.app().state, State::Asking);
    assert!(label_at(&mut window, 120.0, 135.0).contains("Waiting for permission"));
    assert!(
        window.frame().count_other_than(
            seeddesk_app_drawing::geom::Rect::new(0, 0, 240, 270),
            window.frame().at(1, 1)
        ) > 0,
        "the sentence is drawn"
    );
}

#[test]
fn every_refusal_from_the_portal_is_put_in_words() {
    for (state, words) in [
        (State::Refused, "not allowed"),
        (State::NoCamera, "No camera"),
        (State::Unavailable, "not available"),
        (State::NewLogin, "log out and log back in once"),
    ] {
        let (mut window, events, _) = open();
        events.send(Event::Ended(state)).unwrap();
        window.turn();
        assert_eq!(window.app().state, state);
        assert!(
            label_at(&mut window, 120.0, 135.0).contains(words),
            "{state:?}"
        );
    }
}

#[test]
fn the_picture_fills_the_window_cropped_to_its_middle_and_unmirrored() {
    let (mut window, events, _) = open();
    let camera = Fake::default();
    events
        .send(Event::Opened(Box::new(camera.clone())))
        .unwrap();
    window.turn();
    assert_eq!(window.app().state, State::Starting);
    assert!(label_at(&mut window, 120.0, 135.0).contains("Starting the camera"));
    camera.deliver(halves());
    window.turn();
    assert_eq!(window.app().state, State::Showing);
    let frame = window.frame();
    // Red stays on the left and blue on the right: nothing is mirrored, and
    // the window's 8:9 shape keeps the picture's middle, both halves of it.
    assert_eq!(frame.at(2, 135), 0xffff_0000);
    assert_eq!(frame.at(237, 135), 0xff00_00ff);
    assert_eq!(frame.at(100, 2), 0xffff_0000);
    assert_eq!(frame.at(140, 268), 0xff00_00ff);
    assert!(label_at(&mut window, 120.0, 135.0).contains("the camera's picture"));
    // A newer picture replaces the shown one, whose memory goes back.
    camera.deliver(halves());
    window.turn();
    assert_eq!(camera.0.lock().unwrap().recycled, 1);
}

#[test]
fn a_camera_that_goes_away_or_stops_says_so() {
    let (mut window, events, _) = open();
    let camera = Fake::default();
    events
        .send(Event::Opened(Box::new(camera.clone())))
        .unwrap();
    camera.deliver(halves());
    window.turn();
    camera.say(Status::NoCamera);
    window.turn();
    assert!(label_at(&mut window, 120.0, 135.0).contains("No camera was found"));
    camera.say(Status::Stopped("the connection ended".to_owned()));
    window.turn();
    assert_eq!(window.app().state, State::Stopped);
    assert!(label_at(&mut window, 120.0, 135.0).contains("The camera stopped"));
}

#[test]
fn closing_the_window_lets_the_camera_go() {
    let (mut window, _events, stop) = open();
    assert!(!stop.load(Ordering::Acquire));
    let id = window.window();
    window.ask_to_close();
    assert!(!window.is_open(id));
    assert!(stop.load(Ordering::Acquire));
}

#[test]
fn the_inventory_names_the_window_and_what_stands_in_it() {
    let (mut window, events, _) = open();
    let inventory = window.with(|camera, desk| {
        serde_json::to_string(&crate::inspect::inventory(
            camera,
            desk.size(camera.window),
            64,
        ))
        .unwrap()
    });
    assert!(inventory.contains("Camera") && inventory.contains("Waiting for permission"));
    let camera = Fake::default();
    events
        .send(Event::Opened(Box::new(camera.clone())))
        .unwrap();
    camera.deliver(halves());
    window.turn();
    let inventory = window.with(|camera, desk| {
        serde_json::to_string(&crate::inspect::inventory(
            camera,
            desk.size(camera.window),
            64,
        ))
        .unwrap()
    });
    assert!(inventory.contains("the camera's picture"));
    assert!(!inventory.contains("Waiting"));
}

seeddesk_app_window::app_about_test!("icon.png");
